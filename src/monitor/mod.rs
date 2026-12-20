//! Network monitoring of mounted pools.
//!
//! Every `rpool mount` process counts the bytes it moves to and from each
//! cloud account (in the rclone layer), writes a live [`model::NetStatus`]
//! once per second into `<workspace>/.rpool/net-status.json`, appends one
//! [`model::HistoryPoint`] per account and minute to
//! `<workspace>/.rpool/net-history/<YYYY-MM-DD>.jsonl` (kept 90 days), and
//! registers itself in `<config>/mounts/<id>.json` ([`model::MountEntry`])
//! while it runs, so the GUI Monitoring page and `rpool mount monitor` find
//! every mounted pool (also ones mounted from the CLI or another GUI).
//! Nothing is monitored for pools that are not mounted.
mod alerts;
pub(crate) mod command;
pub(crate) mod files;
pub(crate) mod format;
pub(crate) mod history;
pub(crate) mod model;
pub(crate) mod observation;
pub(crate) mod performance;
#[cfg(any(windows, test))]
mod process_identity;
pub(crate) mod reception;
pub(crate) mod phase;
pub(crate) mod registry;
pub(crate) mod runtime;
pub(crate) mod sampler;
pub(crate) mod truth;
mod upload_limit;

use model::{HistoryPoint, MountEntry, NetStatus};
use std::path::Path;

/// Mounts registered by running mount processes (stale entries of dead
/// processes are left out and removed), sorted by pool.
pub(crate) fn active_mounts() -> Vec<MountEntry> {
    match registry::registry_dir() {
        Ok(dir) => registry::list(&dir, registry::presence),
        Err(_) => Vec::new(),
    }
}

/// The live status of one mount, `None` when missing, unreadable or stale
/// (not rewritten for [`files::STATUS_STALE_SECONDS`]).
pub(crate) fn read_status(entry: &MountEntry) -> Option<NetStatus> {
    files::load_status(Path::new(&entry.workspace))
        .filter(|s| s.matches_mount(entry, crate::storage::rclone::traffic::now_unix()))
}

/// History points of `workspace` with `minute_unix >= since_unix`, oldest
/// first.
pub(crate) fn load_history(workspace: &Path, since_unix: u64) -> Vec<HistoryPoint> {
    history::load(&files::history_dir(workspace), since_unix)
}
