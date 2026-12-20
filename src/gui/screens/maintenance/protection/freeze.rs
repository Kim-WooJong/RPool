//! Dev-only, human-approved frozen copy of one local restic repository (macOS
//! and Linux, builds with the scheduler feature).
//!
//! Off by default and session-only: nothing is queried or written until the card
//! is enabled and a button is clicked. The user chooses the exact schedule slot,
//! the live repository, one full restic snapshot ID and a NEW destination. Only
//! a successful read-only preview shows the counts and the scope of the copy,
//! which is the WHOLE encrypted repository (every snapshot, earlier ones and the
//! encrypted keys included), and only that preview's one-shot approval, after a
//! deliberate acknowledgement and a separate button, can start the single write:
//! protection schedule --repo LIVE freeze-preview --expect-slot SLOT --snapshot ID --to NEW
//! protection schedule --repo LIVE freeze --expect-slot SLOT --snapshot ID --to NEW --confirm APPROVAL
//!
//! Each command is one bounded child (no shell) started through the shared
//! runner on a worker thread, so no file access happens on the UI thread. The
//! copy is created as NEW/rpool-frozen-repo-v1. Nothing is sent to a remote, the
//! live repository is not modified and no schedule is created. Paths, IDs and
//! the approval are never logged or stored, and the command's own messages are
//! never shown.
//!
//! A preview is read-only and may be cancelled. A dispatched freeze is never
//! cancelled or retried: leaving the screen or changing the selection only
//! detaches its result from the screen (a content-free note remains), and any
//! failure to observe its end is reported as unconfirmed, not as "not written".
//! Any change of input, pool or environment, or leaving, drops the approval.

mod flow;
#[cfg(test)]
mod tests;

use super::{field, running_status, theme, tr, warn_text, Env, Job};
use crate::gui::i18n::trf;
use eframe::egui;
use flow::{
    classify, parse, parse_frozen, Effect, Flow, Inputs, Kind, Phase, Previous, Reply, Summary,
    LEAF,
};

/// A running child and what it is for. Dropping a Job stops its child, so a
/// freeze job is never dropped before it has been collected.
struct Running {
    kind: Kind,
    job: Job<Reply>,
}

/// Session-only card. Default is hidden, empty and starts nothing.
#[derive(Default)]
pub(super) struct Card {
    /// Explicit opt-in, initially off.
    enabled: bool,
    inputs: Inputs,
    flow: Flow,
    job: Option<Running>,
    /// Pool name and panel fingerprint the approval was given under.
    context: (String, String),
}

impl Card {
    /// Collects a finished child without blocking, also while another page is
    /// open. True while one still runs.
    pub(super) fn poll(&mut self) -> bool {
        if let Some(done) = self.job.as_ref().and_then(|running| running.job.poll()) {
            if let Some(running) = self.job.take() {
                match running.kind {
                    Kind::Preview => self.flow.preview_done(done.result.ok()),
                    Kind::Freeze => self.flow.freeze_done(classify(done.result)),
                }
            }
        }
        self.busy()
    }

    /// Whether the application must keep collecting the child.
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Leaving drops the approval and the shown counts; a preview is cancelled,
    /// a dispatched freeze keeps running and is collected by the app.
    pub(super) fn leave(&mut self) {
        self.invalidate();
    }

    /// Pool switch or changed context: same effect as leaving.
    pub(super) fn invalidate(&mut self) {
        let effect = self.flow.invalidate();
        self.apply(effect);
    }

    /// Only a read-only preview is ever cancelled.
    fn apply(&self, effect: Effect) {
        if effect == Effect::CancelPreview {
            if let Some(running) = self.job.as_ref().filter(|r| r.kind == Kind::Preview) {
                running.job.cancel();
            }
        }
    }

    /// Draws the card. blocked is true while any other task or query runs.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, env: &Env, pool: &str, blocked: bool) {
        if self.context.0 != pool || self.context.1 != env.fingerprint {
            self.context = (pool.to_owned(), env.fingerprint.clone());
            self.invalidate();
        }
        theme::card_section(
            ui,
            tr("Frozen repository copy"),
            Some(tr("Development builds only. Off by default. Nothing runs until you click, and each step needs your own approval.")),
            |_| {},
            |ui| self.body(ui, env.rclone, blocked),
        );
    }

    fn body(&mut self, ui: &mut egui::Ui, rclone: &str, blocked: bool) {
        if let Some(previous) = self.flow.previous() {
            warn_text(
                ui,
                match previous {
                    Previous::Frozen => tr("An earlier frozen copy finished for a selection you changed or left. No details are shown."),
                    Previous::Unconfirmed => tr("An earlier freeze for a selection you changed or left has an unconfirmed outcome. Inspect that destination yourself before doing anything else. No details are shown."),
                },
            );
            if ui.small_button(tr("Clear")).clicked() {
                self.flow.clear_previous();
            }
            return;
        }
        let busy = self.busy();
        if ui
            .add_enabled(
                !busy,
                egui::Checkbox::new(&mut self.enabled, tr("Show frozen copy tools")),
            )
            .changed()
            && !self.enabled
        {
            self.invalidate();
            self.inputs = Inputs::default();
        }
        if !self.enabled {
            return;
        }
        warn_text(
            ui,
            tr("A frozen copy duplicates an entire encrypted restic repository into a new folder. It sends nothing anywhere, does not change the live repository and creates no schedule."),
        );
        ui.add_enabled_ui(!busy, |ui| {
            field(
                ui,
                tr("Live repository folder"),
                &mut self.inputs.repo,
                tr("Absolute path, spelled exactly as enrolled for the schedule"),
            );
            field(
                ui,
                tr("Schedule slot"),
                &mut self.inputs.slot,
                tr("Slot number from the schedule status, digits only"),
            );
            field(
                ui,
                tr("Snapshot to freeze"),
                &mut self.inputs.snapshot,
                tr("Full 64-character restic snapshot ID in lowercase"),
            );
            field(
                ui,
                tr("New destination folder"),
                &mut self.inputs.to,
                tr("Absolute path that does not exist yet"),
            );
        });
        theme::hint(
            ui,
            tr("Entries stay in memory for this session only. Changing them or leaving this screen discards the preview and its approval."),
        );

        let selection = self.inputs.selection();
        let effect = self.flow.sync(selection.as_ref());
        self.apply(effect);

        if let Some(selection) = &selection {
            ui.label(trf(
                "The copy will be created at: {path}",
                &[("path", &selection.target())],
            ));
            if let Some(time) = flow::utc(selection.slot) {
                theme::hint(ui, &trf("Slot time: {time}", &[("time", &time)]));
            }
            ui.small(trf(
                "The folder {name} is created inside the new destination.",
                &[("name", &LEAF)],
            ));
        } else if self.inputs.any() {
            warn_text(
                ui,
                tr("Check the entries: absolute paths without trailing slashes, a numeric slot, a full lowercase snapshot ID, and a destination that is separate from the live repository."),
            );
        }

        let mut preview = false;
        let mut cancel = false;
        let mut dismiss = false;
        ui.horizontal_wrapped(|ui| {
            let enabled =
                !blocked && self.job.is_none() && selection.is_some() && self.flow.can_preview();
            preview = ui
                .add_enabled(enabled, egui::Button::new(tr("Preview frozen copy")))
                .clicked();
            if let Some(running) = &self.job {
                if running.kind == Kind::Preview && matches!(self.flow.phase(), Phase::Previewing) {
                    running_status(ui, Some(running.job.elapsed()), &mut cancel);
                }
            }
        });
        if blocked && !busy {
            theme::hint(
                ui,
                tr("Another task or query is running. Wait for it to finish before previewing or creating a copy."),
            );
        }
        if self.job.is_some()
            && !matches!(self.flow.phase(), Phase::Previewing | Phase::Freezing(_))
        {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.small(tr("Stopping the preview…"));
            });
        }

        let mut set_consent: Option<bool> = None;
        let mut freeze = false;
        match self.flow.phase() {
            Phase::Idle | Phase::Previewing => {}
            Phase::PreviewFailed => {
                ui.separator();
                warn_text(
                    ui,
                    tr("The preview could not be completed, so nothing was created. The command's own message is not shown."),
                );
                theme::hint(
                    ui,
                    tr("Check the destination's free space. On macOS, the destination and the protected temporary folder must be on the same volume."),
                );
                dismiss = ui.small_button(tr("Clear")).clicked();
            }
            Phase::Ready(ready) => {
                ui.separator();
                ui.label(egui::RichText::new(tr("Preview result")).strong());
                show_summary(ui, &ready.summary);
                show_space(ui, ready.summary.bytes);
                warn_text(
                    ui,
                    &trf(
                        "Scope: the whole encrypted repository, all {n} snapshots including earlier ones and its encrypted keys, not only the snapshot you selected.",
                        &[("n", &ready.summary.snapshots)],
                    ),
                );
                theme::hint(
                    ui,
                    tr("Anyone holding the copy and the repository password can read every snapshot in it. Keep it as private as the original."),
                );
                theme::hint(
                    ui,
                    tr("Not verified: remote storage was not checked and no restore was tested. This button sends nothing to a remote."),
                );
                let mut acknowledged = self.flow.consent();
                if ui
                    .checkbox(
                        &mut acknowledged,
                        tr("I reviewed this preview and approve one frozen copy of the entire repository in the new folder shown above."),
                    )
                    .changed()
                {
                    set_consent = Some(acknowledged);
                }
                freeze = ui
                    .add_enabled(
                        acknowledged && !blocked && self.job.is_none(),
                        egui::Button::new(tr("Create frozen copy")),
                    )
                    .clicked();
            }
            Phase::Freezing(_) => {
                ui.separator();
                let secs = self
                    .job
                    .as_ref()
                    .map_or(0, |running| running.job.elapsed().as_secs());
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    ui.label(trf("Creating the frozen copy… {secs}s", &[("secs", &secs)]));
                });
                theme::hint(
                    ui,
                    tr("Once started this cannot be cancelled or retried from here. Keep the application open until it ends."),
                );
                if self.flow.stale() {
                    warn_text(
                        ui,
                        tr("This copy was started for a selection you changed or left. Its result will not be shown here."),
                    );
                }
            }
            Phase::Frozen(summary) => {
                ui.separator();
                ui.label(egui::RichText::new(tr("Frozen copy created")).strong());
                show_summary(ui, summary);
                theme::hint(
                    ui,
                    tr("The copy is not verified remotely and has not been restore-tested. Nothing was sent anywhere."),
                );
                dismiss = ui.small_button(tr("Clear")).clicked();
            }
            Phase::Unconfirmed => {
                ui.separator();
                warn_text(
                    ui,
                    tr("The outcome is unconfirmed. The destination may be missing, partial or complete. Inspect it yourself and do not retry blindly: this approval cannot be reused. Choose a new destination and preview again."),
                );
                dismiss = ui.small_button(tr("Clear")).clicked();
            }
            Phase::NotStarted => {
                ui.separator();
                warn_text(
                    ui,
                    tr("The command could not be started, so nothing was created. Preview again to continue."),
                );
                dismiss = ui.small_button(tr("Clear")).clicked();
            }
        }

        if cancel {
            let effect = self.flow.invalidate();
            self.apply(effect);
        }
        if dismiss {
            self.flow.dismiss();
        }
        if let Some(on) = set_consent {
            self.flow.set_consent(on);
        }
        if preview && !blocked && self.job.is_none() {
            if let Some(selection) = selection.clone() {
                if self.flow.begin_preview(selection.clone()) {
                    let slot = selection.slot;
                    self.job = Some(Running {
                        kind: Kind::Preview,
                        job: Job::spawn(
                            rclone.to_owned(),
                            selection.spec(Kind::Preview, None),
                            move |bytes| parse(bytes, Kind::Preview, slot),
                        ),
                    });
                    ui.ctx().request_repaint();
                }
            }
        }
        if freeze && !blocked && self.job.is_none() {
            if let Some((selection, expected, approval)) =
                self.flow.begin_freeze(selection.as_ref())
            {
                self.job = Some(Running {
                    kind: Kind::Freeze,
                    job: Job::spawn(
                        rclone.to_owned(),
                        selection.spec(Kind::Freeze, Some(&approval)),
                        // The write must report exactly what was previewed.
                        move |bytes| parse_frozen(bytes, expected),
                    ),
                });
                ui.ctx().request_repaint();
            }
        }
    }
}

/// Minimum local space for the copy: whole bytes plus the shared margin.
/// Block allowance per entry is unknown here and not included.
fn show_space(ui: &mut egui::Ui, bytes: u64) {
    match bytes
        .checked_add(crate::backup::transfer::space::margin(bytes))
    {
        Some(need) => ui.label(trf(
            "Minimum local space estimate: {size} ({bytes} bytes), the copy size plus a safety margin. The per-entry block allowance is not included, so more may be needed.",
            &[
                ("size", &crate::presentation::format_bytes(need)),
                ("bytes", &need),
            ],
        )),
        None => ui.label(tr(
            "The minimum local space estimate is unavailable because the size is too large to calculate.",
        )),
    };
    theme::hint(
        ui,
        tr("This space is not reserved. It is rechecked when the copy starts, so the copy can still fail if free space runs short. Nothing is cleaned up automatically."),
    );
}

/// The counts reported by the command, nothing else.
fn show_summary(ui: &mut egui::Ui, summary: &Summary) {
    ui.label(trf("Copy slot: {slot}", &[("slot", &summary.slot)]));
    ui.label(trf("Files in the copy: {n}", &[("n", &summary.files)]));
    ui.label(trf(
        "Snapshots in the copy: {n}",
        &[("n", &summary.snapshots)],
    ));
    ui.label(trf(
        "Size of the copy: {size} ({bytes} bytes)",
        &[
            ("size", &crate::presentation::format_bytes(summary.bytes)),
            ("bytes", &summary.bytes),
        ],
    ));
}
