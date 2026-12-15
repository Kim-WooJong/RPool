//! Read-only listing of a pool's drive (the virtual drive namespace) straight
//! from the pool-sync metadata in the cloud: folder and file names with
//! sizes, no workspace needed and nothing written to the pool (only this
//! PC's Library cache, see `browse_cache`).
//!
//! CONTRACT (shared by the backend and the GUI Library): keep these types
//! and the `browse` signature stable.

/// One entry of the drive, `/`-separated path relative to the drive root.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct BrowseEntry {
    /// Drive path (`/`-separated, relative to the root).
    pub path: String,
    /// Plaintext size in bytes; 0 for directories.
    pub size: u64,
    /// Directory (explicit or implied by a file below it).
    pub is_dir: bool,
}

/// Result of [`browse`]: the drive listing of one pool, shown by the GUI
/// Library and `rpool pool browse`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PoolBrowse {
    /// Pool name.
    pub pool: String,
    /// "v6" or "none" (the pool has no pool-sync drive yet).
    pub mode: String,
    /// Sorted by path; directories are listed explicitly (also implied ones).
    pub entries: Vec<BrowseEntry>,
    /// Conflict copies and other notes worth showing, human readable.
    pub notes: Vec<String>,
    /// GUI-only metadata; the CLI JSON and persisted cache formats stay unchanged.
    #[serde(skip)]
    pub(crate) versions: Versions,
}

use crate::mount::peer_projection::{Conflict, Resolved};
use std::sync::Arc;

pub(crate) type Versions = std::collections::BTreeMap<String, FileVersion>;

/// Durable metadata for one visible path (or a path hidden by a local deletion).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FileVersion {
    /// The committed revision displayed at this path. In a conflict this can
    /// be the common ancestor rather than the latest edit.
    pub(crate) visible: Option<ObservedRevision>,
    pub(crate) conflict: Option<Arc<Conflict>>,
    pub(crate) pending: Option<LocalChange>,
    /// Metadata of `visible`, not necessarily the overlay shown by a mount.
    pub(crate) stored: Option<StoredContent>,
}

/// The manifest dates the stored copy, not the original file's last edit.
/// Only the member's own content hash and size identify a file within a pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StoredContent {
    pub(crate) hash: blake3::Hash,
    pub(crate) size: u64,
    pub(crate) created_unix: u64,
}

impl FileVersion {
    /// A local overlay can have exactly the old file's size. Never borrow its
    /// predecessor's date or identity, nor guess which conflict copy to use.
    pub(crate) fn published_content(&self, size: u64) -> Option<StoredContent> {
        if self.pending.is_some() || self.conflict.is_some() || self.visible.as_ref()?.id.is_empty() {
            return None;
        }
        self.stored.filter(|content| content.size == size)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ObservedRevision {
    pub(crate) id: String,
    pub(crate) worker: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalChange {
    Saved,
    Unpublished,
    Deleted,
}

/// Attach conflict information to the logical path and each visible alias.
/// Never infer a conflict from a name, wall-clock order, or byte size.
pub(crate) fn file_versions(
    files: &std::collections::BTreeMap<String, Resolved>,
    conflicts: &[Conflict],
) -> Versions {
    let mut versions: Versions = files
        .iter()
        .map(|(path, r)| {
            (
                path.clone(),
                FileVersion {
                    visible: Some(ObservedRevision {
                        id: r.event_id.clone(),
                        worker: r.event.worker.clone(),
                    }),
                    stored: r.event.content.as_ref().and_then(|content| {
                        Some(StoredContent {
                            hash: blake3::Hash::from_hex(&content.hash).ok()?,
                            size: content.size,
                            created_unix: content.manifest.created_unix,
                        })
                    }),
                    ..Default::default()
                },
            )
        })
        .collect();
    for conflict in conflicts {
        let group = Arc::new(conflict.clone());
        for path in std::iter::once(&conflict.path)
            .chain(&conflict.originals)
            .chain(conflict.branches.iter().filter_map(|b| b.file.as_ref()))
        {
            versions.entry(path.clone()).or_default().conflict = Some(group.clone());
        }
    }
    versions
}

/// Lists the drive of `pool` from its cloud metadata. Read-only in the
/// cloud; it only rewrites this PC's Library cache. Blocking: call it off
/// the UI thread.
///
/// v6 events are collected and projected directly without any workspace.
/// Events read before (the Library cache) are not read again: every replica
/// is listed and only new records are fetched.
pub(crate) fn browse(rclone: &str, pool: &str) -> anyhow::Result<PoolBrowse> {
    browse_observed(rclone, pool, |_, _, _| {})
}

/// Capture only the cloud generation actually projected by this scan. Local
/// mount listings, caches, older fallbacks and unknown migrations grant no pin.
pub(crate) fn browse_observed(
    rclone: &str,
    pool: &str,
    mut observe: impl FnMut(&[String], Option<&str>, &crate::mount::folders::Records),
) -> anyhow::Result<PoolBrowse> {
    // A pool mounted here is listed from its workspace: instant, and current.
    if let Some(local) = super::browse_local::browse_mounted(pool)? {
        return Ok(local);
    }
    use crate::mount::metadata_browse::{Snapshot, Source};
    use anyhow::Context;
    let policy = super::load_pool_store()?
        .pools
        .get(pool)
        .cloned()
        .with_context(|| format!("pool not found: {pool}"))?;
    super::validate_pool(&policy)?;
    // Independent cloud reads at the same time: the generations, the
    // migration journal and (speculatively) the records of the generation
    // listed last time on this PC.
    let (generations, journal, mut prior) = std::thread::scope(|scope| {
        let generations =
            scope.spawn(|| super::browse_generations::discover(rclone, pool, &policy.remotes));
        let journal = scope.spawn(|| crate::migration::drive_journal::known(rclone, pool));
        let prior = super::browse_cache::load(pool, &policy).map(|cached| {
            let listed = Source::open(rclone, pool, &policy, cached.epoch.as_deref())
                .and_then(|source| source.list().map(|listed| (source, listed)));
            (cached, listed.ok())
        });
        (
            generations
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            journal
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            prior,
        )
    });
    let mut generations = generations?;
    // A pool migration may have adopted the drive into a newer generation
    // (and superseded the one it came from).
    let mut migration_note = None;
    match journal {
        Ok(known) => {
            generations = crate::migration::drive_generations::effective(generations, &known)
        }
        Err(error) => {
            migration_note = Some(format!(
                "pool migrations could not be checked ({error:#}); the newest generation is shown"
            ))
        }
    }
    // Newest generation first; fall back to older ones only if it cannot be
    // interpreted as a drive (for example only name records).
    for (index, generation) in generations.iter().enumerate() {
        let epoch = generation.epoch.as_deref();
        // The cache counts only for the generation it was taken from.
        let reuse = match prior.take() {
            Some(entry) if entry.0.epoch.as_deref() == epoch => Some(entry),
            other => {
                prior = other;
                None
            }
        };
        let cached = reuse.is_some();
        let (snapshot, listed) = match reuse {
            Some((cached, listed)) => (cached.snapshot, listed),
            None => (Snapshot::default(), None),
        };
        let (source, listed) = match listed {
            Some(pair) => pair,
            None => {
                let source = Source::open(rclone, pool, &policy, epoch)?;
                let listed = source.list()?;
                (source, listed)
            }
        };
        // Includes checkpointed events (deleted from the event folder).
        let outcome = source.refresh(&listed, snapshot)?;
        let projected = project_events(&outcome.snapshot.events)?;
        if projected.is_some() || !outcome.snapshot.folders.is_empty() {
            let (files, conflicts, versions) = projected.unwrap_or_default();
            if outcome.changed || !cached {
                if let Err(error) =
                    super::browse_cache::save(pool, &policy, epoch, &outcome.snapshot)
                {
                    eprintln!("Library cache of {pool} not saved: {error:#}");
                }
            }
            let folders = crate::mount::folders::projected(
                &outcome.snapshot.folders,
                &files.keys().cloned().collect(),
            );
            let mut result = listing(pool, "v6", files, &conflicts, &folders);
            result.versions = versions;
            if let Some(epoch) = epoch {
                result.notes.insert(0, generation_note(epoch));
            }
            let older = generations.len() - index - 1;
            if older > 0 {
                result.notes.insert(
                    usize::from(epoch.is_some()),
                    format!("{older} older metadata generation(s) are not shown"),
                );
            }
            if migration_note.is_none() && index == 0 {
                observe(&policy.remotes, epoch, &outcome.snapshot.folders);
            }
            result.notes.extend(migration_note);
            return Ok(result);
        }
    }
    Ok(PoolBrowse {
        pool: pool.into(),
        mode: "none".into(),
        ..Default::default()
    })
}

/// The listing of `pool` from this PC's Library cache only (no network),
/// with the Unix time it was saved; `None` without a usable cache. It may
/// be out of date: show it until [`browse`] returns.
pub(crate) fn browse_cached(pool: &str) -> Option<(PoolBrowse, u64)> {
    let policy = super::load_pool_store().ok()?.pools.get(pool).cloned()?;
    let cached = super::browse_cache::load(pool, &policy)?;
    let projected = project_events(&cached.snapshot.events).ok()?;
    if projected.is_none() && cached.snapshot.folders.is_empty() {
        return None;
    }
    let (files, conflicts, versions) = projected.unwrap_or_default();
    let folders = crate::mount::folders::projected(
        &cached.snapshot.folders,
        &files.keys().cloned().collect(),
    );
    let mut result = listing(pool, "v6", files, &conflicts, &folders);
    result.versions = versions;
    if let Some(epoch) = &cached.epoch {
        result.notes.insert(0, generation_note(epoch));
    }
    Some((result, cached.saved_unix))
}

/// Note naming the metadata generation (epoch prefix) a listing came from.
fn generation_note(epoch: &str) -> String {
    format!(
        "metadata generation {} (after Apply pool changes or a pool migration)",
        &epoch[..epoch.len().min(12)]
    )
}

/// Visible file path -> size in bytes.
type Files = std::collections::BTreeMap<String, u64>;
/// Concurrent-edit conflicts of the projection.
type Conflicts = Vec<crate::mount::peer_projection::Conflict>;
type VersionedFiles = (Files, Conflicts, Versions);

/// `None` when no v6 events exist in any replica.
#[cfg(test)]
fn project_v6(
    stores: &[&dyn crate::mount::pool_sync::EventStore],
) -> anyhow::Result<Option<VersionedFiles>> {
    project_events(&crate::mount::pool_sync::collect(
        stores,
        &Default::default(),
    )?)
}

/// Visible files and conflicts of `events` (v6 peer projection); `None`
/// when there are no events.
fn project_events(
    events: &crate::mount::pool_sync::Events,
) -> anyhow::Result<Option<VersionedFiles>> {
    if events.is_empty() {
        return Ok(None);
    }
    let projection = crate::mount::peer_projection::project(events)?;
    let versions = file_versions(&projection.files, &projection.conflicts);
    let files = projection
        .files
        .into_iter()
        .filter_map(|(path, r)| r.event.content.map(|c| (path, c.size)))
        .collect();
    Ok(Some((files, projection.conflicts, versions)))
}

/// Builds the sorted [`PoolBrowse`] from files (adding implied
/// directories) with one note per conflict.
fn listing(
    pool: &str,
    mode: &str,
    files: Files,
    conflicts: &Conflicts,
    folders: &std::collections::BTreeSet<String>,
) -> PoolBrowse {
    let mut all: std::collections::BTreeMap<String, BrowseEntry> = Default::default();
    for path in folders {
        all.insert(
            path.clone(),
            BrowseEntry {
                path: path.clone(),
                size: 0,
                is_dir: true,
            },
        );
    }
    for (path, size) in files {
        let mut prefix = String::new();
        let parts: Vec<_> = path.split('/').collect();
        for part in &parts[..parts.len() - 1] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            all.entry(prefix.clone()).or_insert_with(|| BrowseEntry {
                path: prefix.clone(),
                size: 0,
                is_dir: true,
            });
        }
        all.insert(
            path.clone(),
            BrowseEntry {
                path,
                size,
                is_dir: false,
            },
        );
    }
    let notes: Vec<String> = conflicts
        .iter()
        .map(|c| {
            let copies: Vec<_> = c
                .branches
                .iter()
                .map(|b| match &b.file {
                    Some(file) => format!("{file} (by {})", b.worker),
                    None => format!("<no visible copy> (by {})", b.worker),
                })
                .collect();
            let mut note = format!("conflict at {}: {}", c.path, copies.join(", "));
            if !c.originals.is_empty() {
                note.push_str(&format!("; original: {}", c.originals.join(", ")));
            }
            if c.original_unavailable {
                note.push_str("; original unavailable");
            }
            if c.ambiguous_original {
                note.push_str("; ambiguous original");
            }
            note
        })
        .collect();
    PoolBrowse {
        pool: pool.into(),
        mode: mode.into(),
        entries: all.into_values().collect(),
        notes,
        versions: Versions::new(),
    }
}

#[cfg(test)]
#[path = "browse_tests.rs"]
mod tests;

#[cfg(test)]
#[test]
fn browse_search_uses_member_hash_and_length_but_pack_creation_time() {
    use crate::mount::{PackSlice, TestContent, TestEvent};

    let member = |path: &str, offset: u64| {
        let event = TestEvent {
            version: 3,
            worker: "pc".into(),
            device: "pc".into(),
            path: path.into(),
            parents: vec![],
            moved: None,
            content: Some(TestContent {
                hash: blake3::hash(path.as_bytes()).to_hex().to_string(),
                size: 1,
                pack: Some(PackSlice { offset }),
                manifest: crate::models::Manifest {
                    version: 2,
                    archive_id: "pack".into(),
                    original_name: "pack".into(),
                    original_size: 2,
                    shard_size: 2,
                    created_unix: 123,
                    content_root_blake3: blake3::hash(b"ab").to_hex().to_string(),
                    coding: None,
                    shards: vec![],
                    shared: None,
                },
            }),
        };
        let event_id = event.id().unwrap();
        (path.to_owned(), Resolved { event_id, event })
    };
    let versions = file_versions(&[member("a", 0), member("b", 1)].into(), &[]);
    let first = versions["a"].published_content(1).unwrap();
    assert_eq!(first.hash, blake3::hash(b"a"));
    assert_eq!(first.created_unix, 123);
    assert_ne!(first.hash, versions["b"].published_content(1).unwrap().hash);
    assert!(versions["a"].published_content(2).is_none());
}
