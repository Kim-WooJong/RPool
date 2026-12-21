//! Private terminal flow. Only public signed tokens may cross the terminal;
//! no secret bytes in argv, and received tokens are read only from stdin.
use super::{run, wire::MAX_MESSAGE, Action, Request};
use anyhow::{ensure, Result};
use clap::{Args, Subcommand};
use serde_json::json;
use std::io::Read;
use std::path::PathBuf;

#[derive(Args)]
pub(crate) struct Options {
    #[command(subcommand)]
    operation: Operation,
}
impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Peer([private inputs])")
    }
}

#[derive(Args, Default)]
struct Selection {
    /// Existing private, local signing key file. Never paste a seed.
    #[arg(long)]
    key_file: PathBuf,
    /// Stopped, fully published v6 workspace. Absolute path on this PC.
    #[arg(long)]
    workspace: PathBuf,
    #[arg(long)]
    pool: String,
    /// Exact non-root logical folder, including all files and empty subfolders.
    #[arg(long)]
    folder: String,
    /// Also require the former logical folder to be absent.
    #[arg(long)]
    absent: Option<String>,
    /// Independent public key of the other PC, not supplied by an incoming message.
    #[arg(long)]
    peer_key: String,
}

#[derive(Subcommand)]
enum Operation {
    /// Create a new signing key in a private local directory, without replacing any file.
    Create {
        #[arg(long)] key_file: PathBuf,
        #[arg(long, required = true)] confirm: bool,
    },
    /// Display only the public key to compare through a trusted channel.
    Public { #[arg(long)] key_file: PathBuf },
    /// Sender: sign a fresh one-hour challenge and keep the original message.
    Offer {
        #[command(flatten)] selection: Selection,
        #[arg(long, required = true)] confirm: bool,
    },
    /// Receiver: read one offer line on stdin, match the stopped tree and sign the observation.
    Acknowledge {
        #[command(flatten)] selection: Selection,
        #[arg(long, required = true)] confirm: bool,
    },
    /// Sender: read original offer then receipt on stdin (one token per line, then EOF).
    Verify { #[command(flatten)] selection: Selection },
    /// Receiver: compare a signed offer from stdin with a fresh online metadata view.
    View {
        #[arg(long)] key_file: PathBuf,
        #[arg(long)] pool: String,
        #[arg(long)] folder: String,
        #[arg(long)] absent: Option<String>,
        /// Independently checked sender public key.
        #[arg(long)] peer_key: String,
        /// Permit online reads of pool metadata for this observation only.
        #[arg(long, required = true)] allow_metadata: bool,
        /// Include private paths in this terminal; summary only by default.
        #[arg(long)] details: bool,
    },
}

fn messages(count: usize) -> Result<Vec<String>> {
    let mut text = String::new();
    let limit = (MAX_MESSAGE + 2) * count;
    std::io::stdin().lock().take(limit as u64 + 1).read_to_string(&mut text)?;
    let lines: Vec<_> = text.lines().collect();
    ensure!(text.len() <= limit && lines.len() == count && lines.iter().all(|s| {
        !s.is_empty() && s.len() <= MAX_MESSAGE && s.is_ascii() && !s.bytes().any(|b| b.is_ascii_whitespace())
    }), "Expected only the original peer message line(s) on standard input.");
    Ok(lines.into_iter().map(str::to_owned).collect())
}

pub(crate) fn command(rclone: &str, options: Options) -> Result<()> {
    let (action, selection, confirmed, input) = match options.operation {
        Operation::View { key_file, pool, folder, absent, peer_key, allow_metadata, details } => {
            let mut input = messages(1)?;
            let offer = input.pop().ok_or_else(|| anyhow::anyhow!("missing offer"))?;
            let view = super::matched_view(rclone, &super::FolderRequest {
                key_file, pool, folder, absent, peer_key, offer, allow_metadata,
            })?;
            let mut output = json!({"schema":"rpool.peer.view.v1", "matched":true,
                "source":"published_metadata", "files":view.files, "folders":view.folders,
                "checked_at":view.checked_at, "expires_at":view.expires_at,
                "workspace_updated":false, "receipt_issued":false, "file_bodies_verified":false});
            if details {
                output["rows"] = view.rows.iter().map(|(path, size)| json!({
                    "path":path, "size":size, "directory":size.is_none()
                })).collect::<Vec<_>>().into();
            }
            println!("{output}");
            return Ok(());
        }
        Operation::Create { key_file, confirm } => (Action::Create, Selection { key_file, ..Selection::default() }, confirm, Vec::new()),
        Operation::Public { key_file } => (Action::Public, Selection { key_file, ..Selection::default() }, false, Vec::new()),
        Operation::Offer { selection, confirm } => (Action::Offer, selection, confirm, Vec::new()),
        Operation::Acknowledge { selection, confirm } => (Action::Acknowledge, selection, confirm, messages(1)?),
        Operation::Verify { selection } => (Action::Verify, selection, false, messages(2)?),
    };
    let mut input = input.into_iter();
    let view = run(&Request {
        action, confirmed, key_file: selection.key_file, workspace: selection.workspace,
        pool: selection.pool, folder: selection.folder, absent: selection.absent,
        peer_key: selection.peer_key, offer: input.next().unwrap_or_default(),
        receipt: input.next().unwrap_or_default(),
    })?;
    let operation = match action {
        Action::Create => "create", Action::Public => "public", Action::Offer => "offer",
        Action::Acknowledge => "acknowledge", Action::Verify => "verify",
    };
    println!("{}", json!({"schema":"rpool.peer.v1", "operation":operation,
        "public_key":view.public_key, "message":view.message, "files":view.files,
        "folders":view.folders, "observed_unix":view.observed_unix,
        "signed_metadata_receipt_verified":action == Action::Verify,
        "file_bodies_verified":false, "live_peer_status":"unknown", "atomic_move_proven":false}));
    Ok(())
}
