//! Human-only guide for a possibly interrupted backup or a missing original PC
//! (macOS and Linux, builds with the readiness feature).
//!
//! Off by default and session-only. Three steps, each by an explicit click:
//! 1. Choose what you know: one local read-only check of a repository
//!    (protection readiness incident --repo=PATH [--count-snapshots]), or
//!    "the original PC is not available", which runs nothing.
//! 2. Plain preservation and recovery actions for exactly that evidence.
//! 3. A local checklist and a link to the clean recovery record check.
//!
//! The check is one bounded child (time limit, output ceiling, cancel) started
//! through the shared protection runner on a worker thread, so no file access
//! happens on the UI thread. Only the product's strict reply reader is trusted;
//! anything else is shown as unreadable, which is never read as safe. There is
//! no writer, clipboard, remote check, watcher or automatic retry, and the
//! command's own messages never reach the screen.
//!
//! The checklist is a memory aid, not consent: it unlocks and approves
//! nothing. The link only asks the caller to open the recovery record check;
//! the repository path and IDs are not carried over and no approval is shared.
//! Any edit, change of choice, cancel, start-over or leaving cancels a running
//! child and discards the result and the ticks, so a late reply can never
//! describe different inputs.

mod flow;
mod plan;
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod tests;
mod view;

use super::runner::Failure;
use super::{field, running_status, theme, tr, warn_text, Job};
use crate::gui::i18n::trf;
use crate::gui::widgets::{status_badge, StatusTone};
use eframe::egui;
use flow::{Choice, Evidence, Facts, Flow, Selection, Step, BAD_REPLY};

/// Number of screens, for "Step n of 3".
const STEPS: u32 = 3;

/// Session-only card. Default is hidden, empty and starts nothing.
#[derive(Default)]
pub(super) struct Card {
    /// Explicit opt-in, initially off.
    enabled: bool,
    /// Repository entry of the local check.
    repo: String,
    /// Whether to count snapshot objects.
    count: bool,
    /// Choice, evidence, step and ticks.
    flow: Flow,
    /// Binding of the pending or displayed outcome; None once invalidated.
    selection: Option<Selection>,
    /// Held until the child is reaped, also while it is being cancelled.
    job: Option<Job<Facts>>,
}

impl Card {
    /// Whether the application must keep collecting the child.
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Collects a finished child without blocking, even while hidden. True
    /// while one is still running.
    pub(super) fn poll(&mut self) -> bool {
        if let Some(done) = self.job.as_ref().and_then(Job::poll) {
            self.job = None;
            // A cancelled child says nothing about the repository.
            if !matches!(done.result, Err(Failure::Cancelled)) {
                self.accept(done.result.ok());
            }
        }
        self.busy()
    }

    /// Cancels a running check and drops the result, the checklist and the
    /// choice. Entries stay in memory.
    pub(super) fn leave(&mut self) {
        self.invalidate();
        self.flow.clear();
    }

    /// Cancels the running check and drops evidence and ticks; keeps the
    /// choice so the form stays while the user edits.
    fn invalidate(&mut self) {
        if let Some(job) = &self.job {
            job.cancel();
        }
        self.selection = None;
        self.flow.invalidate();
    }

    /// Takes a finished check (None: failed or untrustworthy) only if its
    /// selection is still the bound one and still what is typed.
    fn accept(&mut self, facts: Option<Facts>) {
        let Some(bound) = &self.selection else {
            return;
        };
        if self.flow.choice() != Some(Choice::Local) || self.current().as_ref() != Some(bound) {
            self.invalidate();
            return;
        }
        self.flow
            .record(facts.map_or(Evidence::Unreadable, Evidence::Record));
    }

    /// The selection the entries describe, None when not valid.
    fn current(&self) -> Option<Selection> {
        Selection::of(&self.repo, self.count)
    }

    /// Starts one bounded child for exactly this selection.
    fn start(&mut self, rclone: &str, selection: Selection) {
        let expected = selection.clone();
        let spec = selection.spec();
        self.selection = Some(selection);
        self.job = Some(Job::spawn(rclone.to_owned(), spec, move |bytes| {
            flow::read(bytes, &expected).ok_or(BAD_REPLY)
        }));
    }

    /// Draws the card. blocked is true while another task or query runs.
    /// Returns true only on the click that asks to open the clean recovery
    /// record check; the card has then been reset.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, rclone: &str, blocked: bool) -> bool {
        let mut open = false;
        theme::card_section(
            ui,
            tr("Interrupted backup or missing original PC"),
            Some(tr("A guide for you to follow. Off by default. Nothing runs until you click, and nothing is written, retried, unlocked or sent.")),
            |_| {},
            |ui| open = self.body(ui, rclone, blocked),
        );
        open
    }

    /// The enabled switch and the current step.
    fn body(&mut self, ui: &mut egui::Ui, rclone: &str, blocked: bool) -> bool {
        ui.checkbox(&mut self.enabled, tr("Show the interrupted backup guide"));
        if !self.enabled {
            self.leave();
            return false;
        }
        let step = self.flow.step();
        ui.horizontal_wrapped(|ui| {
            status_badge(
                ui,
                &trf(
                    "Step {n} of {total}",
                    &[("n", &step.number()), ("total", &STEPS)],
                ),
                StatusTone::Info,
            );
            ui.strong(match step {
                Step::Choose => tr("Choose what you know"),
                Step::Actions => tr("What to do now"),
                Step::Checklist => tr("Your checklist"),
            });
        });
        theme::hint(
            ui,
            tr("Entries and results stay in memory for this session only. Changing an entry, starting over or leaving this screen discards the result and the checklist."),
        );
        match step {
            Step::Choose => {
                self.choose_step(ui, rclone, blocked);
                false
            }
            Step::Actions => {
                self.actions_step(ui);
                false
            }
            Step::Checklist => self.checklist_step(ui, blocked),
        }
    }

    /// Step 1: an explicit choice, and for the local check its form.
    fn choose_step(&mut self, ui: &mut egui::Ui, rclone: &str, blocked: bool) {
        let choice = self.flow.choice();
        let mut picked = None;
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(choice == Some(Choice::Local), tr("Check a local repository"))
                .clicked()
            {
                picked = Some(Choice::Local);
            }
            if ui
                .selectable_label(
                    choice == Some(Choice::Unavailable),
                    tr("The original PC is not available"),
                )
                .clicked()
            {
                picked = Some(Choice::Unavailable);
            }
        });
        if let Some(picked) = picked.filter(|picked| Some(*picked) != choice) {
            self.invalidate();
            self.flow.choose(picked);
        }
        match self.flow.choice() {
            None => theme::hint(ui, tr("Choose one. Nothing runs until you click.")),
            Some(Choice::Unavailable) => theme::hint(
                ui,
                tr("Nothing is run. You get guidance for a PC you cannot consult."),
            ),
            Some(Choice::Local) => self.local_form(ui, rclone, blocked),
        }
        if self.flow.can_continue() && ui.button(tr("Next")).clicked() {
            self.flow.next();
        }
    }

    /// The read-only local check: entries, the one button, progress, outcome.
    fn local_form(&mut self, ui: &mut egui::Ui, rclone: &str, blocked: bool) {
        theme::hint(
            ui,
            tr("One read-only local check of the schedule record and locks. It starts no backup and changes nothing."),
        );
        field(
            ui,
            tr("Repository folder"),
            &mut self.repo,
            tr("Absolute path of the local repository to inspect"),
        );
        ui.checkbox(&mut self.count, tr("Also count snapshot objects"));
        theme::hint(
            ui,
            tr("The count is of unverified objects, not successful saves. It reads more and may take longer."),
        );
        let current = self.current();
        if self.selection.is_some() && self.selection != current {
            self.invalidate();
        }
        let enabled = !blocked && !self.busy() && current.is_some();
        if ui
            .add_enabled(enabled, egui::Button::new(tr("Run read-only check")))
            .clicked()
        {
            if let Some(selection) = current {
                self.flow.invalidate();
                self.start(rclone, selection);
                ui.ctx().request_repaint();
            }
        } else if !self.busy() && current.is_none() && !self.repo.is_empty() {
            warn_text(
                ui,
                tr("Check the entries: paths must be absolute and the other values exact, without spaces."),
            );
        }
        let cancelling = self.job.is_some() && self.selection.is_none();
        let mut cancel = false;
        if let Some(job) = &self.job {
            if cancelling {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.small(tr("Stopping the check…"));
                });
            } else {
                ui.horizontal(|ui| running_status(ui, Some(job.elapsed()), &mut cancel));
            }
        }
        if cancel {
            self.invalidate();
        }
        match self.flow.evidence() {
            Some(Evidence::Record(_)) => {
                ui.label(tr("Record read. The details are on the next step."));
            }
            Some(_) => warn_text(
                ui,
                tr("No trustworthy record was read. The command's own message is not shown. Unreadable is not safe: treat the state as unknown."),
            ),
            None => {}
        }
    }

    /// Step 2: the facts and the actions for exactly this evidence.
    fn actions_step(&mut self, ui: &mut egui::Ui) {
        let Some(evidence) = self.flow.evidence().cloned() else {
            self.flow.back();
            return;
        };
        let (label, tone) = view::headline_label(plan::headline(&evidence));
        status_badge(ui, label, tone);
        if let Evidence::Record(facts) = &evidence {
            view::show_facts(ui, facts);
        }
        ui.separator();
        for note in plan::notes(&evidence) {
            let line = format!("• {}", view::note_text(note));
            if note.urgent() {
                warn_text(ui, &line);
            } else {
                ui.label(line);
            }
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button(tr("Back")).clicked() {
                self.flow.back();
            }
            if ui.button(tr("Next")).clicked() {
                self.flow.next();
            }
            if ui.small_button(tr("Start over")).clicked() {
                self.leave();
            }
        });
    }

    /// Step 3: local reminders and the user-click link. True on that click.
    fn checklist_step(&mut self, ui: &mut egui::Ui, blocked: bool) -> bool {
        let Some(evidence) = self.flow.evidence().cloned() else {
            self.flow.back();
            return false;
        };
        let list = plan::checks(&evidence);
        theme::hint(
            ui,
            tr("Your own reminders. They are not saved, approve nothing and run nothing."),
        );
        for check in &list {
            let mut on = self.flow.marked(*check);
            if ui.checkbox(&mut on, view::check_text(*check)).changed() {
                self.flow.set_mark(*check, on);
            }
        }
        ui.small(trf(
            "{done} of {total} ticked",
            &[("done", &self.flow.ticked(&list)), ("total", &list.len())],
        ));
        ui.separator();
        theme::hint(
            ui,
            tr("This only opens that page. Nothing is carried over or approved: enter the pool name and the full IDs there yourself, from your own records."),
        );
        let mut open = false;
        ui.horizontal_wrapped(|ui| {
            if ui.button(tr("Back")).clicked() {
                self.flow.back();
            }
            open = theme::primary_button(
                ui,
                !blocked && !self.busy(),
                tr("Open the clean recovery record check"),
            )
            .clicked();
            if ui.small_button(tr("Start over")).clicked() {
                self.leave();
            }
        });
        if open {
            self.leave();
        }
        open
    }
}
