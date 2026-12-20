//! Bounded, read-only file inventory of a standard local restic layout. Only
//! names, sizes and modification times are read: no object is opened or decoded.
//! Any irregularity makes the whole inventory unknown, never zero.
use super::super::{checkpoint, report::object_id, Problem};
use crate::drive_history::export_local::LocalRoot;
use crate::mount::offline::inspection as safe;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

/// Same ceiling as the repository generation check.
const ENTRY_LIMIT: usize = 250_000;

/// Totals of regular repository files. Sizes are file lengths, not disk blocks.
#[derive(Default)]
pub(super) struct Footprint {
    pub(super) pack_files: u64,
    pub(super) pack_bytes: u64,
    /// Modification second (if available) and length of every pack.
    pub(super) packs: Vec<(Option<u64>, u64)>,
    pub(super) index_files: u64,
    pub(super) index_bytes: u64,
    pub(super) snapshot_files: u64,
    pub(super) snapshot_bytes: u64,
    /// Length of each snapshot object by full ID, for in-process joins only.
    pub(super) snapshots: BTreeMap<String, u64>,
    pub(super) key_files: u64,
}

/// Why an inventory is not available.
enum Stop {
    /// Layout irregularity, limit or arithmetic overflow: report unknown.
    Unknown,
    /// Cancellation is never converted into an estimate.
    Cancelled(Problem),
}

/// Name, length and modification second of one regular file.
type Leaf = (String, u64, Option<u64>);

/// Inventory a pinned repository root. `Ok(None)` means unknown.
pub(super) fn scan(repo: &LocalRoot, cancel: &AtomicBool) -> Result<Option<Footprint>, Problem> {
    for name in ["keys", "index", "snapshots", "data"] {
        if safe::child(repo, name).is_err() {
            return Ok(None);
        }
    }
    let result = scan_tree(repo.path(), cancel);
    repo.check_path().map_err(|_| Problem::Path)?;
    result
}

/// Inventory by path. `Ok(None)` means unknown.
pub(super) fn scan_tree(root: &Path, cancel: &AtomicBool) -> Result<Option<Footprint>, Problem> {
    match gather(root, cancel) {
        Ok(fp) => Ok(Some(fp)),
        Err(Stop::Unknown) => Ok(None),
        Err(Stop::Cancelled(p)) => Err(p),
    }
}

fn add(total: &mut u64, n: u64) -> Result<(), Stop> {
    *total = total.checked_add(n).ok_or(Stop::Unknown)?;
    Ok(())
}

/// One directory level. Only full lower-case object names with `prefix` and
/// regular files (never links) are accepted; `.DS_Store` is ignored.
fn leaves(
    dir: &Path,
    prefix: &str,
    remaining: &mut usize,
    cancel: &AtomicBool,
) -> Result<Vec<Leaf>, Stop> {
    let mut out = Vec::new();
    for item in fs::read_dir(dir).map_err(|_| Stop::Unknown)? {
        checkpoint(cancel).map_err(Stop::Cancelled)?;
        *remaining = remaining.checked_sub(1).ok_or(Stop::Unknown)?;
        let item = item.map_err(|_| Stop::Unknown)?;
        let name = item.file_name().into_string().map_err(|_| Stop::Unknown)?;
        if name == ".DS_Store" {
            continue;
        }
        if !object_id(&name) || !name.starts_with(prefix) {
            return Err(Stop::Unknown);
        }
        if !item.file_type().map_err(|_| Stop::Unknown)?.is_file() {
            return Err(Stop::Unknown);
        }
        let meta = item.metadata().map_err(|_| Stop::Unknown)?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        out.push((name, meta.len(), modified));
    }
    Ok(out)
}

/// The two-character shard directories below `data`.
fn shards(dir: &Path, remaining: &mut usize, cancel: &AtomicBool) -> Result<Vec<String>, Stop> {
    let mut out = Vec::new();
    for item in fs::read_dir(dir).map_err(|_| Stop::Unknown)? {
        checkpoint(cancel).map_err(Stop::Cancelled)?;
        *remaining = remaining.checked_sub(1).ok_or(Stop::Unknown)?;
        let item = item.map_err(|_| Stop::Unknown)?;
        let name = item.file_name().into_string().map_err(|_| Stop::Unknown)?;
        if name == ".DS_Store" {
            continue;
        }
        if name.len() != 2
            || !name
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || !item.file_type().map_err(|_| Stop::Unknown)?.is_dir()
        {
            return Err(Stop::Unknown);
        }
        out.push(name);
    }
    out.sort_unstable();
    Ok(out)
}

fn gather(root: &Path, cancel: &AtomicBool) -> Result<Footprint, Stop> {
    let mut remaining = ENTRY_LIMIT;
    let mut fp = Footprint::default();
    let keys = leaves(&root.join("keys"), "", &mut remaining, cancel)?;
    fp.key_files = u64::try_from(keys.len()).map_err(|_| Stop::Unknown)?;
    for (_, len, _) in leaves(&root.join("index"), "", &mut remaining, cancel)? {
        fp.index_files = fp.index_files.checked_add(1).ok_or(Stop::Unknown)?;
        add(&mut fp.index_bytes, len)?;
    }
    for (name, len, _) in leaves(&root.join("snapshots"), "", &mut remaining, cancel)? {
        fp.snapshot_files = fp.snapshot_files.checked_add(1).ok_or(Stop::Unknown)?;
        add(&mut fp.snapshot_bytes, len)?;
        fp.snapshots.insert(name, len);
    }
    let data = root.join("data");
    for shard in shards(&data, &mut remaining, cancel)? {
        for (_, len, modified) in leaves(&data.join(&shard), &shard, &mut remaining, cancel)? {
            fp.pack_files = fp.pack_files.checked_add(1).ok_or(Stop::Unknown)?;
            add(&mut fp.pack_bytes, len)?;
            fp.packs.push((modified, len));
        }
    }
    Ok(fp)
}
