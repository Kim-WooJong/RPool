//! Locations and atomic writes of the monitoring files.
use super::model::{NetStatus, HISTORY_DIR, STATUS_FILE};
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};

/// A status older than this is not live (the mount process died or hangs).
pub(crate) const STATUS_STALE_SECONDS: u64 = 10;

/// `<workspace>/.rpool`, the mount's local metadata folder.
pub(crate) fn metadata_dir(workspace: &Path) -> PathBuf {
    workspace.join(".rpool")
}
/// Path of the live status file of a mount.
pub(crate) fn status_path(workspace: &Path) -> PathBuf {
    metadata_dir(workspace).join(STATUS_FILE)
}
/// Folder of the per-minute traffic history files.
pub(crate) fn history_dir(workspace: &Path) -> PathBuf {
    metadata_dir(workspace).join(HISTORY_DIR)
}

/// Writes `value` as JSON to a temp file next to `path` and renames it over
/// `path`, so readers never see a partial file. No fsync: these files are
/// rewritten every second and are not durable state.
pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("status file has no parent"))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".net-")
        .suffix(".tmp")
        .tempfile_in(dir)?;
    serde_json::to_writer(&mut temp, value).map_err(std::io::Error::other)?;
    temp.flush()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Decode only. Check the clock and run identity *after* the read; a writer
/// may have crossed a one-second boundary between opening and reading.
pub(super) fn load_status(workspace: &Path) -> Option<NetStatus> {
    let bytes = std::fs::read(status_path(workspace)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
pub(super) fn read_status_at(workspace: &Path, now: u64) -> Option<NetStatus> {
    load_status(workspace).filter(|status| status.is_fresh(now))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::model::{QueueStatus, STATUS_VERSION};

    fn status(pool: &str, updated: u64) -> NetStatus {
        NetStatus {
            version: STATUS_VERSION,
            pool: pool.into(),
            updated_unix: updated,
            uptime_seconds: 5,
            remotes: vec![],
            queue: QueueStatus::default(),
            publication: None,
            reception: None,
            phase_timing: None,
            performance: None,
            last_sync_unix: None,
            alerts: vec![],
        }
    }

    #[test]
    fn publication_is_optional_in_v1_and_unknown_is_not_zero() {
        use crate::monitor::model::{Backlog, Publication};
        let legacy = status("p", 1000);
        let mut json = serde_json::to_value(&legacy).unwrap();
        assert!(json.get("publication").is_none());
        assert_eq!(
            serde_json::from_value::<NetStatus>(json.clone()).unwrap(),
            legacy
        );
        let mut modern = legacy.clone();
        modern.publication = Some(Publication {
            mount_id: "run-2".into(),
            control_key: None,
            unpublished: Backlog {
                file_changes: 0,
                folder_changes: 1,
            },
        });
        json = serde_json::to_value(&modern).unwrap();
        assert_eq!(
            serde_json::from_value::<NetStatus>(json.clone()).unwrap(),
            modern
        );
        assert!(json["publication"].get("control_key").is_none());
        json["publication"]["unpublished"]
            .as_object_mut()
            .unwrap()
            .remove("file_changes");
        assert!(serde_json::from_value::<NetStatus>(json).is_err());
    }

    #[test]
    fn status_round_trips_atomically_and_goes_stale() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(metadata_dir(root.path())).unwrap();
        assert_eq!(read_status_at(root.path(), 1000), None);
        let written = status("p", 1000);
        write_json_atomic(&status_path(root.path()), &written).unwrap();
        write_json_atomic(&status_path(root.path()), &written).unwrap();
        assert_eq!(read_status_at(root.path(), 1010), Some(written.clone()));
        assert_eq!(read_status_at(root.path(), 1011), None);
        assert_eq!(read_status_at(root.path(), 999), None);
        // Only the status file is left behind, no temp files.
        let names: Vec<_> = std::fs::read_dir(metadata_dir(root.path()))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from(STATUS_FILE)]);
        std::fs::write(status_path(root.path()), b"{broken").unwrap();
        assert_eq!(read_status_at(root.path(), 1000), None);
        let mut other = written;
        other.version = STATUS_VERSION + 1;
        write_json_atomic(&status_path(root.path()), &other).unwrap();
        assert_eq!(read_status_at(root.path(), 1000), None);
    }
}
