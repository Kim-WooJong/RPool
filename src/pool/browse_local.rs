//! Library listing of a pool that is mounted on this PC, read from the
//! running mount's workspace instead of the cloud: no metadata download, and
//! files saved but not uploaded yet are listed too (as the drive shows them).
use super::browse::{file_versions, BrowseEntry, LocalChange, PoolBrowse};
use crate::mount::namespace::Namespace;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MountedStamp {
    mount: String,
    files: [(u64, Option<std::time::SystemTime>); 2],
    pub(crate) writable_native: bool,
    pub(crate) generation: u64,
}

impl MountedStamp {
    /// Bind organizer approval to this observed session and exact namespace
    /// generation without publishing a workspace path or process identifier.
    pub(crate) fn organizer_key(&self) -> String {
        let mut h = blake3::Hasher::new_derive_key("RPool organizer workspace v1");
        h.update(self.mount.as_bytes());
        h.update(&self.generation.to_le_bytes());
        h.update(&[u8::from(self.writable_native)]);
        h.finalize().to_hex().to_string()
    }

    pub(crate) fn is_session(&self, id: &str) -> bool {
        self.writable_native && self.mount == id
    }

    pub(crate) fn matches(&self, entry: &crate::monitor::model::MountEntry) -> bool {
        owner_stamp(entry).is_ok_and(|current| self.same_files(&current))
    }

    fn same_files(&self, other: &Self) -> bool {
        self.mount == other.mount
            && self.files == other.files
            && self.writable_native == other.writable_native
    }
}

pub(crate) enum MountedRead {
    Absent,
    Ambiguous,
    Unchanged,
    Busy,
    Changed(PoolBrowse, MountedStamp),
}

fn owner_stamp(entry: &crate::monitor::model::MountEntry) -> anyhow::Result<MountedStamp> {
    let channel = crate::drive_history::app_session::channel(entry)?;
    let mut value = stamp(Path::new(&entry.workspace), &entry.id)?;
    if entry.frontend == "explorer" {
        value.writable_native = crate::drive_history::drop_import::ready_file(&channel, &entry.id).is_file();
    }
    Ok(value)
}

fn stamp(workspace: &Path, mount: &str) -> anyhow::Result<MountedStamp> {
    let mut files = [(0, None); 2];
    for (i, name) in ["namespace.json", "namespace.journal"].iter().enumerate() {
        match std::fs::metadata(workspace.join(name)) {
            Ok(metadata) => files[i] = (metadata.len(), Some(metadata.modified()?)),
            Err(error) if i == 1 && error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(MountedStamp {
        mount: mount.into(),
        files,
        generation: 0, // Only filled from the namespace that produced the listing.
        writable_native: crate::drive_history::drop_import::ready_file(workspace, mount).is_file(),
    })
}

/// A GUI auto-refresh never calls rclone or writes a registry/cache file.
pub(crate) fn refresh_mounted(
    pool: &str,
    previous: Option<&MountedStamp>,
) -> anyhow::Result<MountedRead> {
    let mount = match unique_mount(pool, crate::drive_history::app_session::owners(pool)?) {
        Ok(Some(mount)) => mount,
        Ok(None) => return Ok(MountedRead::Absent),
        Err(()) => return Ok(MountedRead::Ambiguous),
    };
    read_consistent(&mount, previous, || list_mount(&mount))
}

fn read_consistent(
    mount: &crate::monitor::model::MountEntry,
    previous: Option<&MountedStamp>,
    mut read: impl FnMut() -> Option<(PoolBrowse, u64)>,
) -> anyhow::Result<MountedRead> {
    for _ in 0..3 {
        let mut before = match owner_stamp(mount) {
            Ok(stamp) => stamp,
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(MountedRead::Absent);
            }
            Err(error) => return Err(error),
        };
        if previous.is_some_and(|previous| previous.same_files(&before)) {
            return Ok(MountedRead::Unchanged);
        }
        let browse = read();
        if owner_stamp(mount).is_ok_and(|after| after == before) {
            let (browse, generation) =
                browse.ok_or_else(|| anyhow::anyhow!("mounted workspace listing unavailable"))?;
            before.generation = generation;
            return Ok(MountedRead::Changed(browse, before));
        }
    }
    // An active writer is not a failed remote sync. Keep the last listing
    // and retry at the next bounded GUI tick.
    Ok(MountedRead::Busy)
}

/// The listing of `pool` from a running mount's workspace, or None when no
/// mount of it runs here or its namespace cannot be read (the caller then
/// lists the cloud).
pub(crate) fn browse_mounted(pool: &str) -> anyhow::Result<Option<PoolBrowse>> {
    let mount = unique_mount(pool, crate::drive_history::app_session::owners(pool)?)
        .map_err(|()| anyhow::anyhow!("Multiple workspaces for this pool are mounted; unmount the others before browsing this view"))?;
    Ok(mount.and_then(|mount| list_mount(&mount).map(|(browse, _)| browse)))
}

fn unique_mount(
    pool: &str,
    mounts: Vec<crate::monitor::model::MountEntry>,
) -> Result<Option<crate::monitor::model::MountEntry>, ()> {
    let mut selected = mounts.into_iter().filter(|mount| mount.pool == pool);
    let first = selected.next();
    if selected.next().is_some() {
        Err(())
    } else {
        Ok(first)
    }
}

fn list_mount(mount: &crate::monitor::model::MountEntry) -> Option<(PoolBrowse, u64)> {
    let state = Namespace::load_existing(Path::new(&mount.workspace)).ok()?;
    let mut result = listing_of(&state)?;
    result.pool = mount.pool.clone();
    if mount.frontend == "explorer" {
        result.mode = "v6-explorer".into();
    } else {
        result.notes.insert(0, format!(
            "Listed from the drive mounted at {} on this PC (includes files not uploaded yet)",
            mount.mountpoint
        ));
    }
    Some((result, state.generation))
}

#[cfg(test)]
fn listing(workspace: &Path) -> Option<PoolBrowse> {
    listing_of(&Namespace::load_existing(workspace).ok()?)
}

/// Construct the listing and its generation from the same durable snapshot.
fn listing_of(state: &Namespace) -> Option<PoolBrowse> {
    let projection = state.full_projection().ok()?;
    let mut versions = file_versions(&projection.files, &projection.conflicts);
    let mut files = BTreeMap::new();
    for (path, revision) in &*projection.files {
        let Some(content) = &revision.event.content else {
            continue;
        };
        files.insert(path.clone(), content.size);
        if revision.event.device == state.device && !state.published.contains(&revision.event_id) {
            versions.entry(path.clone()).or_default().pending = Some(LocalChange::Unpublished);
        }
    }
    for (path, index) in state.display_pending(&projection.files).ok()? {
        let version = versions.entry(path.clone()).or_default();
        let intent = &state.pending[index];
        if intent.spool.is_some() {
            files.insert(path, intent.size);
            version.pending = Some(LocalChange::Saved);
        } else {
            files.remove(&path);
            version.pending = Some(LocalChange::Deleted);
        }
    }
    let mut all: BTreeMap<String, BrowseEntry> = BTreeMap::new();
    let add_dirs = |path: &str, all: &mut BTreeMap<String, BrowseEntry>| {
        let mut prefix = String::new();
        for part in path.split('/') {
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
    };
    for dir in &state.directories {
        add_dirs(dir, &mut all);
    }
    for (path, size) in files {
        if let Some((parent, _)) = path.rsplit_once('/') {
            add_dirs(parent, &mut all);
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
    Some(PoolBrowse {
        pool: String::new(),
        mode: "v6-mounted".into(),
        entries: all.into_values().collect(),
        notes: Vec::new(),
        versions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounted_workspace_lists_pending_files_and_folders() {
        let root = tempfile::tempdir().unwrap();
        let drive = crate::mount::virtual_drive::fixture(root.path());
        let core = crate::mount::fs_core::FsCore::new(std::sync::Arc::new(drive)).unwrap();
        core.mkdir("docs").unwrap();
        core.mkdir("empty").unwrap();
        let handle = core
            .open(
                "docs/new.txt",
                crate::mount::fs_core::Access::Write {
                    truncate: true,
                    append: false,
                },
                true,
                false,
            )
            .unwrap();
        core.write_at(handle, 0, b"hello").unwrap();
        core.release(handle).unwrap();
        let listed = listing(root.path()).unwrap();
        let find = |p: &str| listed.entries.iter().find(|e| e.path == p).cloned();
        assert_eq!(
            find("docs/new.txt").map(|e| (e.size, e.is_dir)),
            Some((5, false))
        );
        assert!(find("docs").unwrap().is_dir);
        assert!(find("empty").unwrap().is_dir);
        assert_eq!(
            listed.versions["docs/new.txt"].pending,
            Some(LocalChange::Saved)
        );
        let missing = root.path().join("missing");
        assert!(listing(&missing).is_none());
        assert!(!missing.exists());
    }

    #[test]
    fn active_journal_changes_defer_local_refresh_instead_of_failing_it() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("namespace.json"), b"fixture").unwrap();
        let mount = crate::monitor::model::MountEntry {
            id: "mount".into(),
            pool: "test".into(),
            workspace: root.path().display().to_string(),
            mountpoint: "unused".into(),
            frontend: "test".into(),
            pid: 1,
            started_unix: 0,
            process_identity: None,
        };
        let mut attempts = 0;
        let result = read_consistent(&mount, None, || {
            attempts += 1;
            std::fs::write(root.path().join("namespace.journal"), vec![1; attempts]).unwrap();
            Some((PoolBrowse::default(), 9))
        })
        .unwrap();
        assert!(matches!(result, MountedRead::Busy));
        assert_eq!(attempts, 3);
        assert!(matches!(
            read_consistent(&mount, None, || Some((PoolBrowse::default(), 9))).unwrap(),
            MountedRead::Changed(_, stamp) if stamp.generation == 9
        ));
    }

    #[test]
    fn sealed_write_invalidates_mounted_stamp_using_journal() {
        let root = tempfile::tempdir().unwrap();
        let drive = crate::mount::virtual_drive::fixture(root.path());
        let before = stamp(root.path(), "live-session").unwrap();
        drive.create_directory("added").unwrap();
        let changed = stamp(root.path(), "live-session").unwrap();
        assert_ne!(before, changed);
        assert_ne!(changed, stamp(root.path(), "new-session").unwrap());
        assert!(listing(root.path())
            .unwrap()
            .entries
            .iter()
            .any(|e| e.path == "added"));
    }

    #[test]
    fn deleting_last_file_keeps_implicit_folders_in_mount_and_library() {
        let root = tempfile::tempdir().unwrap();
        let drive = crate::mount::virtual_drive::fixture(root.path());
        let core = crate::mount::fs_core::FsCore::new(std::sync::Arc::new(drive)).unwrap();
        let handle = core
            .open(
                "docs/sub/last.txt",
                crate::mount::fs_core::Access::Write {
                    truncate: true,
                    append: false,
                },
                true,
                false,
            )
            .unwrap();
        core.write_at(handle, 0, b"last").unwrap();
        core.release(handle).unwrap();
        assert!(Namespace::load(root.path(), "library")
            .unwrap()
            .directories
            .is_empty());

        core.delete("docs/sub/last.txt").unwrap();
        assert!(core.lookup("docs/sub").unwrap().directory);
        assert!(core.lookup("docs").unwrap().directory);
        let listed = listing(root.path()).unwrap();
        assert!(listed
            .entries
            .iter()
            .any(|entry| entry.path == "docs/sub" && entry.is_dir));
        drop(core);

        let drive = crate::mount::virtual_drive::fixture_reopen(root.path());
        let core = crate::mount::fs_core::FsCore::new(std::sync::Arc::new(drive)).unwrap();
        assert!(core.lookup("docs/sub").unwrap().directory);
        assert!(listing(root.path())
            .unwrap()
            .entries
            .iter()
            .any(|entry| entry.path == "docs/sub"));
        core.rmdir("docs/sub").unwrap();
        core.rmdir("docs").unwrap();
        assert!(!listing(root.path())
            .unwrap()
            .entries
            .iter()
            .any(|entry| entry.path == "docs"));
    }
}
