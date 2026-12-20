//! The encrypted, complete file tree stored by each snapshot archive.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Metadata bound for both locally serialized and remotely read indexes.
pub(super) const INDEX_LIMIT: u64 = 16 * 1024 * 1024;
/// Maximum directory nesting, checked before walking or creating a restore tree.
pub(super) const MAX_DEPTH: usize = 64;
/// Stable logical prefix for snapshot archives.
const INDEX: &str = "bki-v1-";
/// Stable logical prefix for blob archives.
const BLOB: &str = "bkb-v1-";

/// Full directory inventory: not a delta chain and not a live drive version.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    /// Incompatible versions are rejected before touching a restore destination.
    pub version: u32,
    /// User-selected independent backup set label.
    pub job: String,
    /// Stable id (also the original archive name, even when migrated).
    pub id: String,
    /// Explicit directory entries preserve empty folders.
    pub entries: BTreeMap<String, Entry>,
}

/// Only regular files and real directories are supported in v1.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Entry {
    Directory,
    File(Blob),
}

/// Verified file content, shared by as many snapshots as necessary.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Blob {
    /// Empty files need no separate archive.
    pub archive: Option<String>,
    /// Entire original file length.
    pub size: u64,
    /// Entire original file digest (independent of the physical shard layout).
    pub hash: String,
}

/// Portable backup-set label (the same label must not be reused for another folder).
pub(super) fn check_job(job: &str) -> Result<()> {
    ensure!(
        !job.is_empty()
            && job.len() <= 32
            && job
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "backup NAME must be 1–32 lowercase ASCII letters, numbers, or hyphens"
    );
    Ok(())
}

/// Longer than every native NAME; backup CLI jobs cannot select this namespace.
pub(super) fn transfer_job(job: &str) -> bool {
    job.strip_prefix("r3-").is_some_and(|key| hex(key, 32))
}

/// Snapshot id with a sortable ID allocation timestamp and 128 bits of randomness.
pub(super) fn new_snapshot_id(job: &str) -> Result<String> {
    let ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis(),
    )?;
    Ok(format!("{INDEX}{job}-{ms:016x}-{}", random()?))
}

/// Random id, independent of path, file hash or archive contents.
pub(super) fn new_blob_id() -> Result<String> {
    Ok(format!("{BLOB}{}", random()?))
}

/// True for a canonical id in the requested set; no provider path input allowed.
pub(super) fn snapshot_id(job: &str, id: &str) -> bool {
    id.strip_prefix(&format!("{INDEX}{job}-"))
        .and_then(|tail| tail.split_once('-'))
        .is_some_and(|(ms, rand)| hex(ms, 16) && hex(rand, 32))
}

/// Decode only the reserved repository transfer namespace, never a user job.
#[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
pub(crate) fn valid_transfer_snapshot(job: &str, id: &str) -> bool {
    job.strip_prefix("r3-").is_some_and(|key| hex(key, 32)) && snapshot_id(job, id)
}

/// True only for this format's IDs (not the ID of an unrelated put archive).
pub(super) fn blob_id(id: &str) -> bool {
    id.strip_prefix(BLOB).is_some_and(|suffix| hex(suffix, 32))
}

/// Reject noncanonical hex encodings and separators.
fn hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Returns 128 bits selected from the existing random-id helper.
fn random() -> Result<String> {
    Ok(crate::mount::namespace::random_id()?[..32].to_owned())
}

/// Reject traversal, unsupported names, and pathologically deep trees.
pub(super) fn check_path(path: &str) -> Result<()> {
    ensure!(
        path.split('/').count() <= MAX_DEPTH,
        "backup path is too deep"
    );
    crate::mount::namespace::valid_path(path)
}

/// Validate the full tree and blob references before uploading the index or restoring.
pub(super) fn validate(snapshot: &Snapshot, job: &str, id: &str) -> Result<()> {
    ensure!(
        snapshot.version == 1 && snapshot.job == job && snapshot.id == id && snapshot_id(job, id),
        "backup index identity or version mismatch"
    );
    let mut folded = BTreeSet::new();
    let mut archives = BTreeMap::new();
    for (path, entry) in &snapshot.entries {
        check_path(path).with_context(|| format!("invalid backup path {path:?}"))?;
        ensure!(
            folded.insert(path.to_lowercase()),
            "case-colliding backup path: {path:?}"
        );
        if let Some((parent, _)) = path.rsplit_once('/') {
            ensure!(
                matches!(snapshot.entries.get(parent), Some(Entry::Directory)),
                "missing directory for backup entry {path:?}"
            );
        }
        if let Entry::File(blob) = entry {
            ensure!(hex(&blob.hash, 64), "invalid backup file digest");
            match &blob.archive {
                None => ensure!(
                    blob.size == 0 && blob.hash == blake3::hash(b"").to_hex().as_str(),
                    "invalid empty backup file"
                ),
                Some(id) => {
                    ensure!(blob.size > 0 && blob_id(id), "invalid backup file archive");
                    let reference = (blob.size, &blob.hash);
                    ensure!(
                        archives
                            .insert(id, reference)
                            .is_none_or(|old| old == reference),
                        "inconsistent backup file archive"
                    );
                }
            }
        }
    }
    Ok(())
}
