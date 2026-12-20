//! Inspect the standard local restic layout before and after the external call.
//! Reject observed locks, ambiguous files and nested volumes, never unlock or
//! repair. These observations are change detection, not an interprocess fence.
use super::{checkpoint, report::object_id, Problem};
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use std::fs::{self, File};
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

/// Keep a malicious directory from producing unbounded work or allocations.
const ENTRY_LIMIT: usize = 250_000;

/// Per-object stamps for append-only local snapshot checks, never persisted.
pub(super) type Objects = std::collections::BTreeMap<String, blake3::Hash>;

/// Observe existing objects independently of the parent directory mtimes that
/// change when restic appends. Bind config by content as well as identity.
pub(super) fn objects(repo: &LocalRoot, cancel: &AtomicBool) -> Result<Objects, Problem> {
    use std::io::Read;
    let mut records = Objects::new();
    let mut remaining = ENTRY_LIMIT;
    idle(repo)?;
    let config = safe::file(repo, "config")
        .map_err(|_| Problem::Path)?
        .ok_or(Problem::Path)?;
    let mut h = blake3::Hasher::new();
    stamp(&mut h, "config", &config)?;
    let mut bytes = crate::models::sensitive::SensitiveBytes(Vec::new());
    let n = config
        .take(1_048_577)
        .read_to_end(&mut bytes.0)
        .map_err(|_| Problem::Path)?;
    if n == 0 || n > 1_048_576 {
        return Err(Problem::Path);
    }
    records.insert("config".to_owned(), h.update(&bytes.0).finalize());
    for name in ["keys", "index", "snapshots", "data"] {
        let dir = safe::child(repo, name).map_err(|_| Problem::Path)?;
        let mut collect =
            |dir: &LocalRoot, base: &str, remaining: &mut usize| -> Result<(), Problem> {
                for leaf in names(dir, remaining, cancel)? {
                    checkpoint(cancel)?;
                    if !object_id(&leaf) {
                        return Err(Problem::Path);
                    }
                    let file = safe::file(dir, &leaf)
                        .map_err(|_| Problem::Path)?
                        .ok_or(Problem::Path)?;
                    let mut h = blake3::Hasher::new();
                    stamp(&mut h, &leaf, &file)?;
                    records.insert(format!("{base}/{leaf}"), h.finalize());
                }
                dir.check_path().map_err(|_| Problem::Path)
            };
        if name == "data" {
            for part in names(&dir, &mut remaining, cancel)? {
                if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(Problem::Path);
                }
                let child = safe::child(&dir, &part).map_err(|_| Problem::Path)?;
                collect(&child, &format!("data/{part}"), &mut remaining)?;
            }
        } else {
            collect(&dir, name, &mut remaining)?;
        }
    }
    idle(repo)?;
    Ok(records)
}

/// A successful append adds just the named snapshot and optional index and
/// data objects. Existing stamps are not a replacement for a full pack check.
pub(super) fn require_append(before: &Objects, after: &Objects, id: &str) -> Result<(), Problem> {
    let expected = format!("snapshots/{id}");
    if before.contains_key(&expected)
        || !after.contains_key(&expected)
        || before
            .iter()
            .any(|(name, stamp)| after.get(name) != Some(stamp))
        || after.keys().any(|name| {
            !before.contains_key(name)
                && *name != expected
                && !name.starts_with("index/")
                && !name.starts_with("data/")
        })
    {
        return Err(Problem::Changed);
    }
    Ok(())
}

/// An offline replica can omit locks altogether. Never accept a nonempty one.
pub(super) fn idle(root: &LocalRoot) -> Result<(), Problem> {
    root.check_path().map_err(|_| Problem::Path)?;
    if safe::metadata(&root.path().join("locks"))
        .map_err(|_| Problem::Path)?
        .is_some()
    {
        let locks = safe::child(root, "locks").map_err(|_| Problem::Path)?;
        if fs::read_dir(locks.path())
            .map_err(|_| Problem::Busy)?
            .next()
            .is_some()
        {
            return Err(Problem::Busy);
        }
    }
    Ok(())
}

/// Non-secret identity stamp. Never substitute metadata equality for restic check.
fn stamp(hash: &mut blake3::Hasher, name: &str, file: &File) -> Result<(), Problem> {
    let (dev, id) = identity(file).map_err(|_| Problem::Path)?;
    let m = file.metadata().map_err(|_| Problem::Path)?;
    let time = m
        .modified()
        .map_err(|_| Problem::Path)?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Problem::Path)?;
    hash.update(name.as_bytes());
    hash.update(&[0]);
    hash.update(&dev.to_le_bytes());
    hash.update(&id.to_le_bytes());
    hash.update(&m.len().to_le_bytes());
    hash.update(&time.as_nanos().to_le_bytes());
    Ok(())
}

/// Collect one level in canonical order; only known ASCII leaves are accepted.
fn names(
    dir: &LocalRoot,
    remaining: &mut usize,
    cancel: &AtomicBool,
) -> Result<Vec<String>, Problem> {
    let mut names = Vec::new();
    for item in fs::read_dir(dir.path()).map_err(|_| Problem::Path)? {
        checkpoint(cancel)?;
        *remaining = remaining.checked_sub(1).ok_or(Problem::Limit)?;
        let leaf = item
            .map_err(|_| Problem::Path)?
            .file_name()
            .into_string()
            .map_err(|_| Problem::Path)?;
        if leaf.len() > 64 || !leaf.is_ascii() {
            return Err(Problem::Path);
        }
        names.push(leaf);
    }
    names.sort_unstable();
    Ok(names)
}

/// Walk only the two standard layout depths. Never follow names from JSON.
fn files(
    dir: &LocalRoot,
    prefix: &str,
    hash: &mut blake3::Hasher,
    remaining: &mut usize,
    cancel: &AtomicBool,
) -> Result<(), Problem> {
    for leaf in names(dir, remaining, cancel)? {
        checkpoint(cancel)?;
        if leaf != ".DS_Store" && (!object_id(&leaf) || !leaf.starts_with(prefix)) {
            return Err(Problem::Path);
        }
        let file = safe::file(dir, &leaf)
            .map_err(|_| Problem::Path)?
            .ok_or(Problem::Busy)?;
        stamp(hash, &leaf, &file)?;
    }
    dir.check_path().map_err(|_| Problem::Path)
}

/// A successful snapshots process must enumerate all snapshot objects, not
/// merely a parseable subset. Timestamps and other fields still come from restic.
pub(super) fn require_listing(
    repo: &LocalRoot,
    entries: &[super::report::Snapshot],
    cancel: &AtomicBool,
) -> Result<(), Problem> {
    let snapshots = safe::child(repo, "snapshots").map_err(|_| Problem::Path)?;
    let mut remaining = 4097;
    let objects = names(&snapshots, &mut remaining, cancel)?;
    let mut ids: Vec<_> = entries.iter().map(|s| s.id.as_str()).collect();
    ids.sort_unstable();
    if !objects
        .iter()
        .map(String::as_str)
        .filter(|id| *id != ".DS_Store")
        .eq(ids)
    {
        return Err(Problem::Incomplete);
    }
    snapshots.check_path().map_err(|_| Problem::Path)
}

/// Do not initialize an empty directory or treat partial repositories as healthy.
pub(super) fn observe(repo: &LocalRoot, cancel: &AtomicBool) -> Result<blake3::Hash, Problem> {
    idle(repo)?;
    let mut hash = blake3::Hasher::new();
    let mut remaining = ENTRY_LIMIT;
    stamp(&mut hash, "root", repo.directory())?;
    let config = safe::file(repo, "config")
        .map_err(|_| Problem::Path)?
        .ok_or(Problem::Path)?;
    stamp(&mut hash, "config", &config)?;
    for name in ["keys", "index", "snapshots", "data"] {
        let dir = safe::child(repo, name).map_err(|_| Problem::Path)?;
        stamp(&mut hash, name, dir.directory())?;
        if name != "data" {
            files(&dir, "", &mut hash, &mut remaining, cancel)?;
            continue;
        }
        for prefix in names(&dir, &mut remaining, cancel)? {
            if prefix == ".DS_Store" {
                safe::file(&dir, &prefix)
                    .map_err(|_| Problem::Path)?
                    .ok_or(Problem::Busy)?;
                continue;
            }
            if prefix.len() != 2
                || !prefix
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                return Err(Problem::Path);
            }
            let shard = safe::child(&dir, &prefix).map_err(|_| Problem::Path)?;
            stamp(&mut hash, &prefix, shard.directory())?;
            files(&shard, &prefix, &mut hash, &mut remaining, cancel)?;
        }
        dir.check_path().map_err(|_| Problem::Path)?;
    }
    idle(repo)?;
    Ok(hash.finalize())
}
