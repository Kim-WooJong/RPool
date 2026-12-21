//! The egui application: window setup (`launch`), the top-level `RpoolGui`
//! frame loop, background polling (mounts, monitoring, tasks, provider
//! discovery) and automatic provider encryption after discovery.
use crate::gui::i18n::{tr, trf};
use crate::gui::navigation;
use crate::gui::screens::{dashboard, files, jobs, maintenance, monitoring, settings, storage};
use crate::gui::state::{self, GuiState, Page};
use crate::gui::task::{JobStatus, TaskRunner};
use crate::gui::theme;
use crate::gui::tray::{CloseAction, TrayCommand};
use crate::gui::usage_refresh::UsageRefresh;
use crate::gui::widgets::task_console;
use anyhow::{anyhow, Result};
use eframe::egui;
use std::collections::BTreeSet;
use std::time::Duration;

/// Task name of the automatic "encrypt every provider" job; also checked by
/// `screens::storage::providers` to show its progress.
pub(crate) const AUTO_ENCRYPTION_TASK: &str = "Ensure provider encryption";

#[derive(Default)]
/// Tracks when the automatic provider encryption should run: at most once per
/// (rclone path, provider catalog signature), and only when the GUI is idle.
struct EncryptionSetup {
    /// (rclone, catalog signature) pairs already tried, so a failure is not repeated.
    attempted: BTreeSet<(String, String)>,
    /// Pair waiting to run once nothing else is busy.
    pending: Option<(String, String)>,
}

impl EncryptionSetup {
    /// Record a discovery result; queue a run when providers need encryption and
    /// this (rclone, signature) pair has not been tried yet.
    fn discover(&mut self, rclone: String, signature: String, has_providers: bool) {
        let key = (rclone, signature);
        self.pending = (has_providers && !self.attempted.contains(&key)).then_some(key);
    }

    /// Take the queued rclone path when not `busy`, marking it attempted.
    fn take_ready(&mut self, busy: bool) -> Option<String> {
        if busy {
            return None;
        }
        let key = self.pending.take()?;
        let rclone = key.0.clone();
        self.attempted.insert(key);
        Some(rclone)
    }
}

/// Start the GUI: tidy old config keys, release a Windows console started
/// only for us, and run the eframe window. Called by `application` (`rpool gui`).
pub(crate) fn launch(startup_rclone: &str, from_login: bool) -> Result<()> {
    // A leftover or duplicate OS trigger is a no-op before loading the GUI.
    let _login_lock = if from_login {
        let Some(lock) = crate::login_mount::launch_lock()? else {
            return Ok(());
        };
        Some(lock)
    } else {
        super::config_tidy::run();
        None
    };
    super::console::release_own_console();
    let startup_rclone = startup_rclone.to_string();
    let native_options = eframe::NativeOptions {
        // Select explicitly: enabling another backend later must not silently change this.
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 800.0])
            .with_min_inner_size([640.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        "rpool storage console",
        native_options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let mut app = RpoolGui::new(&startup_rclone, from_login);
            let restore = super::window_lifecycle::restore_callback(cc);
            #[cfg(target_os = "macos")]
            super::window_lifecycle::dock::install(&restore);
            // Inside the running event loop, as the tray needs on macOS.
            app.tray = super::tray::Tray::new(&cc.egui_ctx, restore.clone());
            app.restore_window = Some(restore);
            super::i18n::fonts::install(&cc.egui_ctx, super::i18n::language());
            Ok(Box::new(app))
        }),
    )
    .map_err(|error| anyhow!(error.to_string()))
}

/// Root application state passed to eframe.
struct RpoolGui {
    /// All screen state and saved settings.
    state: GuiState,
    /// The single foreground job runner (uploads, mounts, maintenance).
    task: TaskRunner,
    /// Background provider discovery and usage refresh.
    usage: UsageRefresh,
    /// A desktop start starts opted-in pools once, after a short network grace period.
    login_due: Option<std::time::Instant>,
    /// A login start must not initiate unrelated automatic cloud provisioning.
    suppress_automatic_encryption: bool,
    /// A provider/usage refresh should start once the previous one finished.
    refresh_pending: bool,
    /// Automatic provider encryption scheduling.
    encryption: EncryptionSetup,
    /// rclone path the last discovery ran with; a change triggers a refresh.
    discovery_rclone: String,
    /// `None` follows the window height; a click sets it explicitly.
    console_open: Option<bool>,
    /// "rclone is too old" banner shown above the pages.
    rclone_banner: crate::gui::widgets::rclone_banner::RcloneVersionBanner,
    #[cfg(debug_assertions)]
    /// Debug builds: screenshot automation driven by environment variables.
    snapshots: Option<super::snapshot::Snapshots>,
    /// Tray icon; `None` on Linux or when the OS refused (closing then quits).
    tray: Option<super::tray::Tray>,
    /// The window is hidden in the tray.
    hidden: bool,
    /// Native restoration shared with callbacks, independent of rendering.
    restore_window: Option<super::window_lifecycle::RestoreWindow>,
    /// The tray's Quit started the close: do not hide again.
    quitting: bool,
    /// Whether something ran at the previous tick (see `handle_tray`).
    was_busy: bool,
}

impl RpoolGui {
    /// Load settings and language and start the first background discovery.
    fn new(startup_rclone: &str, from_login: bool) -> Self {
        let mut state = state::load(startup_rclone);
        state.login_choices = crate::login_mount::choices().unwrap_or_default();
        if from_login {
            state.page = Page::Drive;
        }
        super::i18n::set_language(state.settings.language);
        state.updates.start(from_login);
        let mut usage = UsageRefresh::default();
        usage.start(state.settings.rclone.clone(), state.settings.workers);
        Self {
            discovery_rclone: state.settings.rclone.clone(),
            encryption: EncryptionSetup::default(),
            state,
            task: TaskRunner::default(),
            usage,
            login_due: from_login.then(|| std::time::Instant::now() + Duration::from_secs(8)),
            suppress_automatic_encryption: from_login,
            refresh_pending: false,
            console_open: None,
            rclone_banner: Default::default(),
            #[cfg(debug_assertions)]
            snapshots: super::snapshot::Snapshots::from_env(),
            tray: None,
            hidden: false,
            restore_window: None,
            quitting: false,
            was_busy: false,
        }
    }

    /// A mount or job is pending or running: closing for real would stop it.
    fn busy(&self) -> bool {
        self.state.inventory.drive.workspace.busy()
            || self.login_due.is_some()
            || self.state.mount.any_running()
            || self.task.is_running()
            || self.input_job()
    }

    /// These workers outlive the page that originated the request.
    fn input_job(&self) -> bool {
        self.state.inventory.drive.matched.busy()
            || self.state.inventory.drive.links.busy()
            || self.state.inventory.drive.opening.handing_off()
            || self.state.inventory.drive.opening.preparing()
            || self.state.inventory.drive.organize.busy()
            || self.state.inventory.drive.explorer_delete.running()
            || self.state.inventory.drive.folder_checkpoints.busy()
            || self.state.inventory.drive.offline.busy() || self.state.protection.busy()
    }

    /// Shows and focuses the window (order matters: Windows cannot focus a
    /// minimized window, macOS an invisible one).
    fn show_window(&mut self, ctx: &egui::Context) {
        self.hidden = false;
        if let Some(restore) = &self.restore_window {
            restore();
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }

    /// Handles tray clicks and keeps the tray status current. Viewport
    /// commands go out only on transitions: each one requests a repaint.
    fn handle_tray(&mut self, ctx: &egui::Context) {
        while let Some(command) = self.tray.as_ref().and_then(|tray| tray.try_recv()) {
            match command {
                TrayCommand::Show => self.show_window(ctx),
                TrayCommand::Quit => {
                    if self.input_job() {
                        self.show_window(ctx);
                    } else {
                        self.quitting = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
        }
        let busy = self.busy();
        // Work ended on its own while hidden (a mount failed or finished, a
        // job ended): show its result instead of idling invisibly.
        if self.hidden && self.was_busy && !busy && !self.quitting {
            self.show_window(ctx);
        }
        self.was_busy = busy;
        if let Some(tray) = &mut self.tray {
            tray.set_status(&tray_status(&self.state, &self.task));
        }
    }

    /// Per-frame polling of background work: rclone banner, mounts, monitoring,
    /// the connection wizard, task completion handlers, discovery results and
    /// the automatic encryption job.
    fn poll_background(&mut self) {
        self.rclone_banner.poll(&self.state.settings.rclone);
        self.state.mount.poll();
        self.state.protection.poll();
        let explorer = &mut self.state.inventory.drive;
        explorer.poll_workspace(&mut self.state.mount, &mut self.state.settings);
        explorer.offline.poll();
        if let Some(pool) = explorer.folder_checkpoints.poll() {
            explorer.history.refresh_drive.insert(pool);
        }
        // Keeps the live graphs filling while another page is shown.
        self.state.monitoring.poll(std::time::Instant::now());
        let connection_result = self
            .state
            .providers
            .connection
            .as_mut()
            .and_then(|connection| connection.poll());
        if let Some(result) = connection_result {
            // A user-opened wizard is not unattended login discovery, even if
            // its watcher failed after a provider may have been added.
            self.suppress_automatic_encryption = false;
            self.state.providers.connection = None;
            self.refresh_pending = true;
            self.state.providers.setup_notice = Some(match result {
                Ok(()) => tr("Connection wizard closed. Refreshing providers and checking encryption automatically.").into(),
                Err(error) => trf("Connection watcher stopped: {error}. Refreshing provider discovery.", &[("error", &error)]),
            });
        }
        let automatic = self.task.task_name() == Some(AUTO_ENCRYPTION_TASK);
        let provisioning = self.task.task_name() == Some("Create encrypted provider");
        let relocating = self.task.task_name() == Some(storage::providers::LOCATION_TASK);
        let task_finished = self.task.poll();
        if relocating && task_finished.is_some() {
            // Even a failed move may have changed folders; show what is saved now.
            if let Ok(store) = crate::remote_root::load_remote_root_store() {
                self.state.remote_roots = store.roots;
            }
            if let Ok(store) = crate::pool::load_pool_store() {
                self.state.pool_definitions = store.pools;
                self.state.pool_names = self.state.pool_definitions.keys().cloned().collect();
            }
            // Preserve unsaved drafts; name-only aliases canonicalize their selected targets.
            self.state.settings = crate::gui::load_settings(&self.state.settings.rclone);
            self.state.providers.location = Default::default();
            self.refresh_pending = true;
        }
        if provisioning && task_finished == Some(JobStatus::Completed) {
            self.refresh_pending = true;
            self.state.providers.setup_notice = Some(tr("Encrypted provider created. Provider list refreshed automatically; back up your rclone configuration before uploading.").into());
        }
        if automatic && task_finished.is_some() {
            self.state.providers.encryption_failed = task_finished != Some(JobStatus::Completed);
            // Even a failed/cancelled run may have provisioned some providers.
            self.refresh_pending = true;
            self.state.providers.setup_notice = Some(
                if task_finished == Some(JobStatus::Completed) {
                    tr("Provider encryption checked automatically. Back up your rclone configuration to preserve the encryption keys.").into()
                } else {
                    tr("Automatic encryption setup did not complete. See Jobs for details, then use Retry automatic encryption in Providers after resolving the error.").into()
                },
            );
        }
        if let Some(status) = task_finished {
            storage::pools::handle_task_completion(&mut self.state, &self.task, status);
            storage::reprocess::handle_task_completion(&mut self.state, &self.task, status);
            storage::speed_test::handle_task_completion(&mut self.state, &self.task, status);
            storage::metadata_card::handle_task_completion(&mut self.state, &self.task, status);
            maintenance::handle_task_completion(&mut self.state, &self.task, status);
            files::inventory::history::handle_task_completion(
                &mut self.state.inventory.drive.history,
                &self.task,
                status,
            );
        }
        files::upload::poll_batch(&mut self.state, &mut self.task);
        if task_finished.is_some() {
            self.state.dashboard.refresh();
        }
        if let Some(result) = self.usage.poll() {
            match result {
                Ok(snapshot) => {
                    if !self.suppress_automatic_encryption {
                        self.encryption.discover(
                            self.discovery_rclone.clone(),
                            snapshot.catalog_signature,
                            snapshot.needs_encryption,
                        );
                    }
                    self.state.usage_reports = snapshot.reports;
                    self.state.crypt_remotes = snapshot.crypt_remotes;
                    self.state.backing_remotes = snapshot.backing_remotes;
                    for (old, new) in &snapshot.providers.aliases {
                        let rewrite = |value: &mut String| {
                            if let Some(path) = value.strip_prefix(&format!("{old}:")) {
                                *value = format!("{new}{path}");
                            }
                        };
                        for value in &mut self.state.settings.remotes {
                            rewrite(value);
                        }
                        for value in &mut self.state.pools.remotes {
                            rewrite(value);
                        }
                        rewrite(&mut self.state.pools.manual_remote);
                        rewrite(&mut self.state.upload.manual_remote);
                    }
                    self.state.provider_details = snapshot.providers;
                    self.state.providers.missing_encryption = snapshot.missing_encryption;
                    self.state.providers.discovery_known = true;
                    self.state.usage_error = snapshot.warning;
                }
                Err(error) => {
                    self.state.providers.discovery_known = false;
                    self.state.usage_error = Some(error);
                }
            }
        }
        if self.discovery_rclone != self.state.settings.rclone {
            self.encryption.pending = None;
            self.refresh_pending = true;
        }
        let input_job = self.input_job();
        if let Some(rclone) = self.encryption.take_ready(
            input_job || self.task.is_running()
                || self.usage.is_running()
                || self.refresh_pending
                || self.state.providers.connection.is_some(),
        ) {
            debug_assert_eq!(rclone, self.state.settings.rclone);
            self.state.providers.encryption_failed = false;
            if let Err(error) =
                storage::providers::start_automatic_encryption(&self.state, &mut self.task)
            {
                self.state.providers.encryption_failed = true;
                self.state.providers.setup_notice = Some(error);
            }
        }
        let defer = self.usage.is_running() || self.refresh_pending
            || self.state.migration.planning()
            || self.state.providers.connection.is_some()
            || input_job;
        self.state.routines.poll(&mut self.task, &self.state.settings.rclone, defer);
    }

    /// Keep state polling active while minimized and after a visible UI
    /// interaction starts a new task (which happens after `logic` that frame).
    fn schedule_next_tick(&self, ctx: &egui::Context) {
        if self.state.routines.armed() {
            ctx.request_repaint_after(Duration::from_secs(10));
        }
        if self.input_job() {
            ctx.request_repaint_after(Duration::from_millis(200));
        } else if let Some(due) = self.login_due {
            ctx.request_repaint_after(due.saturating_duration_since(std::time::Instant::now()));
        }
        if self.task.is_running()
            || self.rclone_banner.is_checking()
            || self.state.inventory.drive.workspace.busy()
            || self.state.mount.any_running()
            || self.usage.is_running()
            || self.state.providers.connection.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if self.state.monitoring.poll_pending() || !self.state.monitoring.mounts.is_empty() {
            ctx.request_repaint_after(monitoring::state_poll_interval());
        }
    }
}

impl eframe::App for RpoolGui {
    #[cfg(windows)]
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        self.state
            .inventory
            .drive
            .history
            .windows_drag
            .reconcile(input);
    }
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // Dock/native restoration bypasses the tray command queue. Synchronize
        // our bookkeeping before completion handling can decide to show again.
        if self.hidden
            && frame.winit_window().is_some_and(|window| {
                window.is_visible() == Some(true) && window.is_minimized() != Some(true)
            })
        {
            self.hidden = false;
        }
        // eframe calls logic even when a minimized window has no UI pass.
        // Keep draining child output and handling completion while hidden,
        // instead of leaving the whole backlog for the first restored frame.
        self.poll_background();
        // A mounted but idle drive can remain open for weeks. It prevents
        // activation via the runtime lease, not a small scheduled check.
        let now = crate::utils::now_unix();
        let defer_update = self.task.is_running() || self.input_job() || self.usage.is_running()
            || self.login_due.is_some() || self.quitting
            || self.state.monitoring.mounts.iter().any(|m| {
                m.busy_seconds(now).is_some() || m.status.as_ref().is_some_and(|s| {
                    s.matches_mount(&m.entry, now) && (s.queue.pending_files > 0 || s.queue.pending_bytes > 0)
                })
            });
        self.state.updates.tick(ctx, defer_update);
        self.handle_tray(ctx);
        // A close request can also arrive while minimized or hidden, without `ui`.
        if ctx.input(|input| input.viewport().close_requested()) {
            let action = super::tray::close_action(
                self.tray.is_some(),
                self.state.settings.close_to_tray,
                self.busy(),
                self.quitting,
            );
            match action {
                CloseAction::Hide => {
                    // Same pass as the request, so eframe keeps running.
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    if !self.hidden {
                        self.hidden = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    }
                }
                CloseAction::Quit => {
                    if self.input_job() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                        self.quitting = false;
                        self.show_window(ctx);
                    } else {
                        self.login_due = None;
                        self.state.mount.stop_all();
                    }
                }
            }
        } else if !self.quitting && !self.input_job()
            && self
                .login_due
                .is_some_and(|due| std::time::Instant::now() >= due)
        {
            self.login_due = None;
            storage::mount::start_login_mounts(&mut self.state);
        }
        self.schedule_next_tick(ctx);
    }

    /// Every real exit ends here, also macOS Cmd+Q, which never sends a close
    /// request: unmount gracefully, then remove the tray icon at once.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.state.inventory.drive.workspace.stop();
        self.state.mount.stop_all(); // Skips sessions already stopping.
        self.tray = None;
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        #[cfg(debug_assertions)]
        if let Some(snapshots) = &mut self.snapshots {
            snapshots.tick(ui.ctx(), &mut self.state);
        }

        let window = ui.ctx().content_rect();
        let p = theme::pal(ui);
        let compact = window.width() < theme::NAV_COMPACT_BELOW;
        egui::Panel::left(if compact {
            "navigation-compact"
        } else {
            "navigation"
        })
        .resizable(false)
        .exact_size(if compact {
            theme::NAVIGATION_COMPACT_WIDTH
        } else {
            theme::NAVIGATION_WIDTH
        })
        .frame(
            egui::Frame::new()
                .fill(p.nav)
                .inner_margin(egui::Margin::symmetric(8, 8)),
        )
        .show(ui, |ui| navigation::show(ui, &mut self.state, compact));

        egui::Panel::top("top-bar")
            .frame(
                egui::Frame::new()
                    .fill(p.bg)
                    .inner_margin(egui::Margin::symmetric(16, 8)),
            )
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(navigation::title(&self.state)).size(19.0).strong());
                    if self.task.is_running() && ui.link(tr("Running")).on_hover_text(self.task.task_name().unwrap_or(tr("operation"))).clicked() {
                        self.state.page = Page::Jobs;
                    }
                    if ui.available_width() > 255. { mount_badge(ui, &self.state); }
                    if ui.available_width() > 130. {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            egui::widgets::global_theme_preference_switch(ui);
                        });
                    } else { egui::widgets::global_theme_preference_switch(ui); }
                });
            });
        self.rclone_banner.show(ui);
        self.state.updates.banner(ui);
        self.state
            .inventory
            .drive
            .folder_checkpoints
            .show_status(ui);

        // The console starts collapsed on short windows and opens while a
        // task runs, unless the user chose otherwise.
        let open = self.console_open.unwrap_or(self.task.is_running()
            && window.height() >= theme::CONSOLE_MINI_BELOW);
        if open {
            egui::Panel::bottom("task-console")
                .resizable(true)
                .default_size(theme::TASK_CONSOLE_HEIGHT)
                .size_range(110.0..=(window.height() * 0.5).max(120.0))
                .show(ui, |ui| {
                    if task_console(ui, &mut self.task, true) {
                        self.console_open = Some(false);
                    }
                });
        } else {
            egui::Panel::bottom("task-console-mini")
                .resizable(false)
                .exact_size(theme::TASK_CONSOLE_MINI_HEIGHT)
                .show(ui, |ui| {
                    if task_console(ui, &mut self.task, false) {
                        self.console_open = Some(true);
                    }
                });
        }

        if self.state.page != Page::Maintenance || self.state.maintenance_section != state::MaintenanceSection::Protection {
            self.state.protection.leave();
        }
        if self.state.page != Page::Explorer {
            self.state.inventory.drive.matched.leave();
            self.state.inventory.drive.links.leave();
            self.state.inventory.drive.organize.leave();
            self.state.inventory.drive.workspace.cancel_review();
            self.state.inventory.drive.explorer_delete.cancel();
            self.state.inventory.drive.opening.leave();
            self.state.inventory.drive.offline.leave();
            self.state.inventory.drive.drive_drop.cancel_review();
            self.state.inventory.drive.new_folder.cancel();
            self.state.inventory.drive.folder_checkpoints.close();
            #[cfg(windows)]
            self.state.inventory.drive.history.windows_drag.clear();
        }
        let pinning = self.state.inventory.drive.offline.busy();
        let matching = self.state.inventory.drive.matched.busy();
        egui::CentralPanel::default().show(ui, |ui| match self.state.page {
            page if page != Page::Explorer && matching => {
                ui.spinner();
                ui.label(tr("Finishing the metadata check. Its result will be discarded."));
            }
            Page::Drive | Page::Storage | Page::Settings | Page::Files | Page::Maintenance if pinning => {
                theme::card(ui).show(ui, |ui| {
                    ui.label(tr("Finish the offline operation or close its viewer before changing storage settings."));
                    if ui.button(tr("File Explorer")).clicked() { self.state.page = Page::Explorer; }
                });
            }
            Page::Dashboard => dashboard::show(ui, &mut self.state, &mut self.usage),
            Page::Drive => storage::mount::show(ui, &mut self.state),
            Page::Explorer => files::inventory::show_explorer(ui, &mut self.state, &mut self.task),
            Page::Files => files::show(ui, &mut self.state, &mut self.task),
            Page::Storage => storage::show(ui, &mut self.state, &mut self.task),
            Page::Monitoring => monitoring::show(ui, &mut self.state, &self.task),
            Page::Jobs => jobs::show(ui, &mut self.state, &mut self.task),
            Page::Maintenance => maintenance::show(ui, &mut self.state, &mut self.task),
            Page::Settings => settings::show(ui, &mut self.state, &mut self.task),
        });
        self.refresh_pending |= std::mem::take(&mut self.state.providers.refresh_requested);
        self.refresh_pending |= std::mem::take(&mut self.state.pools.refresh_requested);
        if self.refresh_pending && !self.usage.is_running() && !self.state.inventory.drive.offline.busy()
            && !self.state.inventory.drive.matched.busy() {
            self.refresh_pending = false;
            self.discovery_rclone = self.state.settings.rclone.clone();
            self.usage.start(
                self.state.settings.rclone.clone(),
                self.state.settings.workers,
            );
            ui.ctx().request_repaint();
        }
        self.schedule_next_tick(ui.ctx());
        #[cfg(windows)]
        self.state
            .inventory
            .drive
            .history
            .windows_drag
            .dispatch(ui.ctx());
    }
}

/// The tray menu's status line, in the mount badge's wording.
fn tray_status(state: &GuiState, task: &TaskRunner) -> String {
    let sessions = storage::mount::mounted_sessions(state);
    let mounted = sessions.iter().filter(|s| s.mounted).count();
    match mounted {
        0 if !sessions.is_empty() => tr("Drive task running").to_string(),
        0 if task.is_running() => tr("Running").to_string(),
        0 => tr("No drives mounted").to_string(),
        1 => tr("Drive mounted").to_string(),
        n => trf("{n} drives mounted", &[("n", &n)]),
    }
}

/// How many drives are mounted (and which pool the Drive page shows), or
/// that a drive sync/maintenance run is busy.
fn mount_badge(ui: &mut egui::Ui, state: &GuiState) {
    use crate::gui::widgets::{status_badge, StatusTone};
    let sessions = storage::mount::mounted_sessions(state);
    let mounted: Vec<_> = sessions.iter().filter(|s| s.mounted).collect();
    let pools = sessions
        .iter()
        .map(|s| s.pool.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let (label, tone) = match mounted.as_slice() {
        [] if sessions.is_empty() => return,
        [] => (tr("Drive task running").to_string(), StatusTone::Neutral),
        [_] => (tr("Drive mounted").to_string(), StatusTone::Info),
        _ => (trf("{n} drives mounted", &[("n", &mounted.len())]), StatusTone::Info),
    };
    ui.scope(|ui| status_badge(ui, &label, tone))
        .response
        .on_hover_text(pools);
}

#[cfg(test)]
mod tests {
    use super::EncryptionSetup;

    #[test]
    fn automatic_setup_waits_for_idle_and_does_not_repeat_failed_catalog() {
        let mut setup = EncryptionSetup::default();
        setup.discover("rclone".into(), "catalog-a".into(), true);
        assert!(setup.take_ready(true).is_none());
        assert_eq!(setup.take_ready(false).as_deref(), Some("rclone"));
        setup.discover("rclone".into(), "catalog-a".into(), true);
        assert!(setup.take_ready(false).is_none());
        setup.discover("rclone".into(), "catalog-b".into(), true);
        assert_eq!(setup.take_ready(false).as_deref(), Some("rclone"));
    }

    #[test]
    fn fully_covered_discovery_clears_pending_and_rclone_change_rechecks() {
        let mut setup = EncryptionSetup::default();
        setup.discover("rclone".into(), "catalog".into(), true);
        setup.discover("rclone".into(), "catalog".into(), false);
        assert!(setup.take_ready(false).is_none());
        setup.discover("rclone".into(), "catalog".into(), true);
        assert!(setup.take_ready(false).is_some());
        setup.discover("other-rclone".into(), "catalog".into(), true);
        assert_eq!(setup.take_ready(false).as_deref(), Some("other-rclone"));
    }
}
