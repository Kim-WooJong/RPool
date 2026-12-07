//! In-memory trash / versions / rollback state of the Library (per pool,
//! never saved) and the change that is running in the task runner.

use super::query::Fetch;
use super::rollback_time::TimePreset;
use super::selection::Selection;
use crate::drive_history::model::{
    CleanupReport, Retention, RollbackPlan, TrashEntry, VersionEntry,
};
use std::collections::{BTreeMap, BTreeSet};

/// Trash, retention and notices of one pool.
#[derive(Debug, Default)]
pub(crate) struct PoolHistory {
    /// The pool's trash listing (`drive trash list`), loaded while the trash is open.
    pub(crate) trash: Fetch<Vec<TrashEntry>>,
    /// Selected trash entries.
    pub(crate) selection: Selection,
    /// Drive paths a rollback applied in this session moved to the trash.
    pub(crate) from_rollback: BTreeSet<String>,
    /// Saved retention limits (`drive retention show`), for the Pools card.
    pub(crate) retention: Fetch<Retention>,
    /// Values being edited on the Pools card (`None`: show the saved ones).
    pub(crate) retention_draft: Option<Retention>,
    /// Result of the last change: `(success, text)`.
    pub(crate) notice: Option<(bool, String)>,
    /// Path of a published revision copied to a chosen local folder.
    pub(crate) exported_path: Option<std::path::PathBuf>,
    /// Result of the last retention change (shown on the Pools card).
    pub(crate) retention_notice: Option<(bool, String)>,
    /// Last `drive cleanup` preview ("Check now").
    pub(crate) cleanup: Fetch<CleanupReport>,
    /// Confirmation step of "Clean up now".
    pub(crate) cleanup_confirm: CleanupConfirm,
    /// Result of the last cleanup run.
    pub(crate) cleanup_notice: Option<(bool, String)>,
}

/// "Clean up now" asks once, and once more when the mass-delete guard
/// would stop the run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum CleanupConfirm {
    /// No confirmation shown.
    #[default]
    None,
    /// First "Clean up now?" confirmation.
    First,
    /// Second confirmation: the run would hit the mass-delete guard.
    Guard,
}

/// The versions side panel of one file.
#[derive(Debug, Default)]
pub(crate) struct VersionsPanel {
    /// Pool the file belongs to.
    pub(crate) pool: String,
    /// Drive path (`/Docs/a.txt`).
    pub(crate) path: String,
    /// The file's version list (`drive versions list`).
    pub(crate) fetch: Fetch<Vec<VersionEntry>>,
    /// Id of the version picked in the list, if any.
    pub(crate) selected: Option<String>,
    /// Observable changes to this path since the panel was opened.
    pub(crate) observation: u64,
    /// Observation at which the current history query started.
    pub(crate) requested: u64,
}

impl VersionsPanel {
    pub(crate) fn observe_change(&mut self) {
        self.observation = self.observation.wrapping_add(1);
    }

    pub(crate) fn outdated(&self) -> bool {
        self.observation != self.requested
    }
}

/// The "Roll back…" dialog.
#[derive(Debug, Default)]
pub(crate) struct RollbackDialog {
    /// Pool being rolled back.
    pub(crate) pool: String,
    /// Folder (drive path, `/` for the whole drive).
    pub(crate) scope: String,
    /// Chosen time preset.
    pub(crate) preset: TimePreset,
    /// Typed local time for [`TimePreset::Custom`].
    pub(crate) custom: String,
    /// Read-only rollback preview (`drive rollback` without `--confirm`).
    pub(crate) preview: Fetch<RollbackPlan>,
    /// Second step: "Apply rollback" was clicked once.
    pub(crate) confirming: bool,
}

/// Confirmation dialogs of the trash view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TrashDialog {
    /// "Delete permanently" of the selected entries.
    Purge {
        /// Trash entry ids to purge.
        ids: Vec<String>,
        /// Number of entries, for the message.
        count: usize,
        /// Their total size in bytes.
        bytes: u64,
    },
    /// "Empty trash": every entry.
    Empty {
        /// Number of entries in the trash.
        count: usize,
        /// Total size of the trash in bytes.
        bytes: u64,
    },
    /// "Restore to…": the chosen folder (explorer path, `""` = root).
    RestoreTo {
        /// Trash entry ids to restore.
        ids: Vec<String>,
        /// Chosen destination folder (explorer path, `""` = drive root).
        folder: String,
        /// Search text of the folder picker.
        filter: String,
    },
}

/// A change started in the task runner, to finish when it completes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Change {
    /// Trash entries restored (to the old place or a chosen folder).
    Restore {
        /// Number of entries.
        count: usize,
    },
    /// Trash entries deleted permanently.
    Purge {
        /// Number of entries.
        count: usize,
    },
    /// Every expired trash entry deleted.
    PurgeExpired,
    /// The whole trash emptied.
    Empty,
    /// A version of a file restored.
    Version {
        /// File name, for the result notice.
        name: String,
        /// Restored beside the current file instead of replacing it.
        as_copy: bool,
    },
    /// A rollback applied.
    Rollback {
        /// Number of changes it made.
        changes: usize,
        /// Drive paths it moved to the trash, marked "from rollback" afterwards.
        trashed: Vec<String>,
    },
    /// New retention limits saved.
    Retention(Retention),
    /// `drive cleanup --confirm` (`force`: past the mass-delete guard).
    Cleanup {
        /// Past the mass-delete guard (`--force`).
        force: bool,
    },
}

impl Change {
    /// Task name in Jobs (not translated, like other task names).
    pub(crate) fn task_name(&self) -> &'static str {
        match self {
            Change::Restore { .. } => "Trash restore",
            Change::Purge { .. } | Change::PurgeExpired => "Trash purge",
            Change::Empty => "Empty trash",
            Change::Version { .. } => "Version restore",
            Change::Rollback { .. } => "Rollback",
            Change::Retention(_) => "Trash and version settings",
            Change::Cleanup { .. } => "Drive cleanup",
        }
    }
}

/// Trash / versions / rollback state of the Library, in `DriveForm::history`.
/// Polled by `history::poll`, drawn by the trash view, versions panel and dialogs.
#[derive(Debug, Default)]
pub(crate) struct HistoryForm {
    /// The Library shows the trash instead of the drive.
    pub(crate) trash_open: bool,
    /// Per-pool trash, retention and notices, created on first use.
    pools: BTreeMap<String, PoolHistory>,
    /// The open versions side panel, if any.
    pub(crate) versions: Option<VersionsPanel>,
    /// The open rollback dialog, if any.
    pub(crate) rollback: Option<RollbackDialog>,
    /// The open trash confirmation dialog, if any.
    pub(crate) dialog: Option<TrashDialog>,
    /// `(pool, change)` running in the task runner.
    pub(crate) running: Option<(String, Change)>,
    pub(crate) export: Option<super::export::Running>,
    pub(crate) batch: super::batch_export::Batch,
    pub(super) resolution: super::resolution::Resolution,
    #[cfg(windows)]
    pub(crate) windows_drag: super::windows_drag::WindowsDrag,
    /// The drive listing should be read again (after a change).
    pub(crate) refresh_drive: std::collections::BTreeSet<String>,
    /// Scroll the Pools page to the "Trash & versions" card next frame.
    pub(crate) reveal_retention: bool,
}

impl HistoryForm {
    /// The state of `pool`, created empty if missing.
    pub(crate) fn pool(&mut self, pool: &str) -> &mut PoolHistory {
        self.pools.entry(pool.to_string()).or_default()
    }

    /// The state of `pool`, if it has any.
    pub(crate) fn get(&self, pool: &str) -> Option<&PoolHistory> {
        self.pools.get(pool)
    }

    /// Forgets removed pools and closes panels of another pool.
    pub(crate) fn sync(&mut self, pools: &[String], current: &str) {
        self.pools.retain(|pool, _| pools.contains(pool));
        self.refresh_drive.retain(|pool| pools.contains(pool));
        if self.versions.as_ref().is_some_and(|v| v.pool != current) {
            self.versions = None;
        }
        if self.rollback.as_ref().is_some_and(|r| r.pool != current) {
            self.rollback = None;
        }
        if self.running.is_none() && current.is_empty() {
            self.dialog = None;
        }
    }

    /// Opens the versions panel of `path` (drive path) in `pool`; keeps the panel
    /// and its list when that file is already open.
    pub(crate) fn open_versions(&mut self, pool: &str, path: String) {
        if self
            .versions
            .as_ref()
            .is_some_and(|v| v.pool == pool && v.path == path)
        {
            return;
        }
        self.versions = Some(VersionsPanel {
            pool: pool.to_string(),
            path,
            ..Default::default()
        });
    }

    /// Opens the rollback dialog for `scope` (drive path, `/` = whole drive) with
    /// `custom` prefilled, clearing the pool's last notice.
    pub(crate) fn open_rollback(&mut self, pool: &str, scope: String, custom: String) {
        self.pool(pool).notice = None;
        self.rollback = Some(RollbackDialog {
            pool: pool.to_string(),
            scope,
            custom,
            ..Default::default()
        });
    }

    /// Whether a change of `pool` is running in the task runner.
    pub(crate) fn is_running(&self, pool: &str) -> bool {
        self.running.as_ref().is_some_and(|(p, _)| p == pool)
    }

    /// After a change: reload what it may have changed.
    pub(crate) fn invalidate(&mut self, pool: &str) {
        let history = self.pool(pool);
        history.trash.stale = true;
        history.retention.stale = history.retention.value.is_some();
        if let Some(panel) = self.versions.as_mut().filter(|v| v.pool == pool) {
            panel.fetch.stale = true;
        }
        self.refresh_drive.insert(pool.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pools_panels_and_invalidation() {
        let mut form = HistoryForm::default();
        form.pool("a").trash = Fetch::ready(Vec::new());
        form.pool("b");
        form.open_versions("a", "/x".into());
        form.versions.as_mut().unwrap().fetch = Fetch::ready(Vec::new());
        form.open_versions("a", "/x".into());
        assert!(
            form.versions.as_ref().unwrap().fetch.ok().is_some(),
            "same file keeps its list"
        );
        form.open_rollback("a", "/".into(), String::new());
        form.invalidate("a");
        assert!(form.pool("a").trash.needs_load());
        assert!(form.versions.as_ref().unwrap().fetch.needs_load());
        assert!(form.refresh_drive.contains("a"));
        form.sync(&["a".to_string()], "a");
        assert!(form.get("b").is_none() && form.versions.is_some());
        form.sync(&["a".to_string()], "c");
        assert!(form.versions.is_none() && form.rollback.is_none());
        form.running = Some(("a".into(), Change::Empty));
        assert!(form.is_running("a") && !form.is_running("c"));
        assert_eq!(Change::PurgeExpired.task_name(), "Trash purge");
    }
}
