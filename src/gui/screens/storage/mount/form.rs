//! Mount screen state, persistence per pool, and the actions it starts.
use super::build_args;
use super::session::{MountSession, MountSessionId, SessionSpec};
use crate::gui::i18n::{tr, trf};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

/// Drive page state, held in `GuiState::mount`: the edited per-pool mount
/// settings plus the running sessions; builds and starts `rpool mount` actions.
pub(crate) struct MountForm {
    /// The selected pool's session (idle when that pool does not run).
    pub(super) session: MountSession,
    /// Runs not currently shown, keyed by their exact execution ID.
    pub(super) background: BTreeMap<MountSessionId, MountSession>,
    /// An extra connection draft/run never replaces the saved pool profile.
    pub(super) additional: bool,
    /// Selected pool; switching saves the old pool's profile (`select_pool`).
    pub(super) pool: String,
    /// Persistent local workspace folder (`--workspace`); must be absolute.
    pub(super) workspace: String,
    /// Windows drive letter or empty Unix folder (`--mountpoint`); default `R:` on Windows.
    pub(super) mountpoint: String,
    /// Display name in pool-sync conflicts (`--pool-worker`); generated if empty.
    pub(super) pc_name: String,
    /// Archive manifests to add to the drive at the next start (`--manifest`).
    pub(super) manifests: Vec<String>,
    /// Text box of the manifest to add on the Import tab.
    pub(super) manifest_input: String,
    /// Background sync interval in seconds (`--interval-seconds`).
    pub(super) interval_seconds: u64,
    /// Shard transfers of this PC (`--workers`), copied from Settings before
    /// each start; 0 = the pool's saved value.
    pub(super) workers: u64,
    /// Clean shard cache budget, GiB (`--cache-gib`).
    pub(super) cache_gib: u64,
    /// OS / native mount cache target, GiB (`--vfs-cache-gib`).
    pub(super) vfs_cache_gib: u64,
    /// Disk space the OS cache tries to leave free, GiB (`--cache-min-free-gib`).
    pub(super) cache_min_free_gib: u64,
    /// Pending-write (spool) limit, GiB (`--spool-gib`).
    pub(super) spool_gib: u64,
    /// Original workspace to recover from (`--account-recovery-from`).
    pub(super) recovery_source: String,
    /// Plain rclone `remote:path` to import into the drive.
    pub(super) import_source: String,
    /// Drive folder the import lands in; empty for the root.
    pub(super) import_destination: String,
    /// Upload after this many GiB were copied during an rclone import (min 1).
    pub(super) import_batch_gib: u64,
    /// Import name clashes as renamed copies (`--import-conflict=rename`) instead of skipping.
    pub(super) import_rename: bool,
    /// Selected Drive page tab.
    pub(crate) tab: crate::gui::state::DriveTab,
    /// Remotes to skip during recovery, one per line (`--recovery-skip-remote`).
    pub(super) recovery_skip_remotes: String,
    /// Completed reprocess `plan.json` to reuse (`--recovery-reprocess-plan`).
    pub(super) recovery_reprocess_plan: String,
    /// Filesystem frontend chosen on the Options tab.
    pub(super) frontend: crate::cli::Frontend,
    /// Mount read-only (`--native-read-only`, native frontends only).
    pub(super) native_read_only: bool,
    /// Seeks read only the needed chunks (`--seek-ranged-only`).
    pub(super) seek_ranged_only: bool,
    /// Rank equivalent read sources and adapt prefetch (`--smart-read`).
    pub(super) smart_read: bool,
    /// Drive › Maintenance › Workspace backups.
    pub(super) backups: super::backups_card::BackupsView,
    /// Drive › Maintenance › Pending uploads.
    pub(super) pending_queue: super::pending_queue_card::PendingQueueView,
}

/// Pseudo action for [`MountForm::spec_for`]: account recovery.
pub(super) const RECOVERY: u8 = u8::MAX;

impl Default for MountForm {
    fn default() -> Self {
        Self {
            session: MountSession::default(),
            background: BTreeMap::new(),
            additional: false,
            pool: String::new(),
            workspace: String::new(),
            mountpoint: if cfg!(windows) {
                "R:".into()
            } else {
                String::new()
            },
            pc_name: String::new(),
            manifests: Vec::new(),
            manifest_input: String::new(),
            interval_seconds: 30,
            workers: 0,
            cache_gib: 10,
            vfs_cache_gib: 10,
            cache_min_free_gib: 2,
            spool_gib: 64,
            recovery_source: String::new(),
            import_source: String::new(),
            import_destination: String::new(),
            import_batch_gib: 4,
            import_rename: false,
            tab: crate::gui::state::DriveTab::default(),
            recovery_skip_remotes: String::new(),
            recovery_reprocess_plan: String::new(),
            frontend: Default::default(),
            native_read_only: false,
            seek_ranged_only: false,
            smart_read: false,
            backups: Default::default(),
            pending_queue: Default::default(),
        }
    }
}

impl MountForm {
    /// This manual action has its own argv and session snapshot. It never
    /// calls the profile saver or changes login consent. Keep conflict checks
    /// on the actual form (including all its running sessions).
    #[cfg(target_os = "macos")]
    pub(super) fn browse_mac_once(&mut self, settings: &crate::gui::settings::GuiSettings) -> Result<(), String> {
        if self.is_running() || !self.manifests.is_empty()
            || crate::cli::Frontend::native_here() != Some(crate::cli::Frontend::Fuse)
        {
            return Err(tr("Check the mount target, native driver and pending imports first.").into());
        }
        self.with_mac_browse(settings.workers, |form| form.start_impl(&settings.rclone, 0, false))
    }

    /// Only launch inputs are temporary. start_impl binds the actual profile
    /// to the running session before we restore the user's editable form.
    #[cfg(target_os = "macos")]
    fn with_mac_browse<T>(
        &mut self,
        workers: usize,
        start: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let saved = (self.frontend, self.native_read_only, self.workers);
        self.frontend = crate::cli::Frontend::Fuse;
        self.native_read_only = true;
        self.workers = workers.clamp(1, 256) as u64;
        let result = start(self);
        (self.frontend, self.native_read_only, self.workers) = saved;
        if result.is_ok() && self.session.is_mounted() {
            self.session.return_access = Some((saved.0, saved.1));
        }
        result
    }

    /// Manual, extra and login sessions must all preserve the selected access.
    pub(super) fn mac_write_warning(&self) -> Option<&'static str> {
        if cfg!(target_os = "macos") && self.frontend == crate::cli::Frontend::Fuse && !self.frontend.installed() {
            return Some(tr("macFUSE files not detected. An explicit native request will not switch to NFS."));
        }
        self.frontend.blocks_mac_write(self.native_read_only).then(|| tr("A failed copy can empty a file on macFUSE. For viewing, select Mount read-only in Connection settings. To add files, unmount and open the writable primary workspace in File Explorer."))
    }

    /// Explorer edits the primary workspace, never an unrelated extra run.
    pub(crate) fn explorer_profile(&self, pool: &str, settings: &crate::gui::settings::GuiSettings) -> crate::gui::settings::MountProfile {
        if self.pool == pool && !self.additional {
            return self.profile();
        }
        settings.mount_profiles.get(pool).cloned().unwrap_or_else(|| crate::gui::settings::MountProfile {
            cache: settings.mount_cache.clone(), ..Default::default()
        })
    }

    pub(crate) fn save_explorer_profile(
        &mut self, pool: &str, profile: &crate::gui::settings::MountProfile,
        settings: &mut crate::gui::settings::GuiSettings,
    ) -> Result<(), String> {
        let mut next = settings.clone();
        next.mount_profiles.insert(pool.into(), profile.clone());
        if next.mount_profiles != settings.mount_profiles {
            crate::gui::settings::save(&next)?;
            *settings = next;
        }
        if self.pool == pool && !self.additional {
            self.workspace.clone_from(&profile.workspace);
            self.cache_gib = profile.cache.shard_gib;
            self.spool_gib = profile.cache.spool_gib;
        }
        Ok(())
    }

    /// Opens offline pending-write management for a mounted pool/workspace.
    pub(crate) fn manage_pending_workspace(
        &mut self,
        pool: String,
        workspace: String,
        settings: &mut crate::gui::settings::GuiSettings,
    ) {
        let selected = self.session.spec.as_ref().is_some_and(|spec| {
            spec.pool == pool && super::sessions::same_workspace(&spec.workspace, &workspace)
        });
        if !selected {
            let exact = self.background.iter().find_map(|(&id, session)| {
                session
                    .spec
                    .as_ref()
                    .filter(|spec| {
                        spec.pool == pool
                            && super::sessions::same_workspace(&spec.workspace, &workspace)
                    })
                    .map(|_| id)
            });
            if let Some(id) = exact {
                self.select_session(id, settings);
            } else {
                self.put_aside(settings);
                let mut profile = settings
                    .mount_profiles
                    .get(&pool)
                    .cloned()
                    .unwrap_or_default();
                let saved_target = super::sessions::same_workspace(&profile.workspace, &workspace);
                if !saved_target {
                    profile.pc_name.clear();
                    profile.manifests.clear();
                    profile.mountpoint.clear();
                }
                profile.workspace = workspace;
                self.pool = pool;
                self.additional = !saved_target;
                self.apply_profile(profile);
                if self.additional {
                    self.suggest_extra_mountpoint();
                }
            }
        }
        self.tab = crate::gui::state::DriveTab::Maintenance;
    }
    /// This PC's drive workspace of `pool`, when the Drive page has one set
    /// (pool migration offers to switch it after adopting the drive).
    pub(crate) fn workspace_of(&self, pool: &str) -> Option<String> {
        let workspace = self.workspace.trim();
        (!self.additional
            && self.pool == pool
            && !workspace.is_empty()
            && !self.has_multiple_workspaces(pool))
        .then(|| workspace.to_string())
    }
    /// Selects a completed reprocess plan for recovery; called from `reprocess`.
    pub(crate) fn use_reprocess_plan(&mut self, path: &Path) {
        self.recovery_reprocess_plan = path.display().to_string();
        self.session.notice = Some(tr("Reprocess plan selected. Open Recover after account removal, choose the original workspace and a new destination pool/workspace. Only validated completed replacements will be reused.").into());
    }
    /// Default form with the cache budgets from the GUI settings; used at startup.
    pub(crate) fn from_settings(settings: &crate::gui::settings::GuiSettings) -> Self {
        let cache = &settings.mount_cache;
        Self {
            cache_gib: cache.shard_gib,
            vfs_cache_gib: cache.native_gib,
            cache_min_free_gib: cache.min_free_gib,
            spool_gib: cache.spool_gib,
            ..Self::default()
        }
    }

    /// Current cache budgets as the saved settings type.
    pub(super) fn cache_settings(&self) -> crate::gui::settings::MountCacheSettings {
        crate::gui::settings::MountCacheSettings {
            shard_gib: self.cache_gib,
            native_gib: self.vfs_cache_gib,
            min_free_gib: self.cache_min_free_gib,
            spool_gib: self.spool_gib,
        }
    }

    /// Saves the form into the GUI settings (per-pool profile, or the global
    /// cache budgets when no pool is selected) and writes them to disk.
    pub(super) fn save_mount_settings(
        &self,
        settings: &mut crate::gui::settings::GuiSettings,
    ) -> Result<(), String> {
        if self.additional {
            return Ok(());
        }
        let mut next = settings.clone();
        if self.pool.is_empty() {
            next.mount_cache = self.cache_settings();
        } else {
            next.mount_profiles
                .insert(self.pool.clone(), self.profile());
        }
        crate::gui::settings::save(&next)?;
        *settings = next;
        Ok(())
    }

    /// The per-pool profile saved in `GuiSettings::mount_profiles`.
    pub(super) fn profile(&self) -> crate::gui::settings::MountProfile {
        crate::gui::settings::MountProfile {
            workspace: self.workspace.clone(),
            mountpoint: self.mountpoint.clone(),
            pc_name: self.pc_name.clone(),
            manifests: self.manifests.clone(),
            interval_seconds: self.interval_seconds,
            cache: self.cache_settings(),
            frontend: self.frontend,
            native_read_only: self.native_read_only,
            seek_ranged_only: self.seek_ranged_only,
            smart_read: self.smart_read,
        }
    }

    /// Switch to the pool's saved/default connection, not an arbitrary extra mount.
    pub(crate) fn select_pool(
        &mut self,
        pool: String,
        settings: &mut crate::gui::settings::GuiSettings,
    ) {
        if pool != self.pool {
            self.select_primary(pool, settings);
        }
    }

    /// Park a running process and profile without requesting a stop.
    fn put_aside(&mut self, settings: &mut crate::gui::settings::GuiSettings) {
        let profile = self.profile();
        if !self.additional && !self.pool.is_empty() {
            settings
                .mount_profiles
                .insert(self.pool.clone(), profile.clone());
        }
        let mut previous = std::mem::take(&mut self.session);
        if previous.is_running() {
            previous.profile.get_or_insert(profile);
            previous.additional = self.additional;
            self.background.insert(previous.id, previous);
        }
    }

    pub(super) fn select_primary(
        &mut self,
        pool: String,
        settings: &mut crate::gui::settings::GuiSettings,
    ) {
        let primary = self.background.iter().find_map(|(&id, session)| {
            (!session.additional && session.spec.as_ref().is_some_and(|s| s.pool == pool))
                .then_some(id)
        });
        if let Some(id) = primary {
            self.select_session(id, settings);
            return;
        }
        self.put_aside(settings);
        let saved = settings.mount_profiles.get(&pool).cloned();
        let fresh = saved.is_none();
        let profile = saved.unwrap_or_else(|| crate::gui::settings::MountProfile {
            cache: settings.mount_cache.clone(),
            ..Default::default()
        });
        self.pool = pool;
        self.additional = false;
        self.apply_profile(profile);
        if fresh {
            self.avoid_taken_drive_letter();
        }
    }

    /// Select the precise run from its row, including an unread completed run.
    pub(super) fn select_session(
        &mut self,
        id: MountSessionId,
        settings: &mut crate::gui::settings::GuiSettings,
    ) {
        if id == self.session.id || !self.background.get(&id).is_some_and(|s| s.spec.is_some()) {
            return;
        }
        let Some(next) = self.background.remove(&id) else {
            return;
        };
        let Some(spec) = &next.spec else { return };
        let pool = spec.pool.clone();
        let mut profile = next
            .profile
            .clone()
            .or_else(|| settings.mount_profiles.get(&pool).cloned())
            .unwrap_or_default();
        if let Some((frontend, read_only)) = next.return_access {
            profile.frontend = frontend;
            profile.native_read_only = read_only;
        }
        profile.workspace = spec.workspace.clone();
        if !spec.mountpoint.is_empty() {
            profile.mountpoint = spec.mountpoint.clone();
        }
        self.put_aside(settings);
        self.pool = pool;
        self.additional = next.additional;
        self.apply_profile(profile);
        self.session = next;
    }

    pub(super) fn can_add_mount(&self) -> bool {
        self.session.is_mounted() && !self.session.login && !self.session.stopping
    }

    pub(super) fn add_mount_draft(&mut self, settings: &mut crate::gui::settings::GuiSettings) {
        if !self.can_add_mount() {
            return;
        }
        let mut profile = self.profile();
        self.put_aside(settings);
        self.additional = true;
        profile.workspace.clear();
        profile.mountpoint.clear();
        profile.pc_name.clear();
        profile.manifests.clear();
        self.apply_profile(profile);
        self.suggest_extra_mountpoint();
    }

    /// Restore all persistent mount inputs, without saving drafts or choosing another target.
    fn apply_profile(&mut self, profile: crate::gui::settings::MountProfile) {
        self.workspace = profile.workspace;
        self.mountpoint = profile.mountpoint;
        self.pc_name = profile.pc_name;
        self.manifests = profile.manifests;
        self.interval_seconds = profile.interval_seconds;
        self.frontend = profile.frontend;
        self.native_read_only = profile.native_read_only;
        self.seek_ranged_only = profile.seek_ranged_only;
        // Respect the older explicit traffic-saving preference in a mixed profile.
        self.smart_read = profile.smart_read && !profile.seek_ranged_only;
        self.cache_gib = profile.cache.shard_gib;
        self.vfs_cache_gib = profile.cache.native_gib;
        self.cache_min_free_gib = profile.cache.min_free_gib;
        self.spool_gib = profile.cache.spool_gib;
        self.manifest_input.clear();
        self.recovery_source.clear();
        self.recovery_skip_remotes.clear();
        self.recovery_reprocess_plan.clear();
    }

    /// Whether this mount will use a native frontend on this build.
    pub(super) fn native_selected(&self) -> bool {
        use crate::cli::Frontend;
        Frontend::native_here().is_some()
            && matches!(
                self.frontend,
                Frontend::Auto | Frontend::Fuse | Frontend::Winfsp
            )
    }
    /// Frontend and read options for a mount, never sync or maintenance.
    /// Always pass an explicit frontend so the CLI does not pick an option
    /// the form did not offer.
    pub(super) fn frontend_args(&self, sync_only: bool) -> Vec<OsString> {
        if sync_only {
            return vec![];
        }
        let mut args = vec![OsString::from(format!(
            "--frontend={}",
            self.frontend.cli_value()
        ))];
        if self.native_read_only && (self.native_selected()
            || (cfg!(target_os = "macos") && self.frontend == crate::cli::Frontend::Fuse)) {
            args.push("--native-read-only".into());
        }
        if self.seek_ranged_only {
            args.push("--seek-ranged-only".into());
        }
        if self.smart_read && !self.seek_ranged_only {
            args.push("--smart-read".into());
        }
        args
    }

    /// Appends cache budgets and `--workers` (when set) to `args`.
    pub(super) fn append_cache_args(&self, args: &mut Vec<OsString>) {
        args.push(format!("--vfs-cache-gib={}", self.vfs_cache_gib).into());
        args.push(format!("--cache-min-free-gib={}", self.cache_min_free_gib).into());
        args.push(format!("--spool-gib={}", self.spool_gib).into());
        args.push(format!("--cache-gib={}", self.cache_gib).into());
        if self.workers > 0 {
            args.push(format!("--workers={}", self.workers.clamp(1, 256)).into());
        }
    }

    /// Forget the shown capacity (for example after identities changed).
    pub(crate) fn invalidate_capacity(&mut self) {
        self.session.capacity = None;
        for session in self.background.values_mut() {
            session.capacity = None;
        }
    }

    /// Whether the selected pool's session runs.
    pub(crate) fn is_running(&self) -> bool {
        self.session.is_running()
    }

    /// Polls every session; the selected one reads the edited workspace.
    pub(crate) fn poll(&mut self) {
        let workspace = self
            .session
            .spec
            .as_ref()
            .filter(|_| self.session.is_running())
            .map_or_else(|| self.workspace.clone(), |s| s.workspace.clone());
        self.session.poll(&workspace);
        for session in self.background.values_mut() {
            let workspace = session
                .spec
                .as_ref()
                .map(|s| s.workspace.clone())
                .unwrap_or_default();
            session.poll(&workspace);
        }
    }

    /// Requests a graceful unmount of the selected pool's session.
    pub(super) fn request_stop(&mut self) -> Result<(), String> {
        self.session.request_stop()
    }

    /// What `action` would start with now; `RECOVERY` for account recovery.
    pub(super) fn spec_for(&self, action: u8) -> SessionSpec {
        let mount = action == 0;
        SessionSpec {
            pool: self.pool.trim().into(),
            workspace: self.workspace.trim().into(),
            mountpoint: if mount {
                self.mountpoint.trim().into()
            } else {
                String::new()
            },
            frontend: mount.then(|| {
                if self.native_selected() {
                    crate::cli::Frontend::native_here().unwrap_or(crate::cli::Frontend::Dav)
                } else {
                    crate::cli::Frontend::Dav
                }
            }),
            reads: if action == RECOVERY && !self.recovery_source.trim().is_empty() {
                vec![self.recovery_source.trim().into()]
            } else {
                Vec::new()
            },
        }
    }

    /// Errors with the conflict message when `action` would clash with a running session.
    fn check_conflict(&self, action: u8) -> Result<(), String> {
        match self.conflict(action) {
            Some(conflict) => Err(conflict.message()),
            None => Ok(()),
        }
    }

    /// Starts a mount (`sync_only` = false) or a workspace sync.
    pub(super) fn start(&mut self, rclone: &str, sync_only: bool) -> Result<(), String> {
        self.start_action(rclone, if sync_only { 1 } else { 0 })
    }

    /// Validated argv of account recovery into the selected (new) pool from
    /// `recovery_source`.
    pub(super) fn recovery_args(&self, stop: &Path) -> Result<Vec<OsString>, String> {
        if self.pool.trim().is_empty()
            || !Path::new(self.workspace.trim()).is_absolute()
            || !Path::new(self.recovery_source.trim()).is_absolute()
        {
            return Err(tr("Select a NEW differently named destination pool, an absolute destination workspace, and the original source workspace.").into());
        }
        let mut args: Vec<OsString> = vec![
            "mount".into(),
            format!("--pool={}", self.pool.trim()).into(),
            "--workspace".into(),
            self.workspace.trim().into(),
            "--account-recovery-from".into(),
            self.recovery_source.trim().into(),
            "--stop-file".into(),
            stop.as_os_str().to_owned(),
        ];
        self.append_cache_args(&mut args);
        self.append_pc_name(&mut args);
        for remote in self
            .recovery_skip_remotes
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            args.push(format!("--recovery-skip-remote={remote}").into());
        }
        if !self.recovery_reprocess_plan.trim().is_empty() {
            args.push("--recovery-reprocess-plan".into());
            args.push(self.recovery_reprocess_plan.trim().into());
        }
        Ok(args)
    }

    /// Starts account recovery in the selected session with a fresh control
    /// directory; does not mount a drive.
    pub(super) fn start_account_recovery(&mut self, rclone: &str) -> Result<(), String> {
        let control = tempfile::Builder::new()
            .prefix("rpool-recovery-control-")
            .tempdir()
            .map_err(|e| {
                trf(
                    "Cannot create recovery control directory: {error}",
                    &[("error", &e)],
                )
            })?;
        let args = self.recovery_args(&control.path().join("stop"))?;
        self.check_conflict(RECOVERY)?;
        let spec = self.spec_for(RECOVERY);
        let profile = self.profile();
        let session = &mut self.session;
        session
            .runner
            .start_rpool("Recover into remaining-account pool", rclone, args)?;
        session.started(control, spec, 0);
        session.profile = Some(profile);
        session.additional = self.additional;
        session.login = false;
        session.recovering_accounts = true;
        session.capacity = None;
        session.pool_status = None;
        session.layout_status = None;
        session.notice = Some(tr("Copying the locally known file view into the new destination. This does not mount a drive or remove source data. Review unresolved files in the report before treating recovery as complete.").into());
        Ok(())
    }

    /// `--pool-worker` when a PC name is set.
    fn append_pc_name(&self, args: &mut Vec<OsString>) {
        if !self.pc_name.trim().is_empty() {
            args.push(format!("--pool-worker={}", self.pc_name.trim()).into());
        }
    }

    /// Validated `rpool mount` arguments for `action`: 0 mount, 1 sync, 2
    /// capacity, 4 trim cache, 5 export spool, 6 apply pool changes, 9 import
    /// from rclone.
    pub(super) fn action_args(&self, action: u8, control: &Path) -> Result<Vec<OsString>, String> {
        let sync_only = action != 0;
        if action == 6 && !self.manifests.is_empty() {
            return Err(tr(
                "Apply pool changes needs no listed archive imports; remove them first.",
            )
            .into());
        }
        if action == 9 && !self.import_source.trim().contains(':') {
            return Err(tr(
                "Enter the rclone source as remote:path (for example old-crypt:photos).",
            )
            .into());
        }
        if self.pool.trim().is_empty() || self.workspace.trim().is_empty() {
            return Err(tr("Select an upload pool and a persistent local workspace.").into());
        }
        if !sync_only && self.mountpoint.trim().is_empty() {
            return Err(tr(
                "Enter an unused Windows drive letter or an existing empty Unix mount directory.",
            )
            .into());
        }
        if !Path::new(self.workspace.trim()).is_absolute() {
            return Err(tr("The persistent workspace must use an absolute path.").into());
        }
        let mut args = build_args(
            self.pool.trim(),
            Path::new(self.workspace.trim()),
            self.mountpoint.trim(),
            // Listed archives are applied at the next mount; an rclone import
            // is its own offline action and must not carry them.
            if action == 9 { &[] } else { &self.manifests },
            self.interval_seconds,
            &control.join("stop"),
            sync_only,
        );
        self.append_cache_args(&mut args);
        self.append_pc_name(&mut args);
        args.extend(self.frontend_args(sync_only));
        if action == 0 && self.additional {
            args.push("--additional-gui-mount".into());
        }
        args.push("--status-file".into());
        args.push(control.join("capacity.json").into_os_string());
        if action >= 2 {
            args.retain(|arg| arg != "--sync-only");
            args.push(
                match action {
                    2 => "--capacity-only",
                    4 => "--cleanup-cache",
                    5 => "--recover-spool",
                    6 => "--apply-pool-changes",
                    9 => "--import-from",
                    _ => return Err(format!("unknown mount action {action}")),
                }
                .into(),
            );
        }
        if action == 9 {
            args.push(self.import_source.trim().into());
            let destination = self.import_destination.trim().trim_matches('/');
            if !destination.is_empty() {
                args.push(format!("--import-to={destination}").into());
            }
            args.push(format!("--import-batch-gib={}", self.import_batch_gib.max(1)).into());
            if self.import_rename {
                args.push("--import-conflict=rename".into());
            }
        }
        if action == 6 && !self.recovery_reprocess_plan.trim().is_empty() {
            args.push("--recovery-reprocess-plan".into());
            args.push(self.recovery_reprocess_plan.trim().into());
        }
        Ok(args)
    }

    /// Build a login child from the persisted profile; never forward archive imports.
    fn login_form(
        pool: &str,
        mut profile: crate::gui::settings::MountProfile,
        workers: usize,
    ) -> Self {
        profile.manifests.clear();
        let mut form = Self {
            pool: pool.into(),
            workers: workers.clamp(1, 256) as u64,
            ..Self::default()
        };
        form.apply_profile(profile);
        form
    }

    /// Start on the same session runner as manual mounts, without replacing active forms or settings.
    pub(super) fn start_login(
        &mut self,
        pool: &str,
        profile: crate::gui::settings::MountProfile,
        workers: usize,
        rclone: &str,
    ) -> Result<(), String> {
        let mut prepared = Self::login_form(pool, profile, workers);
        if self.pool == pool
            && (self.additional
                || self.workspace.trim() != prepared.workspace.trim()
                || self.mountpoint.trim() != prepared.mountpoint.trim()
                || self.native_read_only != prepared.native_read_only)
        {
            return Err(tr("The current Drive form has a different target or access mode.").into());
        }
        let selected = self
            .session
            .spec
            .as_ref()
            .filter(|_| self.session.is_running());
        if let Some(conflict) = super::sessions::conflict(
            &prepared.spec_for(0),
            self.other_running().chain(selected),
            true,
        ) {
            return Err(conflict.message());
        }
        prepared.start_impl(rclone, 0, true)?;
        if self.pool == pool {
            self.session = prepared.session;
        } else {
            self.background
                .insert(prepared.session.id, prepared.session);
        }
        Ok(())
    }

    /// Build the same mount argv plus the child-side login guard. Preserve read-only even
    /// on a machine where the GUI cannot detect the native frontend anymore.
    fn login_args(&self, control: &Path) -> Result<Vec<OsString>, String> {
        let mut args = self.action_args(0, control)?;
        args.push("--login-mount".into());
        if self.native_read_only && !args.iter().any(|arg| arg == "--native-read-only") {
            args.push("--native-read-only".into());
        }
        Ok(args)
    }

    /// Starts mount `action` (see `action_args`) in the selected session with a
    /// fresh control directory, after the conflict check; sets the notice.
    pub(super) fn start_action(&mut self, rclone: &str, action: u8) -> Result<(), String> {
        self.start_impl(rclone, action, false)
    }

    /// Shared start path; login mode adds its narrow restrictions to action 0.
    fn start_impl(&mut self, rclone: &str, action: u8, login: bool) -> Result<(), String> {
        if action == 0 {
            if let Some(warning) = self.mac_write_warning() {
                // Keep the precise conflict diagnosis, including its owner.
                if let Some(conflict) = self.conflict_for(action, login) {
                    return Err(conflict.message());
                }
                return Err(warning.into());
            }
        }
        let sync_only = action != 0;
        let control = tempfile::Builder::new()
            .prefix("rpool-mount-control-")
            .tempdir()
            .map_err(|error| {
                trf(
                    "Cannot create mount control directory: {error}",
                    &[("error", &error)],
                )
            })?;
        let args = if login {
            self.login_args(control.path())?
        } else {
            self.action_args(action, control.path())?
        };
        if let Some(conflict) = self.conflict_for(action, login) {
            return Err(conflict.message());
        }
        let spec = self.spec_for(action);
        let profile = self.profile();
        let session = &mut self.session;
        session.capacity = None;
        session.pool_status = None;
        session.layout_status = None;
        session.import_status = None;
        session.runner.start_rpool(
            match action {
                2 => "Check pool capacity",
                4 => "Trim clean shard cache",
                5 => "Export recoverable spool",
                6 => "Apply pool changes (preserve original workspace)",
                9 => "Import from rclone",
                _ if sync_only => "Sync local workspace",
                _ => "Mount workspace",
            },
            rclone,
            args,
        )?;
        session.started(control, spec, action);
        session.profile = Some(profile);
        session.additional = self.additional;
        session.login = login;
        session.recovering_accounts = false;
        self.session.notice = Some(match action {
            9 => tr("Importing. The source is only read; imported files upload in batches. Stop anytime and start again to resume."),
            2.. => tr("Maintenance running. See log for capacity, cleanup or recovery results."),
            1 => tr("Synchronizing local workspace. See log for verified archive results."),
            0 => tr("Mount process started; this is not yet proof that the drive is mounted or cloud changes are committed. See log for readiness and sync status."),
        }.into());
        Ok(())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod oneshot_tests;

#[cfg(test)]
mod login_tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn one_time_native_browse_keeps_the_primary_profile_even_on_failure() {
        use crate::cli::Frontend;
        let mut form = MountForm {
            pool: "one-time".into(), workspace: "/w".into(), mountpoint: "/m".into(),
            frontend: Frontend::Dav, workers: 4, ..Default::default()
        };
        for previous in [Frontend::Auto, Frontend::Dav, Frontend::Fuse] {
            form.frontend = previous;
            for extra in [false, true] {
                form.additional = extra;
                let original = form.profile();
                let (session, args) = form.with_mac_browse(9, |f| {
                    assert_eq!(f.workers, 9);
                    Ok((f.profile(), f.action_args(0, Path::new("/control"))?))
                }).unwrap();
                assert_eq!(session.frontend, Frontend::Fuse);
                assert!(session.native_read_only);
                assert!(args.iter().any(|arg| arg == "--frontend=fuse"));
                assert_eq!(args.iter().filter(|arg| *arg == "--native-read-only").count(), 1);
                assert_eq!(args.iter().any(|arg| arg == "--additional-gui-mount"), extra);
                assert!(!args.iter().any(|arg| arg == "--login-mount"));
                assert_eq!(form.profile(), original);
                assert!(form.with_mac_browse::<()>(9, |_| Err("refused".into())).is_err());
                assert_eq!(form.profile(), original);
                assert_eq!(form.workers, 4);
            }
        }
        form.manifests.push("unimported".into());
        assert!(form.browse_mac_once(&Default::default()).is_err());
        assert!(!form.is_running());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn guarded_mount_never_changes_the_saved_access_or_starts_a_child() {
        let root = tempfile::tempdir().unwrap();
        let mut form = MountForm {
            pool: "guard-fixture".into(),
            workspace: root.path().join("w").display().to_string(),
            mountpoint: root.path().join("target").display().to_string(),
            frontend: crate::cli::Frontend::Fuse,
            ..MountForm::default()
        };
        let warning = form.mac_write_warning().unwrap();
        for (login, additional) in [(false, false), (true, false), (false, true)] {
            form.additional = additional;
            assert_eq!(form.start_impl("rclone", 0, login).unwrap_err(), warning);
            assert!(!form.native_read_only && !form.is_running());
            assert_eq!(form.frontend, crate::cli::Frontend::Fuse);
            assert!(std::fs::read_dir(root.path()).unwrap().next().is_none());
        }
        form.native_read_only = true;
        // Read-only resolves the unsafe-write restriction, not a missing
        // driver. An explicit native selection must never become DAV.
        assert!(!form.frontend.blocks_mac_write(form.native_read_only));
        if crate::cli::Frontend::Fuse.installed() {
            assert!(form.mac_write_warning().is_none());
        } else {
            let missing = tr("macFUSE files not detected. An explicit native request will not switch to NFS.");
            assert_eq!(form.mac_write_warning(), Some(missing));
            assert_eq!(form.start_impl("rclone", 0, false).unwrap_err(), missing);
            assert!(!form.is_running() && form.native_read_only);
            assert_eq!(form.frontend, crate::cli::Frontend::Fuse);
            assert!(std::fs::read_dir(root.path()).unwrap().next().is_none());
        }
    }
    use clap::Parser;

    #[test]
    fn login_mount_reuses_profile_without_importing_or_widening_readonly() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("한 글 workspace");
        let target = if cfg!(windows) {
            "Q:".into()
        } else {
            root.path().join("mount")
        };
        let form = MountForm::login_form(
            "Selected Pool",
            crate::gui::settings::MountProfile {
                workspace: workspace.to_str().unwrap().into(),
                mountpoint: target.to_str().unwrap().into(),
                manifests: vec!["never-replay.rpool".into()],
                frontend: crate::cli::Frontend::Dav, // can't silently widen even if native unavailable
                native_read_only: true,
                smart_read: true,
                pc_name: "Login PC".into(),
                ..Default::default()
            },
            7,
        );
        let mut argv = vec![OsString::from("rpool")];
        argv.extend(form.login_args(root.path()).unwrap());
        let cli = crate::cli::Cli::try_parse_from(argv.clone()).unwrap();
        let Some(crate::cli::Commands::Mount(args)) = cli.command else {
            panic!("not a mount")
        };
        assert!(args.login_mount && args.native_read_only && !args.sync_only);
        assert!(args.smart_read);
        assert_eq!(args.pool, "Selected Pool");
        assert_eq!(args.workspace, workspace);
        assert_eq!(args.mountpoint, Some(target));
        assert_eq!(args.pool_worker.as_deref(), Some("Login PC"));
        assert_eq!(args.workers, Some(7));
        assert!(args.manifests.is_empty());
        argv.push("--manifest=never-replay.rpool".into());
        assert!(crate::cli::Cli::try_parse_from(argv).is_err());
    }

    #[test]
    fn conflicting_profile_keeps_existing_range_only_preference() {
        let mut form = MountForm::default();
        form.apply_profile(crate::gui::settings::MountProfile {
            smart_read: true, seek_ranged_only: true, ..Default::default()
        });
        assert!(!form.smart_read);
        let args = form.frontend_args(false);
        assert!(args.iter().any(|arg| arg == "--seek-ranged-only"));
        assert!(!args.iter().any(|arg| arg == "--smart-read"));
    }

    #[test]
    fn smart_read_is_restored_and_passed_only_to_mounts() {
        let mut form = MountForm::default();
        let has_smart_read = |args: Vec<OsString>| args.iter().any(|arg| arg == "--smart-read");
        assert!(!has_smart_read(form.frontend_args(false)));
        form.apply_profile(crate::gui::settings::MountProfile {
            smart_read: true,
            ..Default::default()
        });
        assert!(form.profile().smart_read);
        assert!(has_smart_read(form.frontend_args(false)));
        assert!(form.frontend_args(true).is_empty());
    }

    #[test]
    fn login_mount_marker_is_only_set_in_desktop_argv() {
        let normal = crate::cli::Cli::try_parse_from(["rpool", "gui"]).unwrap();
        let startup =
            crate::cli::Cli::try_parse_from(["rpool", "--login-auto-mount", "gui"]).unwrap();
        assert!(!normal.login_auto_mount && startup.login_auto_mount);
        assert!(matches!(startup.command, Some(crate::cli::Commands::Gui)));
    }
}
