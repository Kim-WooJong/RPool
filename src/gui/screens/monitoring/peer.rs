//! Manual per-device metadata receipt (Monitoring page, optional card).
//!
//! Two PCs compare what they each see of one logical folder of a pool, by hand:
//! each PC has its own key; the issuer creates a signed offer, the other PC
//! answers it with a signed receipt, and the issuer checks that receipt against
//! its own original offer. Offer and receipt are opaque text that the user
//! copies by clicking and carries to the other PC without this program.
//! Nothing is sent, no device is trusted automatically, the private key file is
//! never shared, only folder metadata (not file contents) is compared and no
//! atomic switch-over happens.
//!
//! Off by default and session-only. Keeping with the rest of the screen:
//! - Every operation runs on one background thread (`worker`); the UI thread
//!   does no file access. A started operation is never cancelled or retried.
//! - Creating a key and signing need a separate, explicit confirmation that is
//!   bound to the exact request shown; any edit, tab change, change of the
//!   running mounts or leaving the screen drops it.
//! - A result is shown only while the entries still produce the same request;
//!   a result that arrives for dropped context is discarded unseen.
//! - Entries, offers, receipts, paths and keys are never logged, saved or
//!   formatted with `Debug`; they are wiped when the card is closed or the
//!   screen is left. Errors of the operation are never shown, only a category.
mod inputs;
#[cfg(test)]
mod tests;
mod view;
mod worker;

use crate::gui::i18n::tr;
use crate::gui::theme;
use crate::peer::{Action, Request, ResultView};
use eframe::egui;
use inputs::{Inputs, Tool};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::time::Duration;
use zeroize::Zeroize;

/// Ids of the text boxes, so their editor state can be wiped.
const EDITORS: [&str; 10] = [
    "key_file",
    "workspace",
    "pool",
    "folder",
    "absent",
    "peer_key",
    "offer",
    "receipt",
    "result_key",
    "result_text",
];

fn editor_id(name: &str) -> egui::Id {
    egui::Id::new(("rpool-peer-editor", name))
}

/// What the card says when an operation did not produce a result. Content-free.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Note {
    /// No thread could be started; nothing ran.
    NotStarted,
    /// Refused or failed.
    Failed(Action),
    /// Ended without a report; outcome unknown.
    Lost(Action),
    /// Finished for entries that were changed or left; result discarded.
    Detached(Action),
}

struct Running {
    job: worker::Job,
    request: Request,
    /// Context changed or screen left while it runs: its result is dropped.
    stale: bool,
}

struct Shown {
    request: Request,
    result: ResultView,
}

impl Drop for Shown {
    fn drop(&mut self) {
        wipe_request(&mut self.request);
        self.result.public_key.zeroize();
        if let Some(message) = self.result.message.as_mut() {
            message.zeroize();
        }
    }
}

/// An offer created in this session, for filling the verify tab.
struct Issued {
    request: Request,
    offer: String,
}

impl Drop for Issued {
    fn drop(&mut self) {
        wipe_request(&mut self.request);
        self.offer.zeroize();
    }
}

fn wipe_request(request: &mut Request) {
    request.pool.zeroize();
    request.folder.zeroize();
    request.peer_key.zeroize();
    request.offer.zeroize();
    request.receipt.zeroize();
    if let Some(absent) = request.absent.as_mut() {
        absent.zeroize();
    }
}

/// Session state of the card, in `MonitoringState::peer`. Default: closed and empty.
#[derive(Default)]
pub(crate) struct PeerState {
    /// Explicit opt-in; the card is collapsed until it is switched on.
    enabled: bool,
    tool: Tool,
    inputs: Inputs,
    /// Confirmation for exactly this request; `None` once anything differs.
    armed: Option<Request>,
    job: Option<Running>,
    shown: Option<Shown>,
    issued: Option<Issued>,
    note: Option<Note>,
    /// egui pass in which the card was last drawn; passes without a draw mean
    /// the screen was left (several `tick`s per pass are harmless).
    drawn_pass: u64,
    /// Fingerprint of the running mounts the entries were made under.
    context: Option<u64>,
    ctx: Option<egui::Context>,
}

impl PeerState {
    /// Called by `MonitoringState::poll` (also while another page is open,
    /// and possibly more than once per frame): collects a finished operation
    /// and wipes everything once whole passes went by without drawing the card.
    pub(crate) fn tick(&mut self) {
        self.collect();
        let pass = self.ctx.as_ref().map(|ctx| ctx.cumulative_pass_nr());
        self.leave_if_away(pass);
    }

    fn leave_if_away(&mut self, pass: Option<u64>) {
        let away = pass.is_some_and(|pass| pass > self.drawn_pass.saturating_add(1));
        if away && self.holds_content() {
            self.leave();
        }
    }

    /// Closes the card and wipes entries and results. A running operation is
    /// not stopped; its result is discarded when it ends.
    pub(crate) fn leave(&mut self) {
        self.invalidate();
        self.inputs.clear();
        self.issued = None;
        self.enabled = false;
        self.tool = Tool::default();
        if !matches!(self.note, Some(Note::Detached(_))) {
            self.note = None;
        }
        if let Some(ctx) = &self.ctx {
            for name in EDITORS {
                let id = editor_id(name);
                if let Some(mut state) = egui::TextEdit::load_state(ctx, id) {
                    state.clear_undoer();
                    state.store(ctx, id);
                }
            }
        }
    }

    /// Drops the confirmation and the shown result, and detaches a running
    /// operation from the screen.
    fn invalidate(&mut self) {
        self.armed = None;
        self.shown = None;
        if let Some(running) = self.job.as_mut() {
            running.stale = true;
        }
    }

    fn holds_content(&self) -> bool {
        self.enabled
            || self.inputs.any()
            || self.armed.is_some()
            || self.shown.is_some()
            || self.issued.is_some()
    }

    fn collect(&mut self) {
        let Some(outcome) = self.job.as_ref().and_then(|running| running.job.poll()) else {
            return;
        };
        let Some(running) = self.job.take() else {
            return;
        };
        let action = running.request.action;
        if running.stale {
            // The outcome is dropped unread; only a content-free note remains.
            self.note = Some(Note::Detached(action));
            return;
        }
        match outcome {
            worker::Outcome::Done(view) => {
                if action == Action::Offer {
                    if let Some(offer) = view.message.clone() {
                        self.issued = Some(Issued {
                            request: running.request.clone(),
                            offer,
                        });
                    }
                }
                self.shown = Some(Shown {
                    request: running.request,
                    result: *view,
                });
            }
            worker::Outcome::Failed => self.note = Some(Note::Failed(action)),
            worker::Outcome::Lost => self.note = Some(Note::Lost(action)),
        }
    }

    /// Mounts started or stopped: anything bound to the old situation is dropped.
    fn sync_context(&mut self, workspaces: &[&str]) {
        let mut sorted = workspaces.to_vec();
        sorted.sort_unstable();
        let mut hasher = DefaultHasher::new();
        sorted.hash(&mut hasher);
        let now = hasher.finish();
        if self.context.is_some_and(|before| before != now) {
            self.invalidate();
        }
        self.context = Some(now);
    }

    /// The confirmation survives only while the entries still produce the
    /// very same request.
    fn sync_armed(&mut self, ready: Option<&Request>) {
        if self.armed.as_ref() != ready {
            self.armed = None;
        }
    }

    /// A result stays only while the entries still produce its request.
    fn sync_shown(&mut self) {
        let keep = match &self.shown {
            Some(shown) => inputs::request(&self.inputs, shown.request.action)
                .is_ok_and(|current| current == shown.request),
            None => true,
        };
        if !keep {
            self.shown = None;
        }
    }

    fn switch(&mut self, tool: Tool) {
        self.armed = None;
        self.shown = None;
        self.note = None;
        self.tool = tool;
    }

    fn dispatch(&mut self, request: Request, ctx: &egui::Context) {
        self.armed = None;
        self.shown = None;
        self.note = None;
        match worker::spawn(request.clone(), Some(ctx.clone())) {
            Some(job) => {
                self.job = Some(Running {
                    job,
                    request,
                    stale: false,
                });
            }
            None => {
                let mut request = request;
                wipe_request(&mut request);
                self.note = Some(Note::NotStarted);
            }
        }
    }

    /// Fills the verify tab with the entries of the offer created in this session.
    fn restore_issued(&mut self) {
        let Some(issued) = &self.issued else {
            return;
        };
        let request = &issued.request;
        self.inputs.key_file = request.key_file.display().to_string();
        self.inputs.workspace = request.workspace.display().to_string();
        self.inputs.pool = request.pool.clone();
        self.inputs.folder = request.folder.clone();
        self.inputs.absent = request.absent.clone().unwrap_or_default();
        self.inputs.peer_key = request.peer_key.clone();
        self.inputs.offer = issued.offer.clone();
        self.inputs.receipt.zeroize();
        self.armed = None;
        self.shown = None;
    }

    fn body(&mut self, ui: &mut egui::Ui, workspaces: &[&str]) {
        let busy = self.job.is_some();
        let mut on = self.enabled;
        let toggled = ui
            .add_enabled(
                !busy,
                egui::Checkbox::new(&mut on, tr("Show manual device receipt tools")),
            )
            .changed();
        if toggled {
            if on {
                self.enabled = true;
            } else {
                self.leave();
            }
        }
        if !self.enabled {
            if let Some(note) = self.note {
                if view::note(ui, note) {
                    self.note = None;
                }
            }
            return;
        }
        view::intro(ui);

        let mut tool = self.tool;
        ui.add_enabled_ui(!busy, |ui| {
            theme::tabs(
                ui,
                &mut tool,
                &[
                    (Tool::Key, tr("Device key")),
                    (Tool::Offer, tr("Create offer")),
                    (Tool::Acknowledge, tr("Acknowledge offer")),
                    (Tool::Verify, tr("Verify receipt")),
                ],
            );
        });
        if tool != self.tool {
            self.switch(tool);
        }
        let tool = self.tool;
        view::purpose(ui, tool);
        if tool == Tool::Verify
            && self.issued.is_some()
            && ui
                .add_enabled(!busy, egui::Button::new(tr("Fill in my offer from this session")))
                .clicked()
        {
            self.restore_issued();
        }
        {
            let inputs = &mut self.inputs;
            ui.add_enabled_ui(!busy, |ui| view::fields(ui, tool, inputs));
        }

        // Everything below works on the entries as they are after this frame's edits.
        let action = tool.action();
        let built = inputs::request(&self.inputs, action);
        let blocked = tool != Tool::Key
            && built.as_ref().is_ok_and(|request| {
                workspaces
                    .iter()
                    .any(|running| Path::new(running) == request.workspace.as_path())
            });
        let ready = built.as_ref().ok().filter(|_| !blocked);
        self.sync_armed(ready);
        self.sync_shown();
        if let (Err(problem), true) = (&built, self.inputs.any()) {
            view::problem(ui, *problem);
        }
        if blocked {
            view::warn(
                ui,
                tr("A running mount uses this workspace. Stop it first, then try again."),
            );
        }

        if tool == Tool::Key {
            let public = inputs::request(&self.inputs, Action::Public);
            if ui
                .add_enabled(
                    public.is_ok() && !busy,
                    egui::Button::new(tr("Show public key")),
                )
                .clicked()
            {
                if let Ok(request) = public {
                    self.dispatch(request, ui.ctx());
                    return;
                }
            }
            ui.separator();
        }
        if let Some(request) = ready {
            view::operation(ui, request);
        }
        let can = ready.is_some() && !busy;
        let mut go = false;
        if inputs::needs_confirmation(action) {
            let mut armed = self.armed.is_some();
            if ui
                .add_enabled(can, egui::Checkbox::new(&mut armed, view::consent(tool)))
                .changed()
            {
                self.armed = if armed { ready.cloned() } else { None };
            }
            go = theme::primary_button(ui, can && self.armed.is_some(), view::button(tool))
                .clicked();
        } else if theme::primary_button(ui, can, view::button(tool)).clicked() {
            go = true;
        }
        if go {
            let confirmed = !inputs::needs_confirmation(action) || self.armed.as_ref() == ready;
            if let (Some(request), true) = (ready, confirmed) {
                self.dispatch(request.clone(), ui.ctx());
            }
        }

        if let Some(running) = &self.job {
            view::running(ui, running.job.elapsed(), running.stale);
        }
        if let Some(note) = self.note {
            if view::note(ui, note) {
                self.note = None;
            }
        }
        let dismiss = match &self.shown {
            Some(shown) => view::result(ui, &shown.request, &shown.result),
            None => false,
        };
        if dismiss {
            self.shown = None;
        }
    }
}

/// Draws the card. `workspaces` are those of the running mounts: a mounted
/// workspace is not a stopped one.
pub(super) fn show(ui: &mut egui::Ui, peer: &mut PeerState, workspaces: &[&str]) {
    peer.drawn_pass = ui.ctx().cumulative_pass_nr();
    peer.ctx = Some(ui.ctx().clone());
    peer.sync_context(workspaces);
    theme::card_section(
        ui,
        tr("Device metadata receipt (manual)"),
        Some(tr(
            "Optional. Off by default. Nothing runs until you click, and every step is local and manual.",
        )),
        |_| {},
        |ui| peer.body(ui, workspaces),
    );
    if peer.holds_content() || peer.job.is_some() {
        // A frame after leaving lets `tick` wipe the card even if the app is idle.
        ui.ctx().request_repaint_after(Duration::from_millis(750));
    }
}
