//! Maintenance › Protection center: one task-oriented screen that joins the
//! protection files audit, the capacity trend, local backup check receipts and
//! the session scheduler (routines::Panel::show).
//!
//! Entry points: Panel (the field GuiState.protection), show, and the optional
//! per-frame Panel::poll. Nothing is queried or changed on its own: every
//! command runs only after a click, as a bounded child process (time limit,
//! output ceiling, cancel) whose JSON is read by dedicated parsers. A full hash
//! check and the local history append each need a separate, input-bound
//! consent. Results are kept per selection; one that no longer matches the
//! chosen pool, its saved definition, scope or backup name is flagged and left
//! out of the summary, and old results are labeled stale.
//! The opt-in backup health card (assurance builds only) is a manual, read-only
//! reading of three points in time and is likewise independent of that summary.
//! The opt-in restic card (local inspections and, only in builds with the
//! engine's write gates, an explicitly approved save and the two-stage clean-PC
//! recovery wizard) is independent and never feeds that summary.

mod assess;
mod assistant;
mod capacity_view;
mod evidence_view;
#[cfg(all(feature = "restic-scheduled", any(target_os = "macos", target_os = "linux")))]
/// Dev-only frozen copy of a local repository; every step needs explicit approval.
mod freeze;
#[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
/// Independent post-interruption guide. No recovery worker or approval lives here.
mod incident;
mod files_view;
#[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
/// Opt-in, human-only three-point backup health reading; never part of the summary.
mod health;
mod overview;
#[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
/// Manual, session-only schedule and recovery record status card.
mod readiness;
mod report;
mod request;
/// Session-only restic card and clean-PC recovery wizard, independent of native evidence.
mod restic;
mod runner;
mod slot;
mod text;
#[cfg(test)]
mod tests;

use crate::gui::i18n::{tr, trf};
use crate::gui::screens::maintenance::routines as schedule;
use crate::gui::state::{GuiState, MaintenanceSection};
use crate::gui::task::TaskRunner;
use crate::gui::theme;
use crate::gui::widgets::{section_header, status_badge, StatusTone};
use eframe::egui;
use overview::{Action, Source};
use request::{CheckLevel, Inputs, Key, Keys};
use runner::Job;
use slot::Slot;
use std::time::Duration;

/// State of the Protection center. Held in GuiState.protection; Default is empty
/// and starts nothing.
#[derive(Default)]
pub(crate) struct Panel {
    inputs: Inputs,
    scan: Slot<report::FilesData>,
    deep: Slot<report::FilesData>,
    trend: Slot<report::TrendReport>,
    receipts: Slot<report::ReceiptList>,
    attempt: Slot<Option<report::Receipt>>,
    scan_list: files_view::ListState,
    deep_list: files_view::ListState,
    /// Consent for one exact hash check (pool, definition, scope, path).
    deep_ack: Option<Key>,
    /// Consent for one exact remote observation plus local append (pool, file).
    observe_ack: Option<Key>,
    /// Independent restic card and recovery wizard; never contributes native evidence.
    restic: restic::Card,
    /// Optional assistant queries never contribute to the evidence summary.
    assistant: assistant::Card,
    #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
    /// Manual read-only schedule status and recovery record check; never in the summary.
    readiness: readiness::Card,
    #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
    /// A single manual observation; never evidence of a completed restore.
    incident: incident::Card,
    #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
    /// Discard observations and checklists after a pool or environment change.
    incident_context: (String, String, String),
    #[cfg(all(feature = "restic-scheduled", any(target_os = "macos", target_os = "linux")))]
    /// Opt-in, human-approved frozen copy; never part of the summary.
    freeze: freeze::Card,
    #[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
    /// Opt-in, manual, read-only status of three points in time; never in the summary.
    health: health::Card,
    scroll_schedule: bool,
}

/// Everything the frame needs from outside the panel.
struct Env<'a> {
    pools: &'a [String],
    rclone: &'a str,
    fingerprint: String,
    task_running: bool,
    task_name: Option<String>,
    now: u64,
    armed: bool,
}

/// Draws the Protection center. Called by maintenance::show for the Protection
/// section.
pub(crate) fn show(ui: &mut egui::Ui, state: &mut GuiState, task: &mut TaskRunner) {
    let GuiState {
        protection,
        pool_names,
        pool_definitions,
        remote_roots,
        routines,
        settings,
        maintenance_section,
        ..
    } = state;
    if protection.poll() {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
    protection.normalize(pool_names.as_slice());
    let env = Env {
        pools: pool_names.as_slice(),
        rclone: settings.rclone.as_str(),
        fingerprint: {
            let mut identity = blake3::Hasher::new();
            identity.update(request::fingerprint(pool_definitions.get(&protection.inputs.pool)).as_bytes());
            identity.update(settings.rclone.as_bytes());
            for (name, root) in remote_roots.iter() {
                identity.update(&[0]); identity.update(name.as_bytes());
                identity.update(&[0]); identity.update(root.as_bytes());
            }
            identity.finalize().to_hex().to_string()
        },
        task_running: task.is_running(),
        task_name: task.task_name().map(str::to_owned),
        now: crate::utils::now_unix(),
        armed: routines.armed(),
    };
    let go = theme::page_body(ui, "maintenance-protection", |ui| {
        protection.draw(ui, &env, routines)
    });
    if let Some(section) = go {
        *maintenance_section = section;
    }
}

impl Panel {
    /// Collects finished queries without blocking. True while any still runs, so
    /// the caller can keep repainting. Safe to call every frame from anywhere;
    /// show also calls it. Calling it from the app loop lets results arrive
    /// while another page is open.
    pub(crate) fn poll(&mut self) -> bool {
        let scan = self.scan.poll();
        let deep = self.deep.poll();
        let trend = self.trend.poll();
        let receipts = self.receipts.poll();
        let attempt = self.attempt.poll();
        let restic = self.restic.poll();
        let running = scan | deep | trend | receipts | attempt | restic | self.assistant.poll();
        #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
        let running = running | self.readiness.poll() | self.incident.poll();
        #[cfg(all(feature = "restic-scheduled", any(target_os = "macos", target_os = "linux")))]
        let running = running | self.freeze.poll();
        #[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
        let running = running | self.health.poll();
        running
    }

    /// Leaving the view drops only unconsumed confirmations. Running queries
    /// are still collected by the app and stay bound to their original input.
    pub(crate) fn leave(&mut self) {
        self.disarm_native();
        self.restic.leave();
        self.assistant.leave();
        #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
        {
            self.readiness.leave();
            self.incident.leave();
        }
        #[cfg(all(feature = "restic-scheduled", any(target_os = "macos", target_os = "linux")))]
        self.freeze.leave();
        #[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
        self.health.leave();
    }

    /// Clears the pool-bound acknowledgements without affecting restic.
    fn disarm_native(&mut self) {
        self.deep_ack = None;
        self.observe_ack = None;
    }

    /// Whether any query is running.
    pub(crate) fn busy(&self) -> bool {
        let busy = self.scan.running()
            || self.deep.running()
            || self.trend.running()
            || self.receipts.running()
            || self.attempt.running()
            || self.restic.busy()
            || self.assistant.busy();
        #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
        let busy = busy || self.readiness.busy() || self.incident.busy();
        #[cfg(all(feature = "restic-scheduled", any(target_os = "macos", target_os = "linux")))]
        let busy = busy || self.freeze.busy();
        #[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
        let busy = busy || self.health.busy();
        busy
    }

    /// Keeps the selected pool among the saved pools; a lone pool is preselected
    /// (a selection only, nothing is queried).
    fn normalize(&mut self, pools: &[String]) {
        if !pools.iter().any(|name| *name == self.inputs.pool) {
            self.inputs.pool = if pools.len() == 1 { pools[0].clone() } else { String::new() };
        }
    }

    fn draw(
        &mut self,
        ui: &mut egui::Ui,
        env: &Env,
        scheduler: &mut schedule::Panel,
    ) -> Option<MaintenanceSection> {
        let mut go = None;
        section_header(
            ui,
            tr("Protection center"),
            Some(tr("See which files lack protection, how long free space will last, and what recent checks and restore drills actually prove. Nothing is queried until you click.")),
        );
        let target_at_start = self.inputs.pool.clone();
        self.target_card(ui, env);
        if target_at_start != self.inputs.pool {
            self.disarm_native();
            self.assistant.leave();
            // The restic card and wizard bind to the saved pool: disarm them too.
            self.restic.invalidate();
            #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
            {
                self.incident.leave();
                self.readiness.leave();
            }
            #[cfg(all(feature = "restic-scheduled", any(target_os = "macos", target_os = "linux")))]
            self.freeze.invalidate();
            #[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
            self.health.leave();
            ui.ctx().request_repaint();
            return None;
        }
        let keys = Keys::new(&self.inputs, &env.fingerprint);
        if self.deep_ack.as_ref().is_some_and(|k| k != &keys.deep) { self.deep_ack = None; }
        if self.observe_ack.as_ref().is_some_and(|k| k != &keys.trend) { self.observe_ack = None; }

        let mut model = overview::build(&overview::Inputs {
            scan: source(&self.scan, &keys.scan, env.now),
            deep: source(&self.deep, &keys.deep, env.now),
            trend: source(&self.trend, &keys.trend, env.now),
            receipts: source(&self.receipts, &keys.receipts, env.now),
            attempt: source(&self.attempt, &keys.receipts, env.now),
            now: env.now,
        });
        // A button that could not run (invalid inputs) is not offered.
        let can_scan = request::scan_spec(&self.inputs).is_ok();
        let can_trend = request::trend_spec(&self.inputs, false).is_ok();
        let can_receipts = request::receipt_specs(&self.inputs).is_ok();
        for item in &mut model.todos {
            if let Some((_, action)) = item.action {
                let allowed = match action {
                    Action::RunScan | Action::RunScanSize => can_scan,
                    Action::RunTrend => can_trend,
                    Action::LoadReceipts => can_receipts,
                    Action::OpenIntegrity | Action::ScrollSchedule => true,
                };
                if !allowed {
                    item.action = None;
                }
            }
        }
        let action = theme::card_section(
            ui,
            tr("Summary"),
            Some(tr("Built only from results that match the current selection. Missing or outdated evidence is shown as unknown, never as healthy.")),
            |_| {},
            |ui| overview::show(ui, &model),
        );
        match action {
            Some(Action::RunScan) => self.start_scan(env, &keys),
            Some(Action::RunScanSize) => {
                self.inputs.level = CheckLevel::Size;
                self.start_scan(env, &keys);
            }
            Some(Action::RunTrend) => self.start_trend(env, &keys, false),
            Some(Action::LoadReceipts) => self.start_receipts(env, &keys),
            Some(Action::OpenIntegrity) => go = Some(MaintenanceSection::Integrity),
            Some(Action::ScrollSchedule) => self.scroll_schedule = true,
            None => {}
        }

        let blocked = self.busy() || env.task_running;
        self.assistant.show(ui, &self.inputs, env, blocked);
        #[cfg(not(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux"))))]
        self.restic.show(ui, env, &self.inputs.pool);
        #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
        {
            let context = &mut self.incident_context;
            if context.0 != self.inputs.pool || context.1 != env.fingerprint || context.2 != env.rclone {
                self.incident.leave();
                self.readiness.leave();
                *context = (self.inputs.pool.clone(), env.fingerprint.clone(), env.rclone.to_owned());
            }
            let guide_busy = self.incident.busy();
            #[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
            let guide_busy = guide_busy || self.health.busy();
            ui.add_enabled_ui(!guide_busy, |ui| self.restic.show(ui, env, &self.inputs.pool));
            let busy = self.busy() || env.task_running;
            let navigate = self.incident.show(ui, env.rclone, busy);
            if navigate && !self.busy() && !env.task_running {
                // Navigation only: no paths, selections, keys or consents cross this boundary.
                self.restic.leave();
                #[cfg(feature = "restic-scheduled")]
                self.freeze.leave();
                self.readiness.open_recovery_check();
                ui.scroll_to_cursor(Some(egui::Align::TOP));
                ui.ctx().request_repaint();
            }
            let check_blocked = self.busy() || env.task_running;
            self.readiness.show(ui, env.rclone, check_blocked);
        }
        #[cfg(all(feature = "restic-scheduled", any(target_os = "macos", target_os = "linux")))]
        {
            let copy_blocked = self.busy() || env.task_running;
            self.freeze.show(ui, env, &self.inputs.pool, copy_blocked);
        }
        #[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
        {
            // Any other running task or query blocks it, and it blocks the others.
            let health_blocked = self.busy() || env.task_running;
            self.health.show(ui, env, &self.inputs.pool, health_blocked);
        }
        self.files_card(ui, env, &keys);
        self.capacity_card(ui, env, &keys);
        self.evidence_card(ui, env, &keys);
        self.schedule_card(ui, env, scheduler);
        go
    }

    fn target_card(&mut self, ui: &mut egui::Ui, env: &Env) {
        theme::card_section(
            ui,
            tr("Target"),
            Some(tr("Pick the saved pool and the backup name whose evidence you want to see.")),
            |_| {},
            |ui| {
                if env.pools.is_empty() {
                    theme::hint(ui, tr("No saved pool exists yet. Create one in Storage › Pools, then return here."));
                    return;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label(tr("Saved pool"));
                    egui::ComboBox::from_id_salt("protection-pool")
                        .selected_text(if self.inputs.pool.is_empty() {
                            tr("Select pool")
                        } else {
                            self.inputs.pool.as_str()
                        })
                        .show_ui(ui, |ui| {
                            for name in env.pools {
                                ui.selectable_value(&mut self.inputs.pool, name.clone(), name.as_str());
                            }
                        });
                });
                if self.inputs.pool.is_empty() {
                    warn_text(ui, tr(request::MSG_NO_POOL));
                }
                ui.add_space(theme::SUBSECTION_GAP);
                field(ui, tr("Backup name"), &mut self.inputs.job, tr("e.g. documents"));
                let job = self.inputs.job.trim();
                if !job.is_empty() && !request::valid_job(job) {
                    warn_text(ui, tr(request::MSG_BAD_JOB));
                } else {
                    theme::hint(ui, tr("Used for local check receipts and optional backup queries. Nothing is created."));
                }
            },
        );
    }

    fn files_card(&mut self, ui: &mut egui::Ui, env: &Env, keys: &Keys) {
        let mut run_scan = false;
        let mut run_deep = false;
        let mut cancel_scan = false;
        let mut cancel_deep = false;
        let mut prefill: Option<String> = None;
        theme::card_section(
            ui,
            tr("Files with protection gaps"),
            Some(tr("Reads the published file list and shard evidence through the command. Nothing is changed.")),
            |_| {},
            |ui| {
                if let Some(name) = &env.task_name {
                    if env.task_running {
                        theme::hint(
                            ui,
                            &trf(
                                "Another task is running ({name}). These queries are read-only but share the network; hash checks wait until it ends.",
                                &[("name", name)],
                            ),
                        );
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label(tr("Evidence level"));
                    for level in [CheckLevel::Metadata, CheckLevel::Size] {
                        ui.selectable_value(&mut self.inputs.level, level, level.title());
                    }
                });
                theme::hint(
                    ui,
                    if self.inputs.level == CheckLevel::Metadata {
                        tr("Topology only: no remote shard is read, so most files stay unconfirmed.")
                    } else {
                        tr("Checks that every shard exists with the expected size. A matching size is not hash proof.")
                    },
                );
                field(
                    ui,
                    tr("Workspace folder (optional)"),
                    &mut self.inputs.workspace,
                    tr("Only to select one online workspace's generation"),
                );
                let spec = request::scan_spec(&self.inputs);
                let running = self.scan.running();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(spec.is_ok() && !running, egui::Button::new(tr("Check protection gaps")))
                        .clicked()
                    {
                        run_scan = true;
                    }
                    running_status(ui, self.scan.elapsed(), &mut cancel_scan);
                });
                if let Err(message) = &spec {
                    if !self.inputs.pool.is_empty() {
                        warn_text(ui, tr(*message));
                    }
                }
                let view = files_view::View {
                    slot: &self.scan,
                    key: &keys.scan,
                    now: env.now,
                    id: "protection-scan",
                    empty: "No scan result yet. Choose an evidence level and run it.",
                };
                if let Some(path) = files_view::show_slot(ui, &view, &mut self.scan_list) {
                    prefill = Some(path);
                }

                ui.separator();
                ui.label(egui::RichText::new(tr("Hash check")).strong());
                theme::hint(
                    ui,
                    tr("Reads shard bytes and verifies BLAKE3. It can take a long time and use a lot of traffic, so it asks for your consent each time."),
                );
                field(
                    ui,
                    tr("File path (empty = whole pool)"),
                    &mut self.inputs.deep_path,
                    tr("Exact visible path, e.g. docs/report.txt"),
                );
                let deep_spec = request::deep_spec(&self.inputs);
                let deep_running = self.deep.running();
                let scope = if self.inputs.deep_path.is_empty() {
                    tr("every shard of the whole pool")
                } else {
                    tr("all shards of this file")
                };
                let mut ack = self.deep_ack.as_ref() == Some(&keys.deep);
                let consent = trf(
                    "I consent to reading {scope} from storage. Time limit {minutes} min.",
                    &[("scope", &scope), ("minutes", &(CheckLevel::Full.timeout().as_secs() / 60))],
                );
                if ui.checkbox(&mut ack, consent).changed() {
                    self.deep_ack = ack.then(|| keys.deep.clone());
                }
                ui.horizontal_wrapped(|ui| {
                    let enabled = deep_spec.is_ok() && ack && !deep_running && !env.task_running;
                    if ui
                        .add_enabled(enabled, egui::Button::new(tr("Run hash check")))
                        .clicked()
                    {
                        run_deep = true;
                    }
                    running_status(ui, self.deep.elapsed(), &mut cancel_deep);
                });
                if let Err(message) = &deep_spec {
                    if !self.inputs.pool.is_empty() {
                        warn_text(ui, tr(*message));
                    }
                }
                let view = files_view::View {
                    slot: &self.deep,
                    key: &keys.deep,
                    now: env.now,
                    id: "protection-deep",
                    empty: "No hash check result yet.",
                };
                // The per-file shortcut of the hash-check list is not offered a second time.
                let _ = files_view::show_slot(ui, &view, &mut self.deep_list);
            },
        );
        if cancel_scan {
            self.scan.cancel();
        }
        if cancel_deep {
            self.deep.cancel();
        }
        if let Some(path) = prefill {
            self.inputs.deep_path = path;
            self.deep_ack = None;
        }
        if run_scan {
            self.start_scan(env, keys);
        }
        if run_deep {
            self.start_deep(env, keys);
        }
    }

    fn capacity_card(&mut self, ui: &mut egui::Ui, env: &Env, keys: &Keys) {
        let mut run_trend = false;
        let mut run_observe = false;
        let mut cancel = false;
        theme::card_section(
            ui,
            tr("Capacity outlook"),
            Some(tr("Forecast from your own local history of quota observations.")),
            |_| {},
            |ui| {
                field(
                    ui,
                    tr("History file for this pool"),
                    &mut self.inputs.history,
                    tr("Absolute path of a private JSON Lines file for this pool"),
                );
                theme::hint(
                    ui,
                    tr("One file per pool, in a folder only you control. Analysis only reads it and never creates or changes it."),
                );
                let spec = request::trend_spec(&self.inputs, false);
                let observe_spec = request::trend_spec(&self.inputs, true);
                let running = self.trend.running();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(spec.is_ok() && !running, egui::Button::new(tr("Analyze history")))
                        .clicked()
                    {
                        run_trend = true;
                    }
                    running_status(ui, self.trend.elapsed(), &mut cancel);
                });
                if let Err(message) = &spec {
                    if self.inputs.history.trim().is_empty() {
                        theme::hint(ui, tr(*message));
                    } else if !self.inputs.pool.is_empty() {
                        warn_text(ui, tr(*message));
                    }
                }

                ui.separator();
                ui.label(egui::RichText::new(tr("Add an observation")).strong());
                theme::hint(
                    ui,
                    tr("Queries the quota of every account in this pool and appends one line to the history file above. It cannot be undone from here and never repeats on its own."),
                );
                let file = self.inputs.history.trim();
                if !file.is_empty() {
                    ui.small(trf("File: {path}", &[("path", &text::clean(file, 300))]));
                }
                let mut ack = self.observe_ack.as_ref() == Some(&keys.trend);
                if ui
                    .checkbox(
                        &mut ack,
                        tr("I consent to a remote quota query and to appending one line to this local file."),
                    )
                    .changed()
                {
                    self.observe_ack = ack.then(|| keys.trend.clone());
                }
                if ui
                    .add_enabled(
                        observe_spec.is_ok() && ack && !running && !env.task_running,
                        egui::Button::new(tr("Observe and append")),
                    )
                    .clicked()
                {
                    run_observe = true;
                }
                capacity_view::show_slot(ui, &self.trend, &keys.trend, env.now);
            },
        );
        if cancel {
            self.trend.cancel();
        }
        if run_trend {
            self.start_trend(env, keys, false);
        }
        if run_observe {
            self.start_trend(env, keys, true);
        }
    }

    fn evidence_card(&mut self, ui: &mut egui::Ui, env: &Env, keys: &Keys) {
        let mut load = false;
        let mut cancel = false;
        theme::card_section(
            ui,
            tr("Backup checks and restore drills"),
            Some(tr("Local receipts written by earlier verification and restore-drill runs. No storage is contacted.")),
            |_| {},
            |ui| {
                let spec = request::receipt_specs(&self.inputs);
                let running = self.receipts.running() || self.attempt.running();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(spec.is_ok() && !running, egui::Button::new(tr("Load receipts")))
                        .clicked()
                    {
                        load = true;
                    }
                    running_status(ui, self.receipts.elapsed().or(self.attempt.elapsed()), &mut cancel);
                });
                if let Err(message) = &spec {
                    if !self.inputs.pool.is_empty() && !self.inputs.job.trim().is_empty() {
                        warn_text(ui, tr(*message));
                    } else {
                        theme::hint(ui, tr("Choose a pool and enter the backup name in Target."));
                    }
                }
                evidence_view::show(ui, &self.receipts, &self.attempt, &keys.receipts, env.now);
            },
        );
        if cancel {
            self.receipts.cancel();
            self.attempt.cancel();
        }
        if load {
            self.start_receipts(env, keys);
        }
    }

    fn schedule_card(&mut self, ui: &mut egui::Ui, env: &Env, scheduler: &mut schedule::Panel) {
        let anchor = ui.allocate_response(egui::vec2(0.0, 0.0), egui::Sense::hover());
        if self.scroll_schedule {
            anchor.scroll_to_me(Some(egui::Align::TOP));
            self.scroll_schedule = false;
        }
        theme::card_section(
            ui,
            tr("Schedule checks"),
            Some(tr("Schedule backup verification, integrity checks and restore drills. Schedules run only while this app stays open.")),
            |_| {},
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if env.armed {
                        status_badge(ui, tr("Armed in this session"), StatusTone::Success);
                    } else {
                        status_badge(ui, tr("Nothing armed"), StatusTone::Neutral);
                    }
                });
                scheduler.show(ui, env.rclone);
            },
        );
    }

    fn start_scan(&mut self, env: &Env, keys: &Keys) {
        if self.scan.running() || Keys::new(&self.inputs, &env.fingerprint).scan != keys.scan { return; }
        let Ok(spec) = request::scan_spec(&self.inputs) else {
            return;
        };
        let level = if self.inputs.level == CheckLevel::Full { CheckLevel::Size } else { self.inputs.level };
        launch(&mut self.scan, env.rclone, keys.scan.clone(), spec, move |bytes| {
            report::files(bytes, level)
        });
    }

    fn start_deep(&mut self, env: &Env, keys: &Keys) {
        let consented = self.deep_ack.as_ref() == Some(&keys.deep);
        let Ok(spec) = request::deep_spec(&self.inputs) else {
            return;
        };
        if !consented || env.task_running || self.deep.running()
            || Keys::new(&self.inputs, &env.fingerprint).deep != keys.deep {
            return;
        }
        launch(&mut self.deep, env.rclone, keys.deep.clone(), spec, |bytes| {
            report::files(bytes, CheckLevel::Full)
        });
        // Consent covers exactly one run.
        self.deep_ack = None;
    }

    fn start_trend(&mut self, env: &Env, keys: &Keys, observe: bool) {
        if self.trend.running() || Keys::new(&self.inputs, &env.fingerprint).trend != keys.trend { return; }
        if observe && (self.observe_ack.as_ref() != Some(&keys.trend) || env.task_running) {
            return;
        }
        let Ok(spec) = request::trend_spec(&self.inputs, observe) else {
            return;
        };
        launch(&mut self.trend, env.rclone, keys.trend.clone(), spec, move |bytes| {
            report::trend(bytes, observe)
        });
        if observe {
            self.observe_ack = None;
        }
    }

    fn start_receipts(&mut self, env: &Env, keys: &Keys) {
        if self.receipts.running() || self.attempt.running()
            || Keys::new(&self.inputs, &env.fingerprint).receipts != keys.receipts { return; }
        let Ok((list_spec, attempt_spec)) = request::receipt_specs(&self.inputs) else {
            return;
        };
        let job = self.inputs.job.trim().to_owned();
        let attempt_job = job.clone();
        launch(&mut self.receipts, env.rclone, keys.receipts.clone(), list_spec, move |bytes| {
            report::receipts(bytes, &job)
        });
        launch(&mut self.attempt, env.rclone, keys.receipts.clone(), attempt_spec, move |bytes| {
            report::attempt(bytes, &attempt_job)
        });
    }
}

/// Starts one query in a slot unless it is already running.
fn launch<T, F>(slot: &mut Slot<T>, rclone: &str, key: Key, spec: request::Spec, parse: F)
where
    T: Send + 'static,
    F: FnOnce(&[u8]) -> Result<T, &'static str> + Send + 'static,
{
    if slot.running() {
        return;
    }
    slot.start(key, Job::spawn(rclone.to_owned(), spec, parse));
}

/// A stored result as the summary may use it: only when its key equals the key
/// of the present inputs.
fn source<'a, T>(slot: &'a Slot<T>, key: &Key, now: u64) -> Source<'a, T> {
    match slot.ok() {
        Some(stored) if stored.key == *key => Source::Ready {
            data: &stored.data,
            age: now.saturating_sub(stored.finished_unix),
            refresh_failed: slot
                .err()
                .is_some_and(|err| err.key == *key && err.finished_unix >= stored.finished_unix),
        },
        Some(_) => Source::Different,
        None if slot.err().is_some() => Source::Failed,
        None => Source::Missing,
    }
}

fn field(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str) {
    ui.label(label);
    ui.add(
        egui::TextEdit::singleline(value)
            .desired_width(f32::INFINITY)
            .hint_text(hint.to_owned()),
    );
}

fn warn_text(ui: &mut egui::Ui, message: &str) {
    let (_, color) = theme::warning_colors(ui.visuals().dark_mode);
    ui.label(egui::RichText::new(message).color(color));
}

fn running_status(ui: &mut egui::Ui, elapsed: Option<Duration>, cancel: &mut bool) {
    if let Some(elapsed) = elapsed {
        ui.spinner();
        ui.small(trf("Running… {secs}s", &[("secs", &elapsed.as_secs())]));
        if ui.small_button(tr("Cancel")).clicked() {
            *cancel = true;
        }
    }
}
