//! Read-only receipt evidence for a peer operator: one stopped, fully
//! published v6 workspace shows one exact folder tree and, optionally, that a
//! disjoint earlier location is gone. Nothing is written; no payload, remote,
//! repair, activation, configuration or key access. The caller authenticates
//! and signs; this module only observes and digests. The separate [`online`]
//! preview lists the same tree from pool metadata, never as a receipt.
use super::Stopped;
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::{hex, local, logical};
use crate::mount::history_bridge::Event;
use crate::mount::peer_projection::Resolved;
use crate::mount::{folders, move_lineage, namespace::valid_path};
use anyhow::{anyhow, ensure, Context, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::Path;

/// Opt-in online metadata preview of the same tree; never a receipt.
#[path = "receipt/online.rs"]
mod online;
pub(crate) use online::{published, Published};

/// Domain of the tree digest; bump on any change of the bound fields.
const TREE: &str = "rpool-peer-receipt-tree-v1";
/// Domain of the pool scope (pool, metadata epoch, expanded roots).
const SCOPE: &str = "rpool-peer-receipt-scope-v1";
/// Domain of the pseudonymous workspace device.
const DEVICE: &str = "rpool-peer-receipt-device-v1";
/// Upper bound on bound files plus subfolders.
const MAX_ENTRIES: usize = 1_000_000;
/// Upper bound of the fingerprinted binding, in bytes.
const MAX_BINDING: u64 = 4 << 20;
/// Upper bound of the fingerprinted checkpoint, read before the gate.
const MAX_CHECKPOINT: u64 = 1 << 30;
/// Upper bound of the fingerprinted journal, as in the strict replay.
const MAX_JOURNAL: u64 = 512 << 20;
/// Replaces any diagnostic that could carry a path, name or ID.
const GENERIC: &str = "workspace receipt evidence unavailable";
/// Fixed diagnostics that never contain paths, names or IDs.
const SAFE: &[&str] = &[
    // Gate (source.rs / local.rs).
    "stop the mount and all workspace operations first",
    "workspace transition not settled",
    "uncertain mount process; recover normally before pinning",
    "unresolved workspace recovery data",
    "existing v6 workspace required",
    "wrong pool or epoch in binding",
    "invalid metadata epoch",
    "invalid pool root",
    "unbound metadata replica",
    "duplicate metadata replica",
    "missing metadata replica",
    "stale or invalid namespace journal; recover the workspace first",
    "incomplete namespace journal",
    "incomplete journal record",
    "damaged namespace journal",
    "pending or unconfirmed changes; finish synchronization first",
    "resolve workspace conflicts first",
    "workspace recovery tree too deep",
    "VFS cache contains unrecognized or in-flight state",
    "additional workspace has dirty or unverified VFS cache data; reopen the original workspace to recover it",
    "missing workspace file: virtual.json",
    "missing workspace file: virtual.lock",
    "missing workspace file: namespace.json",
    "links and special files are not allowed",
    "cloud placeholder refused",
    "reparse point or cloud placeholder refused",
    "use an absolute local path below a real parent",
    "unsafe local path",
    "unsafe local component",
    "reserved, synchronized or system directory refused",
    "missing or unsafe local directory",
    "an offline store cannot be a workspace",
    "missing or unsafe child directory",
    "nested volume refused",
    "linked or replaced file",
    "not a local file on this volume",
    "metadata too large",
    // Receipt.
    "invalid pool name",
    "invalid selected folder",
    "invalid previous folder",
    "previous folder must be disjoint from the selected folder",
    "workspace belongs to another pool",
    "workspace changed during capture",
    "workspace metadata too large",
    "unpublished event or folder record",
    "incomplete move touches the selection; finish synchronization first",
    "unconfirmed folder ancestry",
    "concurrent folder revisions",
    "unverified folder record",
    "hidden folder collides with the selection",
    "case alias of the selected folder",
    "previous location is still present",
    "selected folder is a file",
    "selected folder is not visible",
    "empty selection is not an explicit folder",
    "ambiguous alias or unverified event",
    "not a committed file",
    "invalid file digest",
    "wrong empty-file hash",
    "selection too large",
    "invalid workspace device",
];

/// Peer evidence: hashes and counts only, no paths, names or raw IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    /// Pool, metadata epoch and expanded roots; equal on every PC bound to
    /// the same pool roots. No local counter, worker or profile.
    pub(crate) scope: String,
    /// Pseudonymous device of this workspace, scoped to `scope`.
    pub(crate) device: String,
    /// Local namespace save counter at capture; never part of the digest or
    /// scope and not comparable across PCs.
    pub(crate) generation: u64,
    /// Exact tree; equal on every PC with the same published state.
    pub(crate) digest: String,
    /// Visible files below the selected folder.
    pub(crate) files: u64,
    /// Visible subfolders below the selected folder (excluding itself).
    pub(crate) folders: u64,
}

/// Exact published revision of one visible file.
#[derive(Serialize)]
struct Revision<'a> {
    /// Content-addressed event ID.
    revision: &'a str,
    /// Logical length in bytes.
    size: u64,
    /// BLAKE3 of the complete file.
    hash: &'a str,
}

/// One visible directory: its live explicit folder head, or implied.
#[derive(Serialize)]
struct Directory<'a> {
    /// Live, visible explicit folder head ID; `None` if only implied.
    explicit: Option<&'a str>,
}

/// Canonical digest input; maps are ordered, paths are logical.
#[derive(Serialize)]
struct Tree<'a> {
    /// Fixed [`TREE`] domain.
    domain: &'static str,
    /// Pool scope digest.
    scope: &'a str,
    /// Exact selected logical folder.
    folder: &'a str,
    /// The selected folder's own directory state.
    directory: Directory<'a>,
    /// Exact previous folder spelling proven absent, if requested.
    absent: Option<&'a str>,
    /// Every visible file strictly below `folder`.
    files: BTreeMap<&'a str, Revision<'a>>,
    /// Every visible directory strictly below `folder`, including empty.
    folders: BTreeMap<&'a str, Directory<'a>>,
}

/// Capture receipt evidence from an existing, stopped v6 workspace.
///
/// `folder` is an exact non-root logical folder; `absent`, if given, is a
/// disjoint logical folder that must be invisible under every case spelling,
/// including descendants. Diagnostics never contain paths, names or IDs.
pub(crate) fn capture(
    workspace: &Path,
    pool: &str,
    folder: &str,
    absent: Option<&str>,
) -> Result<Snapshot> {
    observe(workspace, pool, folder, absent).map_err(redact)
}

/// Keep the outermost fixed diagnostic and drop the rest of the chain.
fn redact(error: anyhow::Error) -> anyhow::Error {
    let safe = error
        .chain()
        .map(ToString::to_string)
        .find(|m| SAFE.contains(&m.as_str()));
    anyhow!(safe.unwrap_or_else(|| GENERIC.to_owned()))
}

/// A selected or previous folder: exact, portable, never the root.
fn folder_arg(path: &str) -> Result<()> {
    ensure!(path != "/" && !path.ends_with('/'), "root");
    valid_path(path)?;
    logical(path)
}

/// Case-insensitive containment at a component boundary.
fn within(lower_root: &str, path: &str) -> bool {
    let p = path.to_lowercase();
    p == lower_root
        || p.strip_prefix(lower_root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Exact containment at a component boundary.
fn exactly(root: &str, path: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Domain-separated canonical JSON digest, streamed.
fn digest(value: &impl Serialize) -> Result<String> {
    let mut hasher = blake3::Hasher::new();
    serde_json::to_writer(&mut hasher, value)?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// Bounded hash of one optional workspace metadata file.
fn measure(root: &LocalRoot, leaf: &str, limit: u64) -> Result<Option<blake3::Hash>> {
    let Some(file) = local::file(root, leaf)? else {
        return Ok(None);
    };
    let mut hasher = blake3::Hasher::new();
    let copied = io::copy(&mut file.take(limit + 1), &mut hasher)?;
    ensure!(copied <= limit, "workspace metadata too large");
    Ok(Some(hasher.finalize()))
}

/// Binding, checkpoint and journal bytes; must not move during capture.
fn fingerprint(root: &LocalRoot) -> Result<[Option<blake3::Hash>; 3]> {
    Ok([
        measure(root, "virtual.json", MAX_BINDING)?,
        measure(root, "namespace.json", MAX_CHECKPOINT)?,
        measure(root, "namespace.journal", MAX_JOURNAL)?,
    ])
}

/// No transition or mount began and no recovery state appeared.
fn quiescent(root: &LocalRoot) -> Result<()> {
    root.check_path()?;
    let name = root
        .path()
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid workspace name")?;
    let parent = root.path().parent().context("invalid workspace")?;
    ensure!(
        local::metadata(&parent.join(format!(".{name}.pool-transition.json")))?.is_none()
            && local::metadata(&root.path().join(".rpool").join("mount-process.json"))?
                .is_none(),
        "workspace changed during capture"
    );
    for (dir, leaf) in [
        (root.path().join(".rpool"), "pending-cancellations"),
        (root.path().to_path_buf(), "recovered-native-cache"),
    ] {
        let path = dir.join(leaf);
        if local::metadata(&path)?.is_some() {
            ensure!(
                std::fs::read_dir(&path)?.next().is_none(),
                "workspace changed during capture"
            );
        }
    }
    Ok(())
}

/// Validated selection, shared by the stopped capture and the online read.
struct Selection<'a> {
    /// Exact selected logical folder.
    folder: &'a str,
    /// Exact previous folder spelling to prove absent, if requested.
    absent: Option<&'a str>,
    /// Lowercase `folder`, for case-insensitive containment.
    lower: String,
    /// Lowercase `absent`.
    old: Option<String>,
}

impl<'a> Selection<'a> {
    /// An exact non-root folder and an optional disjoint previous folder.
    fn new(folder: &'a str, absent: Option<&'a str>) -> Result<Self> {
        folder_arg(folder).context("invalid selected folder")?;
        let lower = folder.to_lowercase();
        let old = match absent {
            Some(previous) => {
                folder_arg(previous).context("invalid previous folder")?;
                let old = previous.to_lowercase();
                ensure!(
                    !within(&lower, &old) && !within(&old, &lower),
                    "previous folder must be disjoint from the selected folder"
                );
                Some(old)
            }
            None => None,
        };
        Ok(Self {
            folder,
            absent,
            lower,
            old,
        })
    }
}

/// Digest and counts of one exact visible tree; rows only when listed.
struct Extracted {
    /// Canonical [`Tree`] digest.
    digest: String,
    /// Visible files strictly below the selection.
    files: u64,
    /// Visible subfolders strictly below the selection.
    folders: u64,
    /// Every file (`Some(size)`) and subfolder (`None`), sorted by path;
    /// empty unless listed.
    rows: Vec<(String, Option<u64>)>,
}

/// Exact tree below `selection` in one validated, conflict-free projection
/// (`visible`) of `events` and folder `records`. `limit` bounds files plus
/// subfolders. `list`, if given, also returns every row and bounds their
/// combined path bytes. Never truncates.
fn extract(
    scope: &str,
    selection: &Selection<'_>,
    events: &BTreeMap<String, Event>,
    records: &folders::Records,
    visible: &BTreeMap<String, Resolved>,
    limit: usize,
    list: Option<usize>,
) -> Result<Extracted> {
    let (folder, absent) = (selection.folder, selection.absent);
    let lower = selection.lower.as_str();
    let old = &selection.old;
    let touches =
        |path: &str| within(lower, path) || old.as_deref().is_some_and(|o| within(o, path));

    // A partial move group is held back (with its dependants) by projection;
    // the old location could look present or the new one stale.
    let effective = move_lineage::effective(events)?;
    for (id, event) in events {
        if effective.contains_key(id) {
            continue;
        }
        let mut paths = vec![event.path.as_str()];
        if let Some(tag) = &event.moved {
            paths.extend([tag.from.as_str(), tag.to.as_str()]);
        }
        ensure!(
            !paths.into_iter().any(touches),
            "incomplete move touches the selection; finish synchronization first"
        );
    }

    // Folder causality, as the offline pin requires, over the whole namespace.
    let mut referenced = BTreeSet::new();
    for record in records.values() {
        for id in &record.parents {
            ensure!(
                records.get(id).is_some_and(|p| p.path == record.path),
                "unconfirmed folder ancestry"
            );
            referenced.insert(id.as_str());
        }
    }
    let mut heads = BTreeMap::new();
    for (id, record) in records.iter().filter(|(id, _)| !referenced.contains(id.as_str())) {
        ensure!(
            hex(id) && record.id()? == *id,
            "unverified folder record"
        );
        ensure!(
            heads
                .insert(record.path.as_str(), (id.as_str(), record.present))
                .is_none(),
            "concurrent folder revisions"
        );
    }

    // Visible directories: projected explicit folders (with their implied
    // ancestors) plus every ancestor of a visible file.
    let names: BTreeSet<String> = visible.keys().cloned().collect();
    let explicit = folders::projected(records, &names);
    for path in folders::live_paths(records) {
        ensure!(
            explicit.contains(path) || !touches(path),
            "hidden folder collides with the selection"
        );
    }
    let mut dirs: BTreeSet<&str> = explicit.iter().map(String::as_str).collect();
    for file in visible.keys() {
        for (index, _) in file.match_indices('/') {
            dirs.insert(&file[..index]);
        }
    }
    for path in visible.keys().map(String::as_str).chain(dirs.iter().copied()) {
        if within(lower, path) {
            ensure!(exactly(folder, path), "case alias of the selected folder");
        }
        if let Some(o) = old {
            ensure!(!within(o, path), "previous location is still present");
        }
    }
    ensure!(!visible.contains_key(folder), "selected folder is a file");
    ensure!(dirs.contains(folder), "selected folder is not visible");
    let info = |path: &str| Directory {
        explicit: heads
            .get(path)
            .filter(|(_, present)| *present && explicit.contains(path))
            .map(|(id, _)| *id),
    };

    let prefix = format!("{folder}/");
    let mut files = BTreeMap::new();
    for (path, resolved) in visible
        .range(prefix.clone()..)
        .take_while(|(p, _)| p.starts_with(&prefix))
    {
        ensure!(files.len() < limit, "selection too large");
        let event = events
            .get(&resolved.event_id)
            .context("ambiguous alias or unverified event")?;
        ensure!(
            hex(&resolved.event_id)
                && event.path == *path
                && event.id()? == resolved.event_id,
            "ambiguous alias or unverified event"
        );
        let content = event.content.as_ref().context("not a committed file")?;
        ensure!(hex(&content.hash), "invalid file digest");
        if content.size == 0 {
            ensure!(
                blake3::hash(&[]).to_hex().as_str() == content.hash,
                "wrong empty-file hash"
            );
        }
        files.insert(
            path.as_str(),
            Revision {
                revision: &resolved.event_id,
                size: content.size,
                hash: &content.hash,
            },
        );
    }
    let mut subfolders = BTreeMap::new();
    for &path in dirs
        .range(prefix.as_str()..)
        .take_while(|p| p.starts_with(&prefix))
    {
        ensure!(
            files.len() + subfolders.len() < limit,
            "selection too large"
        );
        subfolders.insert(path, info(path));
    }
    let directory = info(folder);
    ensure!(
        !files.is_empty() || !subfolders.is_empty() || directory.explicit.is_some(),
        "empty selection is not an explicit folder"
    );

    // Bound the display before copying any path; a path is never both a file
    // and a folder in a conflict-free projection.
    let rows = match list {
        None => Vec::new(),
        Some(max) => {
            let mut bytes = 0usize;
            for path in files.keys().chain(subfolders.keys()) {
                bytes = bytes.checked_add(path.len()).context("selection too large")?;
                ensure!(bytes <= max, "selection too large");
            }
            let mut merged: BTreeMap<&str, Option<u64>> = files
                .iter()
                .map(|(path, revision)| (*path, Some(revision.size)))
                .collect();
            for path in subfolders.keys() {
                ensure!(
                    merged.insert(*path, None).is_none(),
                    "ambiguous alias or unverified event"
                );
            }
            merged
                .into_iter()
                .map(|(path, size)| (path.to_owned(), size))
                .collect()
        }
    };

    let (count_files, count_folders) = (files.len() as u64, subfolders.len() as u64);
    let digest = digest(&Tree {
        domain: TREE,
        scope,
        folder,
        directory,
        absent,
        files,
        folders: subfolders,
    })?;
    Ok(Extracted {
        digest,
        files: count_files,
        folders: count_folders,
        rows,
    })
}

/// Unredacted capture; all diagnostics pass through [`redact`].
fn observe(workspace: &Path, pool: &str, folder: &str, absent: Option<&str>) -> Result<Snapshot> {
    crate::pool::validate_pool_name(pool).context("invalid pool name")?;
    let selection = Selection::new(folder, absent)?;

    // First observation precedes the locks: a writer active at any point
    // between here and the final recheck changes the fingerprint.
    let first = local::workspace(workspace)?;
    let before = fingerprint(&first)?;
    let gate = Stopped::open(workspace)?;
    ensure!(
        identity(first.directory())? == identity(gate.root.directory())?,
        "workspace changed during capture"
    );
    drop(first);
    ensure!(gate.binding.pool == pool, "workspace belongs to another pool");
    let state = &gate.state;
    let view = &gate.view;

    // Counts alone (as in the gate) do not prove set equality.
    ensure!(
        state.events.keys().all(|id| state.published.contains(id))
            && state
                .folder_records
                .keys()
                .all(|id| state.folders_published.contains(id)),
        "unpublished event or folder record"
    );

    // The scope digest cannot fail; computing it first changes no outcome.
    let scope = digest(&(SCOPE, &gate.binding.pool, &gate.binding.epoch, &gate.roots))?;
    let tree = extract(
        &scope,
        &selection,
        &state.events,
        &state.folder_records,
        &view.files,
        MAX_ENTRIES,
        None,
    )?;
    ensure!(!state.device.is_empty(), "invalid workspace device");
    let device = digest(&(DEVICE, &scope, &state.device))?;

    // Recheck stable state while still holding the shared locks.
    quiescent(&gate.root)?;
    ensure!(
        fingerprint(&gate.root)? == before,
        "workspace changed during capture"
    );
    // The shared locks are released only after this return value is built.
    Ok(Snapshot {
        scope,
        device,
        generation: state.generation,
        digest: tree.digest,
        files: tree.files,
        folders: tree.folders,
    })
}
