//! Immutable, opt-in plaintext snapshots. No mount, cache admission,
//! implicit latest version, mutable index or background synchronization.
mod browse;
mod local;
mod private;
/// Reuse only physical, read-only path checks outside the offline store.
pub(crate) mod inspection {
    pub(crate) use super::local::{child, directory, file, metadata, plain};
    pub(crate) use super::private::owner_only;
}
mod source;
/// Read-only peer receipt evidence from a stopped v6 workspace.
pub(crate) use source::receipt;
mod transfer;

use anyhow::{ensure, Context, Result};
use clap::Subcommand;
use local::Store;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

/// Local-only access and explicit preparation commands for `rpool offline`.
#[derive(clap::Args, Debug)]
pub(crate) struct Args {
    /// The operation; there is deliberately no implicit default.
    #[command(subcommand)]
    command: Command,
}

/// Source selection shared by status and prepare.
#[derive(clap::Args, Debug)]
struct Selection {
    /// Existing, clean and stopped v6 workspace (absolute local path).
    #[arg(long)]
    workspace: PathBuf,
    /// New private directory or an existing offline store; never a workspace.
    #[arg(long)]
    store: PathBuf,
    /// Exact drive file or recursive folder; use / for the entire drive.
    #[arg(long)]
    path: String,
}

/// All that is needed to use a snapshot after disconnecting.
#[derive(clap::Args, Debug)]
struct Pin {
    /// Existing private offline directory.
    #[arg(long)]
    store: PathBuf,
    /// Complete 64-hex snapshot ID; never a mutable path or latest alias.
    #[arg(long)]
    snapshot: String,
}

/// The only operation capable of a remote read is opt-in preparation.
#[derive(Subcommand, Debug)]
enum Command {
    /// Read-only local plan, verified reusable bytes and missing bytes.
    Status(Selection),
    /// Pin this exact plan. By default even preparation is cache-only.
    Prepare {
        /// The same selection whose status the caller reviewed.
        #[command(flatten)]
        selection: Selection,
        /// The exact ID from status. A different head requires fresh consent.
        #[arg(long)]
        snapshot: String,
        /// Explicitly accept persistent plaintext files and logical names.
        #[arg(long, required = true)]
        accept_plaintext: bool,
        /// Permit fetching missing data from the workspace's bound remotes.
        #[arg(long)]
        allow_network: bool,
    },
    /// List immutable local receipts, or their files and folders. No network.
    List {
        /// Existing offline directory.
        #[arg(long)]
        store: PathBuf,
        /// Omit to list the IDs of all completed snapshots.
        #[arg(long)]
        snapshot: Option<String>,
    },
    /// Check every chunk and every whole-file hash without any network.
    Verify(Pin),
    /// Verify and browse in a separate read-only RPool window. No OS mount.
    Browse {
        /// The stored snapshot to read; no workspace or remote is used.
        #[command(flatten)]
        pin: Pin,
        /// Show unencrypted logical names and file content on this display.
        #[arg(long, required = true)]
        accept_plaintext: bool,
    },
    /// Verify a file first, then stream its bytes to non-terminal stdout.
    Open {
        /// The stored snapshot to read.
        #[command(flatten)]
        pin: Pin,
        /// Exact logical path as shown by list, not a local destination.
        #[arg(long)]
        path: String,
    },
}

/// Hard cap on the canonical snapshot JSON, in bytes.
const MAX_RECEIPT: u64 = 64 << 20;

/// A nonempty shard or exact pack member, shared across immutable pins.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Part {
    /// Lowercase BLAKE3 of stored plaintext.
    hash: String,
    /// Exact stored length in bytes.
    size: u64,
}

impl Part {
    /// Single generated leaf, never a drive path.
    fn name(&self) -> String {
        format!("part-{}-{}", self.hash, self.size)
    }
}

/// Ordered reconstruction recipe with independent event and content IDs.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    /// Immutable event ID.
    revision: String,
    /// Logical file length.
    size: u64,
    /// BLAKE3 of the complete file.
    hash: String,
    /// Concatenate in order, including repeated identical parts.
    parts: Vec<Part>,
}

/// Stable receipt: no absolute local paths, remotes, policy or credentials.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    /// Offline format, independent of the workspace version.
    format: u32,
    /// Digest of the pool, epoch and expanded roots.
    scope: String,
    /// Exact file/folder selected by the operator.
    selection: String,
    /// Logical paths to verified revision recipes.
    files: BTreeMap<String, Entry>,
    /// Live explicit folders and their published head IDs.
    folders: BTreeMap<String, String>,
}

/// Canonical digest syntax for every externally supplied ID.
fn hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Validate a portable logical name before exposing it in a receipt.
fn logical(path: &str) -> Result<()> {
    crate::mount::namespace::valid_path(path)?;
    ensure!(
        path.len() <= 4096
            && !path.split('/').any(|name| matches!(
                name.to_ascii_lowercase().as_str(),
                ".rpool"
                    | ".rpool-sync"
                    | ".ssh"
                    | ".gnupg"
                    | ".aws"
                    | ".kube"
                    | ".openclaw"
                    | "rclone.conf"
                    | "id_rsa"
                    | "id_ed25519"
            ))
            && !path
                .chars()
                .any(|c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')),
        "reserved or unsafe drive path"
    );
    Ok(())
}

/// Prefix selection ends at a component boundary, not a string prefix.
fn selected(root: &str, path: &str) -> bool {
    root == "/" || path == root || path.strip_prefix(root).is_some_and(|s| s.starts_with('/'))
}

/// Checked byte accounting, including repeated parts.
fn sum(values: impl IntoIterator<Item = u64>) -> Result<u64> {
    values
        .into_iter()
        .try_fold(0u64, u64::checked_add)
        .context("byte total overflow")
}

/// Never interpolate an unchecked ID into a path.
fn receipt_name(id: &str) -> Result<String> {
    ensure!(hex(id), "expected a full lowercase snapshot ID");
    Ok(format!("snapshot-{id}.json"))
}

impl Snapshot {
    /// Check names, containment, lengths, identities and empty-file content.
    fn validate(&self) -> Result<()> {
        ensure!(
            self.format == 1 && hex(&self.scope),
            "invalid offline format"
        );
        if self.selection != "/" {
            logical(&self.selection)?;
            ensure!(
                !self.files.is_empty() || !self.folders.is_empty(),
                "empty selection"
            );
        }
        let mut names = BTreeMap::new();
        for path in self.files.keys().chain(self.folders.keys()) {
            logical(path)?;
            ensure!(selected(&self.selection, path), "path outside selection");
            for prefix in path
                .match_indices('/')
                .map(|(i, _)| &path[..i])
                .chain(std::iter::once(path.as_str()))
            {
                let prior = names.insert(prefix.to_lowercase(), prefix);
                ensure!(
                    prior.is_none_or(|s| s == prefix)
                        && (prefix == path.as_str() || !self.files.contains_key(prefix)),
                    "ambiguous namespace"
                );
            }
        }
        for (path, id) in &self.folders {
            ensure!(
                hex(id) && !self.files.contains_key(path),
                "invalid folder receipt"
            );
        }
        for entry in self.files.values() {
            ensure!(
                hex(&entry.revision)
                    && hex(&entry.hash)
                    && entry.parts.iter().all(|p| p.size > 0 && hex(&p.hash))
                    && sum(entry.parts.iter().map(|p| p.size))? == entry.size,
                "invalid offline entry"
            );
            if entry.size == 0 {
                ensure!(
                    blake3::hash(&[]).to_hex().as_str() == entry.hash,
                    "wrong empty-file hash"
                );
            }
        }
        sum(self.files.values().map(|f| f.size))?;
        Ok(())
    }

    /// Canonical JSON and the snapshot ID derived from those exact bytes.
    fn encode(&self) -> Result<(String, Vec<u8>)> {
        let bytes = serde_json::to_vec(self)?;
        ensure!(
            bytes.len() as u64 <= MAX_RECEIPT,
            "selection too large; select smaller folders"
        );
        Ok((blake3::hash(&bytes).to_hex().to_string(), bytes))
    }

    /// Validate a local receipt without any possible cloud fallback.
    fn read(store: &Store, id: &str) -> Result<Self> {
        let f = store
            .get(&receipt_name(id)?)?
            .context("snapshot not published in this store")?;
        let bytes = local::read(f, MAX_RECEIPT)?;
        ensure!(
            blake3::hash(&bytes).to_hex().as_str() == id,
            "snapshot ID mismatch"
        );
        let snapshot: Self = serde_json::from_slice(&bytes)?;
        snapshot.validate()?;
        ensure!(
            serde_json::to_vec(&snapshot)? == bytes,
            "noncanonical snapshot"
        );
        Ok(snapshot)
    }
}

/// Text commands emit a single JSON value; open never calls this.
fn report(value: impl Serialize) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &value)?;
    out.write_all(b"\n")?;
    Ok(out.flush()?)
}

/// Enumerate valid receipts without claiming payload availability.
fn list(store: &Store, snapshot: Option<String>) -> Result<()> {
    if let Some(id) = snapshot {
        let snap = Snapshot::read(store, &id)?;
        return report(
            serde_json::json!({"snapshot": id, "receipt": snap, "payload_verified": false}),
        );
    }
    let mut ids = Vec::new();
    for item in store.entries()? {
        let name = item?.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|n| n.strip_prefix("snapshot-"))
            .and_then(|n| n.strip_suffix(".json"))
        else {
            continue;
        };
        let snap = Snapshot::read(store, id)?;
        ids.push((
            id.to_string(),
            serde_json::json!({"snapshot": id, "selection": snap.selection,
            "files": snap.files.len(), "folders": snap.folders.len(), "payload_verified": false}),
        ));
    }
    ids.sort_by(|a, b| a.0.cmp(&b.0));
    report(ids.into_iter().map(|(_, row)| row).collect::<Vec<_>>())
}

/// Dispatch; only explicitly authorized preparation gets an executable.
pub(crate) fn run(rclone: &str, args: Args) -> Result<()> {
    match args.command {
        Command::Status(selection) => transfer::prepare(selection, None),
        Command::Prepare {
            selection,
            snapshot,
            accept_plaintext,
            allow_network,
        } => {
            ensure!(
                accept_plaintext && hex(&snapshot),
                "explicit plaintext consent and exact snapshot ID required"
            );
            transfer::prepare(
                selection,
                Some((&snapshot, allow_network.then_some(rclone))),
            )
        }
        Command::List { store, snapshot } => list(&Store::open(&store)?, snapshot),
        Command::Verify(pin) => {
            let store = Store::open(&pin.store)?;
            let snap = Snapshot::read(&store, &pin.snapshot)?;
            transfer::verify(&store, &snap)?;
            report(
                serde_json::json!({"snapshot": pin.snapshot, "verified_files": snap.files.len(), "verified": true}),
            )
        }
        Command::Browse {
            pin,
            accept_plaintext,
        } => {
            ensure!(
                accept_plaintext && hex(&pin.snapshot),
                "explicit plaintext consent and exact snapshot ID required"
            );
            browse::launch(pin)
        }
        Command::Open { pin, path } => {
            logical(&path)?;
            ensure!(
                !io::stdout().is_terminal(),
                "pipe stdout to a trusted reader; terminal output refused"
            );
            let store = Store::open(&pin.store)?;
            let snap = Snapshot::read(&store, &pin.snapshot)?;
            let entry = snap
                .files
                .get(&path)
                .context("file is not part of this snapshot")?;
            transfer::open(&store, entry, &mut io::stdout().lock())
        }
    }
}
