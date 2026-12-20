//! What the monitor thread could, and could not, read of the namespace.
//!
//! The namespace mutex can be held for a long time by a writer (a save, a
//! directory move). The monitor thread never waits for it: one bounded
//! `try_lock` per tick yields `Ready`, `Busy` or `Unavailable`.
//!
//! * `Busy` is transient. `net-status.json` is left byte-for-byte as the last
//!   valid sample wrote it, so its `updated_unix` keeps telling every reader,
//!   old or new, how old the figures are, and it goes stale (fail closed)
//!   after `STATUS_STALE_SECONDS`. Nothing fresh is written that could be read
//!   as an empty queue. Readers that know this file learn *why* from
//!   [`NamespaceBusy`], a separate side-file that old readers never open.
//! * `Unavailable` (poisoned mutex) is final, exactly as before.
use super::files::{metadata_dir, write_json_atomic, STATUS_STALE_SECONDS};
use super::model::{Backlog, MountEntry};
use super::sampler::PendingItem;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Current [`NamespaceBusy::version`].
pub(crate) const BUSY_VERSION: u32 = 1;
/// Side-file next to `net-status.json`; present only while the namespace is busy.
pub(crate) const BUSY_FILE: &str = "net-busy.json";

/// One bounded look at the namespace.
pub(crate) enum Observed {
    /// A real observation of the queue and the unpublished-event counts.
    Ready(Vec<PendingItem>, Backlog),
    /// The namespace is locked by a writer right now. Says nothing about the
    /// queue and must never be turned into an empty one.
    Busy,
    /// The namespace can never be read again (poisoned): stop sampling.
    Unavailable,
}

/// A single nonblocking observation.
pub(crate) type ObserveFn = Box<dyn FnMut() -> Observed + Send>;

/// Adapts an observer that cannot report `Busy` (`None` is `Unavailable`).
#[cfg(test)]
pub(crate) fn from_queue(mut queue: super::runtime::QueueFn) -> ObserveFn {
    Box::new(move || match queue() {
        Some((pending, unpublished)) => Observed::Ready(pending, unpublished),
        None => Observed::Unavailable,
    })
}

/// Transient note that this run's monitor currently cannot read the namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NamespaceBusy {
    /// Format version ([`BUSY_VERSION`]).
    pub version: u32,
    /// The registered run that wrote this note; never a pool-wide aggregate.
    pub mount_id: String,
    /// Last tick that found the namespace busy, Unix seconds. Stale like the
    /// status after `STATUS_STALE_SECONDS`.
    pub updated_unix: u64,
    /// First tick of this uninterrupted busy period, Unix seconds.
    pub busy_since_unix: u64,
    /// `updated_unix` of the last `net-status.json` this run published. The
    /// figures in that file, if it is still the newest, are that old.
    pub held_status_unix: Option<u64>,
}

impl NamespaceBusy {
    /// True when this note was written by `entry`'s run and is still live.
    pub(crate) fn matches_mount(&self, entry: &MountEntry, now: u64) -> bool {
        self.version == BUSY_VERSION
            && !self.mount_id.is_empty()
            && self.mount_id == entry.id
            && self.updated_unix >= entry.started_unix
            && self.busy_since_unix <= self.updated_unix
            && now
                .checked_sub(self.updated_unix)
                .is_some_and(|age| age <= STATUS_STALE_SECONDS)
    }
}

/// Location of the busy note of a mount.
pub(crate) fn busy_path(workspace: &Path) -> PathBuf {
    metadata_dir(workspace).join(BUSY_FILE)
}

/// Records one more busy tick (atomic replace; the status file is untouched).
pub(crate) fn note_busy(
    workspace: &Path,
    mount_id: &str,
    now: u64,
    busy_since_unix: u64,
    held_status_unix: Option<u64>,
) -> std::io::Result<()> {
    write_json_atomic(
        &busy_path(workspace),
        &NamespaceBusy {
            version: BUSY_VERSION,
            mount_id: mount_id.to_owned(),
            updated_unix: now,
            busy_since_unix,
            held_status_unix,
        },
    )
}

/// Removes the busy note; call after a fresh status was published.
pub(crate) fn clear_busy(workspace: &Path) {
    let _ = std::fs::remove_file(busy_path(workspace));
}

/// The live busy note of `entry`, if its run is currently locked out of the
/// namespace. `None` is "not known to be busy", not "idle".
pub(crate) fn read_busy(entry: &MountEntry, now: u64) -> Option<NamespaceBusy> {
    let bytes = std::fs::read(busy_path(Path::new(&entry.workspace))).ok()?;
    serde_json::from_slice::<NamespaceBusy>(&bytes)
        .ok()
        .filter(|busy| busy.matches_mount(entry, now))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(workspace: &Path) -> MountEntry {
        MountEntry {
            id: "run-1".into(),
            pool: "p".into(),
            workspace: workspace.display().to_string(),
            mountpoint: "/m".into(),
            frontend: "dav".into(),
            pid: 1,
            started_unix: 100,
            process_identity: None,
        }
    }

    #[test]
    fn busy_note_is_bound_to_its_run_and_expires() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(metadata_dir(root.path())).unwrap();
        let entry = entry(root.path());
        assert_eq!(read_busy(&entry, 200), None);
        note_busy(root.path(), "run-1", 200, 190, Some(189)).unwrap();
        let busy = read_busy(&entry, 200).unwrap();
        assert_eq!(busy.busy_since_unix, 190);
        assert_eq!(busy.held_status_unix, Some(189));
        // Same fail-closed window as the status file, and never from the future.
        assert!(read_busy(&entry, 200 + STATUS_STALE_SECONDS).is_some());
        assert_eq!(read_busy(&entry, 201 + STATUS_STALE_SECONDS), None);
        assert_eq!(read_busy(&entry, 199), None);
        // Another run, or an earlier run's leftover, is not this mount's note.
        let mut other = entry.clone();
        other.id = "run-2".into();
        assert_eq!(read_busy(&other, 200), None);
        let mut restarted = entry.clone();
        restarted.started_unix = 201;
        assert_eq!(read_busy(&restarted, 202), None);
        std::fs::write(busy_path(root.path()), b"{broken").unwrap();
        assert_eq!(read_busy(&entry, 200), None);
        note_busy(root.path(), "run-1", 200, 190, None).unwrap();
        clear_busy(root.path());
        assert_eq!(read_busy(&entry, 200), None);
        clear_busy(root.path()); // idempotent
    }

    #[test]
    fn unknown_version_or_inverted_times_are_not_trusted() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(metadata_dir(root.path())).unwrap();
        let entry = entry(root.path());
        let good = NamespaceBusy {
            version: BUSY_VERSION,
            mount_id: "run-1".into(),
            updated_unix: 200,
            busy_since_unix: 190,
            held_status_unix: None,
        };
        assert!(good.matches_mount(&entry, 200));
        let mut bad = good.clone();
        bad.version += 1;
        assert!(!bad.matches_mount(&entry, 200));
        let mut bad = good.clone();
        bad.busy_since_unix = 201;
        assert!(!bad.matches_mount(&entry, 200));
        let mut bad = good;
        bad.mount_id.clear();
        let mut empty_entry = entry.clone();
        empty_entry.id.clear();
        assert!(!bad.matches_mount(&empty_entry, 200));
    }

    #[test]
    fn queue_adapter_maps_none_to_unavailable_never_busy() {
        let mut calls = 0;
        let mut observe = from_queue(Box::new(move || {
            calls += 1;
            (calls == 1).then(|| (vec![], Backlog::default()))
        }));
        assert!(
            matches!(observe(), Observed::Ready(p, b) if p.is_empty() && b == Backlog::default())
        );
        assert!(matches!(observe(), Observed::Unavailable));
    }
}
