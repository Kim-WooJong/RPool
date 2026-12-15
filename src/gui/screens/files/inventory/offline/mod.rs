//! One reviewed selection. Listing revisions and locally pinned bytes are
//! independent; no display label or text field is ever an execution input.
mod source;
mod worker;

use super::drive_state::{DriveForm, DriveLoad};
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::presentation::format_bytes;
use eframe::egui;
pub(crate) use source::Origin;
use source::{Selection, State};
use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc};
use std::time::{Duration, Instant};
use worker::{Action, Locations, Plan, Reply};

/// Explicit local review suspends only periodic cloud metadata refresh, not
/// the mount probe. A new source operation must use a recent listing.
const REVIEW_LIMIT: Duration = Duration::from_secs(300);

/// Single-flight even across navigation. Invalidating a view is not a claim
/// that an already launched, explicitly approved write was cancelled.
#[derive(Debug)]
struct Job {
    action: Action,
    valid: Arc<AtomicBool>,
    rx: mpsc::Receiver<Option<Reply>>,
}

/// Nonpersistent; separate from mount defaults, saved profiles and clipboard.
#[derive(Debug, Default)]
pub(crate) struct Panel {
    listing: Option<Instant>,
    target: Option<Arc<Selection>>,
    locations: Locations,
    plan: Option<Plan>,
    job: Option<Job>,
    expanded: bool,
    plaintext: bool,
    network: bool,
    display: bool,
    failed: bool,
}

impl Panel {
    /// Called by the existing refresh scheduler.
    pub(crate) fn reviewing(&self) -> bool { self.expanded }

    /// Keep the single-flight guard until the worker actually exits.
    pub(crate) fn busy(&self) -> bool { self.job.is_some() }

    /// Pool/page changes require a new local location choice as well.
    pub(crate) fn leave(&mut self) {
        self.invalidate();
        self.locations = Locations::default();
    }

    /// Invalidate the authorization, including the second step of a preflight.
    fn invalidate(&mut self) {
        if let Some(job) = &self.job { job.valid.store(false, Ordering::Release); }
        self.target = None;
        self.listing = None;
        self.expanded = false;
        self.reset_plan();
    }

    /// Every invocation consumes all three independent confirmations.
    fn clear_consent(&mut self) {
        self.plaintext = false;
        self.network = false;
        self.display = false;
    }

    /// No stale green badge during failed or repeated inspection.
    fn reset_plan(&mut self) {
        self.plan = None;
        self.failed = false;
        self.clear_consent();
    }

    /// The worker owns immutable request values; only the receiver can publish.
    fn start(&mut self, ctx: &egui::Context, action: Action) {
        let Some(target) = self.target.clone().filter(|s| s.proof.is_some()) else { return };
        if self.busy() || !self.expanded { return; }
        let plan = self.plan.clone();
        match action {
            Action::Prepare { network } if !self.plaintext || network != self.network
                || !plan.as_ref().is_some_and(|p| !p.ready && p.shortfall == 0 && network == (p.network > 0)) => return,
            Action::Browse if !self.display || !plan.as_ref().is_some_and(|p| p.verified) => return,
            Action::Verify if !plan.as_ref().is_some_and(|p| p.ready) => return,
            _ => {}
        }
        self.clear_consent();
        self.failed = false;
        if action != Action::Browse { self.plan = None; }
        let Some(listed) = self.listing.filter(|t| t.elapsed() < REVIEW_LIMIT) else { return };
        let locations = self.locations.clone();
        let valid = Arc::new(AtomicBool::new(true));
        let token = valid.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let started = std::thread::Builder::new().name("rpool-offline-explorer".into()).spawn(move || {
            let reply = worker::run(action, &target, locations, plan, &token, listed + REVIEW_LIMIT).ok();
            let _ = tx.send(reply);
            ctx.request_repaint();
        });
        if started.is_ok() {
            self.job = Some(Job { action, valid, rx });
        } else {
            self.reset_plan();
            self.failed = true;
        }
    }

    /// Safe from the app's background tick too. No child wait or disk access.
    pub(crate) fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let result = match job.rx.try_recv() {
            Ok(value) => value,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        let action = job.action;
        let valid = job.valid.load(Ordering::Acquire);
        self.job = None;
        if !valid { return; }
        match result {
            Some(Reply::Picked(Some(path))) => {
                if action == Action::Workspace { self.locations.workspace = Some(path); }
                else { self.locations.store = Some(path); }
            }
            Some(Reply::Checked(plan)) => self.plan = Some(plan),
            Some(Reply::Picked(None) | Reply::Closed) => {}
            None => { self.reset_plan(); self.failed = true; }
        }
    }

    /// No implied latest version; ready is meaningful only for the reviewed ID.
    fn badge(&self) -> &'static str {
        match &self.plan {
            Some(p) if p.verified => tr("Offline: verified"),
            Some(p) if p.ready => tr("Offline: pinned"),
            Some(_) => tr("Offline: not ready"),
            None => tr("Offline: unchecked"),
        }
    }

    /// Compact review replaces the list rather than letting it scroll out of a
    /// narrow window. Closing drops permissions, but keeps the exact status.
    fn draw(&mut self, ui: &mut egui::Ui, target: &Selection, can_start: bool, expired: bool) {
        theme::card(ui).inner_margin(8).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.strong(match target.state {
                    State::Unknown => tr("Status unknown"),
                    State::Conflict => tr("Version conflict"),
                    State::Pending => tr("Publication pending"),
                    State::Published => tr("Published"),
                });
                ui.label(self.badge());
                if self.busy() { ui.spinner(); }
                if self.expanded {
                    if ui.button(tr("Back to files")).clicked() {
                        self.expanded = false;
                        self.clear_consent();
                    }
                } else if ui.add_enabled(can_start && !expired && !self.busy(), egui::Button::new(tr("Keep offline…"))).clicked() {
                    self.expanded = true;
                }
            });
            ui.add(egui::Label::new(&target.path).truncate());
            if expired {
                theme::hint(ui, tr("This review expired. Refresh the list and check again."));
            } else if !can_start {
                theme::hint(ui, tr("Finish syncing, unmount this pool and refresh. Only confirmed revisions can be pinned."));
            }
        });
        if !self.expanded { return; }
        ui.add_space(theme::SUBSECTION_GAP);
        egui::ScrollArea::vertical().id_salt("offline-review").auto_shrink([false, false]).show(ui, |ui| {
            theme::card(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(&target.path).wrap());
                if target.directory {
                    theme::hint(ui, tr("Includes every subfolder and file, even filtered items."));
                } else if let Some((revision, _)) = target.proof.as_ref().and_then(|p| p.files.get(&target.path)) {
                    egui::CollapsingHeader::new(tr("Published revision ID"))
                        .id_salt("offline-file-revision")
                        .show(ui, |ui| {
                            ui.add(egui::Label::new(egui::RichText::new(revision).monospace()).wrap());
                        });
                }
                theme::hint(ui, tr("Choose a stopped v6 workspace and a private local store. Avoid shared or synced folders."));
                if let Some(job) = &self.job {
                    ui.label(if job.action == Action::Browse { tr("Close the read-only window to finish.") }
                        else { tr("Working on the selected version…") });
                }
                if self.failed {
                    ui.colored_label(theme::error_colors(ui.visuals().dark_mode).1,
                        tr("Could not confirm this version. Check the source, store and free space, then run the check again."));
                }
                ui.add_enabled_ui(!self.busy() && can_start && !expired, |ui| {
                    self.controls(ui);
                });
            });
        });
    }

    /// No free-form drive path, command, ID, or automatic target discovery.
    fn controls(&mut self, ui: &mut egui::Ui) {
        let mut next = None;
        if ui.button(tr("Choose workspace…")).clicked() { next = Some(Action::Workspace); }
        if let Some(path) = &self.locations.workspace { ui.add(egui::Label::new(path.display().to_string()).wrap()); }
        ui.horizontal_wrapped(|ui| {
            if ui.button(tr("Choose existing store…")).clicked() { next = Some(Action::Existing); }
            if ui.button(tr("Choose parent for new RPool-Offline folder…")).clicked() { next = Some(Action::New); }
        });
        if let Some(path) = &self.locations.store { ui.add(egui::Label::new(path.display().to_string()).wrap()); }
        let chosen = self.locations.workspace.as_ref().zip(self.locations.store.as_ref())
            .is_some_and(|(w, s)| !s.starts_with(w) && !w.starts_with(s));
        if ui.add_enabled(chosen, egui::Button::new(tr("Check local availability"))).clicked() { next = Some(Action::Status); }
        if let Some(p) = &self.plan {
            ui.separator();
            ui.strong(tr("Exact snapshot ID"));
            ui.add(egui::Label::new(egui::RichText::new(&p.snapshot).monospace()).wrap());
            ui.label(trf("{n} files · {size} total", &[("n", &p.count), ("size", &format_bytes(p.logical))]));
            if p.ready {
                if ui.button(tr("Verify stored files")).clicked() { next = Some(Action::Verify); }
                if p.verified {
                    ui.checkbox(&mut self.display, tr("Show plaintext names and contents on this screen."));
                    if ui.add_enabled(self.display, egui::Button::new(tr("Browse read-only"))).clicked() { next = Some(Action::Browse); }
                }
            } else {
                ui.label(trf("Missing: {missing} · Extra disk space: {disk} · Network payload: {network}", &[
                    ("missing", &format_bytes(p.missing)), ("disk", &format_bytes(p.budget)), ("network", &format_bytes(p.network))]));
                if p.shortfall > 0 {
                    ui.label(trf("Free at least {size} more, then check again.", &[("size", &format_bytes(p.shortfall))]));
                } else {
                    ui.checkbox(&mut self.plaintext, tr("Store names and contents persistently in plaintext on this disk."));
                    if p.network != 0 {
                        ui.checkbox(&mut self.network, tr("Allow this download once. Actual traffic may be higher."));
                    }
                    let enabled = self.plaintext && (p.network == 0 || self.network);
                    let label = if p.network == 0 { tr("Pin from local data") } else { tr("Download and pin") };
                    if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                        next = Some(Action::Prepare { network: self.network });
                    }
                }
            }
        }
        if let Some(action) = next { self.start(ui.ctx(), action); }
    }
}

/// Guard before collecting results or enabling any action, including an async
/// picker. Revalidate on every displayed frame even if the panel is collapsed.
pub(super) fn show(ui: &mut egui::Ui, form: &mut DriveForm, rclone: &str, active: bool, busy: bool) -> bool {
    let mut panel = std::mem::take(&mut form.offline);
    let token = form.listing_token();
    let current = form.history_actions_ready();
    let free = !form.history.trash_open && form.history.versions.is_none() && form.history.rollback.is_none()
        && form.history.dialog.is_none() && !form.drive_drop.reviewing() && !form.archive_drop.reviewing()
        && !form.new_folder.reviewing() && !form.explorer_move.reviewing() && !form.shared_collections.is_open(&form.pool);
    let selected = form.explorer.single_selection();
    let tree = match form.current() {
        Some(DriveLoad::Ready(tree)) if free && !tree.nodes.is_empty() => Some(tree),
        _ => None,
    };
    let blocking = active || busy || form.folder_checkpoints.busy();
    if !current || tree.is_none() || panel.listing != token
        || panel.target.as_ref().map(|s| s.path.as_str()) != selected
        || (blocking && (panel.expanded || panel.plan.is_some() || panel.busy())) {
        panel.invalidate();
    }
    if let Some(tree) = tree {
        if let Some(path) = selected {
            if panel.target.is_none() {
                panel.listing = token;
                panel.target = Selection::inspect(tree, path, current).map(Arc::new);
            }
            if let Some(target) = panel.target.clone() {
                let bound = target.proof.as_ref().is_some_and(|p| p.pool == form.pool && p.rclone == rclone);
                if !bound && (panel.expanded || panel.plan.is_some() || panel.busy()) { panel.invalidate(); }
                let expired = token.is_none_or(|t| t.elapsed() >= REVIEW_LIMIT);
                panel.poll();
                if expired && !panel.busy() { panel.reset_plan(); }
                panel.draw(ui, &target, current && bound && !blocking, expired);
            }
        } else {
            theme::hint(ui, tr("Select one file or folder to check publication and offline availability."));
        }
    }
    if panel.target.is_none() { panel.poll(); }
    if panel.busy() { ui.ctx().request_repaint_after(Duration::from_millis(200)); }
    let expanded = panel.expanded;
    form.offline = panel;
    expanded
}
