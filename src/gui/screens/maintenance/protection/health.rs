//! Human-only backup health card (macOS and Linux, builds with the assurance
//! feature): three points in time of one restic repository, read on demand.
//!
//! Off by default and session-only. One click runs one read-only child,
//! protection assurance --executable BIN --sha256 SHA --repo REPO
//! --password-file FILE --pool POOL --evidence-dir DIR --evidence-key-file KEY
//! --confirm-idle status
//! and shows when the newest local snapshot was recorded, when the remote copy
//! was last verified and when a restore was last rehearsed. The pool is the
//! saved pool chosen in the Target card; every path and the executable digest is
//! typed by the operator, and no free-form options exist. The idle statement is
//! a separate checkbox that covers exactly one query.
//!
//! The query is one bounded child (time limit, output ceiling, cancel) started
//! through the shared protection runner on a worker thread, so no file access
//! happens on the UI thread. Only the strict reply reader is trusted: anything
//! else is shown as unknown, which is never read as success. The screen only
//! holds paths and a digest; the password and key files are never read here.
//! Results state what records cover which snapshot, never that data is healthy
//! or recoverable. There is no writer, clipboard, watcher, persistence or
//! automatic retry, and the command's own messages never reach the screen.
//!
//! Any edit, change of pool or environment, cancel, clearing or leaving cancels
//! a running child and discards the confirmation and the result, so a late
//! reply can never describe different inputs.

mod flow;
#[cfg(test)]
mod tests;
mod view;

use super::runner::Failure;
use super::text::clean;
use super::{field, running_status, theme, tr, warn_text, Env, Job};
use crate::gui::i18n::trf;
use eframe::egui;
use flow::{parse, Inputs, Reading, Selection};

/// What the last query produced for the bound selection.
enum Outcome {
    /// A verified reading.
    Reading(Reading),
    /// The query failed or its reply was not trustworthy: unknown, not success.
    Unreadable,
}

/// Session-only card. Default is hidden, empty and starts nothing.
#[derive(Default)]
pub(super) struct Card {
    /// Explicit opt-in, initially off.
    enabled: bool,
    inputs: Inputs,
    /// The idle statement, bound to one exact selection; spent by one query.
    armed: Option<Selection>,
    /// Binding of the pending or displayed outcome; None once invalidated.
    bound: Option<Selection>,
    outcome: Option<Outcome>,
    /// Held until the child is reaped, also while it is being cancelled.
    job: Option<Job<Reading>>,
    /// Pool, panel fingerprint and rclone the entries were made under.
    context: (String, String, String),
}

impl Card {
    /// Whether the application must keep collecting the child.
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Collects a finished child without blocking, also while hidden or while
    /// another page is open. True while one is still running.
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

    /// Cancels a running query and drops the confirmation and the result.
    /// Entries stay in memory.
    pub(super) fn leave(&mut self) {
        self.invalidate();
    }

    /// Cancels the running query and drops confirmation, binding and result.
    fn invalidate(&mut self) {
        if let Some(job) = &self.job {
            job.cancel();
        }
        self.armed = None;
        self.bound = None;
        self.outcome = None;
    }

    /// The selection the entries describe for the pool of the current context.
    fn current(&self) -> Option<Selection> {
        self.inputs.selection(&self.context.0)
    }

    /// Takes a finished query (None: failed or untrustworthy) only if its
    /// binding is still the selection the entries describe.
    fn accept(&mut self, reading: Option<Reading>) {
        let Some(bound) = &self.bound else {
            return;
        };
        if self.current().as_ref() != Some(bound) {
            self.invalidate();
            return;
        }
        self.outcome = Some(reading.map_or(Outcome::Unreadable, Outcome::Reading));
    }

    /// Drops the confirmation and the result when the selection changed.
    fn sync(&mut self, selection: Option<&Selection>) {
        if self.bound.is_some() && self.bound.as_ref() != selection {
            self.invalidate();
        }
        if self.armed.is_some() && self.armed.as_ref() != selection {
            self.armed = None;
        }
    }

    /// A different pool, pool definition or rclone setting discards everything
    /// that was bound to the earlier one.
    fn sync_context(&mut self, pool: &str, fingerprint: &str, rclone: &str) {
        let same = self.context.0 == pool && self.context.1 == fingerprint && self.context.2 == rclone;
        if !same {
            self.invalidate();
            self.context = (pool.to_owned(), fingerprint.to_owned(), rclone.to_owned());
        }
    }

    /// Starts one bounded child for exactly this confirmed selection. The
    /// confirmation is spent here, so each query needs its own.
    fn start(&mut self, rclone: &str, selection: Selection) -> bool {
        if self.job.is_some() || self.armed.as_ref() != Some(&selection) {
            return false;
        }
        self.armed = None;
        self.outcome = None;
        let started = crate::utils::now_unix();
        let spec = selection.spec();
        self.bound = Some(selection);
        self.job = Some(Job::spawn(rclone.to_owned(), spec, move |bytes| {
            parse(bytes, started, crate::utils::now_unix())
        }));
        true
    }

    /// Draws the card. blocked is true while any other task or query runs
    /// (this card's own query included).
    pub(super) fn show(&mut self, ui: &mut egui::Ui, env: &Env, pool: &str, blocked: bool) {
        self.sync_context(pool, &env.fingerprint, env.rclone);
        theme::card_section(
            ui,
            tr("Backup health: three points in time"),
            Some(tr("Opt-in, manual and read-only. Shows when the newest local snapshot was recorded, when the remote copy was last verified and when a restore was last rehearsed. Nothing runs until you click, and nothing is written, started or saved.")),
            |_| {},
            |ui| self.body(ui, env, pool, blocked),
        );
    }

    fn body(&mut self, ui: &mut egui::Ui, env: &Env, pool: &str, blocked: bool) {
        ui.checkbox(&mut self.enabled, tr("Show the backup health card"));
        if !self.enabled {
            self.invalidate();
            self.inputs = Inputs::default();
            return;
        }
        theme::hint(
            ui,
            tr("Reads the recorded status once, on your click. It does not start a backup, a remote verification or a restore drill. The entries below are only paths and a digest; this screen never reads the password or key files."),
        );
        if pool.is_empty() {
            warn_text(ui, tr("Choose a saved pool in Target above. This card uses that pool."));
        } else {
            ui.label(trf("Pool: {pool}", &[("pool", &clean(pool, 100))]));
            theme::hint(
                ui,
                tr("The pool comes from the saved pool chosen in Target above and cannot be edited here."),
            );
        }
        let busy = self.busy();
        ui.add_enabled_ui(!busy, |ui| {
            field(
                ui,
                tr("Restic executable"),
                &mut self.inputs.executable,
                tr("Absolute path of the trusted restic program"),
            );
            field(
                ui,
                tr("Expected SHA-256 of the executable"),
                &mut self.inputs.sha256,
                tr("64 hexadecimal characters, from your own records"),
            );
            field(
                ui,
                tr("Local repository folder"),
                &mut self.inputs.repo,
                tr("Absolute path of the local restic repository"),
            );
            field(
                ui,
                tr("Password file"),
                &mut self.inputs.password_file,
                tr("Absolute path of the protected password file. Only the path is used; the file is not read here."),
            );
            field(
                ui,
                tr("Evidence folder"),
                &mut self.inputs.evidence_dir,
                tr("Absolute path of the folder with your recorded evidence"),
            );
            field(
                ui,
                tr("Evidence key file"),
                &mut self.inputs.evidence_key_file,
                tr("Absolute path of the separate evidence key file. Only the path is used; the file is not read here."),
            );
        });
        theme::hint(
            ui,
            tr("Entries stay in memory for this session only. Changing an entry or the pool, or leaving this screen, discards the confirmation and the result."),
        );

        let selection = if pool.is_empty() { None } else { self.current() };
        self.sync(selection.as_ref());
        if selection.is_none() && !pool.is_empty() && self.inputs.any() {
            warn_text(
                ui,
                tr("Check the entries: absolute paths without trailing slashes or dot segments, a 64-character SHA-256 digest and a saved pool."),
            );
        }

        // The idle statement is void while anything else is running.
        if blocked {
            self.armed = None;
        }
        let mut armed = selection.is_some() && self.armed == selection;
        if ui
            .add_enabled(
                selection.is_some() && !blocked,
                egui::Checkbox::new(
                    &mut armed,
                    tr("I confirm that no backup, restore, check or other restic operation is using this repository right now. This covers one query only."),
                ),
            )
            .changed()
        {
            self.armed = if armed { selection.clone() } else { None };
        }

        let mut run = false;
        let mut cancel = false;
        ui.horizontal_wrapped(|ui| {
            let enabled = selection.is_some() && self.armed == selection && !blocked && !busy;
            run = ui
                .add_enabled(enabled, egui::Button::new(tr("Query status")))
                .clicked();
            if let Some(job) = &self.job {
                if self.bound.is_some() {
                    running_status(ui, Some(job.elapsed()), &mut cancel);
                } else {
                    ui.spinner();
                    ui.small(tr("Stopping the query…"));
                }
            }
        });
        if blocked && !busy {
            theme::hint(
                ui,
                tr("Another task or query is running. Wait for it to finish before querying health."),
            );
        }
        if cancel {
            self.invalidate();
        }
        if run && !blocked {
            if let Some(selection) = selection {
                if self.start(env.rclone, selection) {
                    ui.ctx().request_repaint();
                }
            }
        }

        let mut clear = false;
        match &self.outcome {
            None => {}
            Some(Outcome::Unreadable) => {
                ui.separator();
                warn_text(
                    ui,
                    tr("No trustworthy reading was obtained. The command's own message is not shown. Unknown is not success: treat the state as unknown."),
                );
                clear = ui.small_button(tr("Clear result")).clicked();
            }
            Some(Outcome::Reading(reading)) => {
                ui.separator();
                view::show_reading(ui, reading, env.now);
                clear = ui.small_button(tr("Clear result")).clicked();
            }
        }
        if clear {
            self.invalidate();
        }
    }
}
