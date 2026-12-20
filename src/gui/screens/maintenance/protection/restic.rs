//! Session-only restic card, kept apart from native protection evidence.
//!
//! Off by default. In an ordinary build it offers only the non-mutating local
//! inspections (snapshot list, checks, macOS/Linux backup preview). Builds with
//! the engine's write gates additionally offer a separately approved save of an
//! exactly previewed source and the clean-PC recovery wizard; every approval is
//! bound to one exact request and nothing is ever started automatically.

/// Inputs and request validation.
mod form;

/// Pure transitions of the new-PC recovery wizard (R6).
mod recover;

/// Wizard transition tests.
#[cfg(test)]
mod recover_tests;

/// Wizard rendering.
mod recover_view;

/// Result presentation without repository or source metadata.
mod report;

use super::Env;
use crate::gui::i18n::tr;
use crate::gui::theme;
use crate::protection::restic::{
    execute, Action, Data, Problem, Report, Request, LOCAL_WRITES, POOL_WRITES,
};
use eframe::egui;
use form::Form;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};

/// Whether this build can mutate anything through the card; selects the
/// wording only, the engine re-checks the same gates for every request.
const WRITES: bool = LOCAL_WRITES || POOL_WRITES;

/// Backend completion associated with the immutable request.
type Outcome = (Request, Result<Report, Problem>);

/// Owned worker and cancellation handle. Normal shutdown joins it rather than
/// detaching a restic subprocess; the backend is responsible for reaping it.
struct Job {
    /// Exact inputs moved into the worker, retained here to label the outcome.
    request: Request,
    /// Terminal result only: raw process output never enters the GUI.
    rx: mpsc::Receiver<Result<Report, Problem>>,
    /// Set on Cancel or shutdown, read by the backend.
    cancel: Arc<AtomicBool>,
    /// Retained even after receipt so per-frame polling never needs to join.
    thread: Option<JoinHandle<()>>,
    /// A terminal message or channel disconnection has been observed.
    settled: bool,
    /// A changed pool or execution environment invalidated this run's display.
    stale: bool,
}

impl Job {
    /// Spawns a single worker that owns its request and cancellation reference.
    fn start(request: Request, rclone: String) -> std::io::Result<Self> {
        Self::start_checked(request, rclone, |_| Ok(()))
    }

    /// Extra authenticated handoff for the clean-computer wizard only.
    fn start_checked(
        request: Request,
        rclone: String,
        check: impl FnOnce(&Request) -> Result<(), Problem> + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker_request = request.clone();
        let thread = thread::Builder::new().spawn(move || {
            let result = check(&worker_request)
                .and_then(|()| execute(&worker_request, &rclone, &worker_cancel));
            let _ = tx.send(result);
        })?;
        Ok(Self {
            request,
            rx,
            cancel,
            thread: Some(thread),
            settled: false,
            stale: false,
        })
    }

    /// Sets the cooperative cancellation flag once; the backend owns cleanup.
    fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Drop for Job {
    /// Reaps the worker; an in-flight backend first sees a cancellation request.
    fn drop(&mut self) {
        self.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Independent restic card state, never persisted or sent to task history.
#[derive(Default)]
pub(super) struct Card {
    /// Opt-in visibility of the form for this application session.
    enabled: bool,
    /// Current inputs and action.
    form: Form,
    /// One-shot approval for exactly one request, consumed before spawning.
    consent: Option<Request>,
    /// At most one active worker; a completed handle is kept for joining.
    job: Option<Job>,
    /// Last terminal outcome, shown only for unchanged inputs.
    outcome: Option<Outcome>,
    /// An already dispatched operation cannot be erased by a selection change.
    /// Never use this history as consent for the current request.
    previous: Option<Outcome>,
    /// Pool name and panel fingerprint (includes rclone, pool and remote roots).
    context: (String, String),
    /// Session-only R6 wizard; shown only in builds with pool writes.
    wizard: recover::Flow,
}

impl Card {
    /// Receives terminal messages without blocking; true while work is active.
    pub(super) fn poll(&mut self) -> bool {
        let wizard = self.wizard.poll();
        self.poll_job() | wizard
    }

    /// The ordinary card's worker only.
    fn poll_job(&mut self) -> bool {
        if let Some(job) = self.job.as_mut().filter(|job| !job.settled) {
            let result = match job.rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) if mutating(&job.request.action) => {
                    Err(Problem::Unconfirmed)
                }
                Err(mpsc::TryRecvError::Disconnected) => Err(Problem::Failed),
            };
            // Cancel may arrive after the worker sends its result but before this frame.
            let result = if mutating(&job.request.action) {
                match result {
                    Err(Problem::Cancelled) => Err(Problem::Unconfirmed),
                    other => other,
                }
            } else if job.cancel.load(Ordering::Acquire) {
                Err(Problem::Cancelled)
            } else {
                result
            };
            job.settled = true;
            if !job.stale {
                self.outcome = Some((job.request.clone(), result));
            } else if mutating(&job.request.action)
                || matches!(job.request.action, Action::PoolPlan { .. })
            {
                self.previous = Some((job.request.clone(), result));
            }
        }
        false
    }

    /// Whether a worker has yet to report completion.
    pub(super) fn busy(&self) -> bool {
        self.job_busy() || self.wizard.busy()
    }

    /// Whether the ordinary card's worker is still running.
    fn job_busy(&self) -> bool {
        self.job.as_ref().is_some_and(|job| !job.settled)
    }

    /// Leaving disarms consent without interrupting an already confirmed job.
    pub(super) fn leave(&mut self) {
        self.consent = None;
        self.wizard.leave();
    }

    /// Disarms on a pool switch, including frames that skip drawing the card.
    pub(super) fn invalidate(&mut self) {
        self.invalidate_card();
        self.wizard.invalidate();
    }

    /// Same, for the ordinary card only (the wizard has its own lifecycle).
    fn invalidate_card(&mut self) {
        self.consent = None;
        if let Some(outcome) = self.outcome.take() {
            if mutating(&outcome.0.action) || matches!(outcome.0.action, Action::PoolPlan { .. }) {
                self.previous = Some(outcome);
            }
        }
        if let Some(job) = &mut self.job {
            job.stale = true;
        }
    }

    /// Invalidates stale approvals before drawing the independent card.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, env: &Env, pool: &str) {
        if self.context.0 != pool || self.context.1 != env.fingerprint {
            self.context = (pool.to_owned(), env.fingerprint.clone());
            self.invalidate();
        }
        theme::card_section(
            ui,
            if WRITES {
                tr("Restic operations")
            } else {
                tr("Local restic repository")
            },
            Some(if WRITES {
                tr("Session only. Results stay separate from RPool protection evidence.")
            } else {
                tr("Optional session-only checks, separate from rpool protection evidence.")
            }),
            |_| {},
            |ui| self.body(ui, env.rclone, pool),
        );
        if POOL_WRITES && self.enabled {
            // Only a saved pool of this application can satisfy the record.
            let selected = if env.pools.iter().any(|name| name == pool) {
                pool
            } else {
                ""
            };
            let other_busy = self.job_busy();
            theme::card_section(
                ui,
                tr("New PC recovery wizard"),
                Some(tr("Verify a recovery record, recover the repository from RPool, then restore files. Each step needs its own approval.")),
                |_| {},
                |ui| self.wizard.show(ui, env.rclone, selected, other_busy),
            );
        }
    }

    /// Draws the opt-in form, confirmation, running state and matching result.
    fn body(&mut self, ui: &mut egui::Ui, rclone: &str, pool: &str) {
        let busy = self.busy();
        if let Some((done, result)) = &self.previous {
            super::warn_text(ui,tr("Previous selection only. Review this outcome before continuing with different inputs."));
            report::show(ui, result);
            if let (Action::PoolSend { ticket, .. } | Action::PoolResume { ticket, .. }, Err(_)) =
                (&done.action, result)
            {
                report::ticket(ui, ticket);
            }
            if ui.small_button(tr("Clear")).clicked() {
                self.previous = None;
            }
            return;
        }
        if ui
            .add_enabled(
                !busy,
                egui::Checkbox::new(
                    &mut self.enabled,
                    if WRITES {
                        tr("Enable restic operations")
                    } else {
                        tr("Enable local restic checks")
                    },
                ),
            )
            .changed()
        {
            self.form = Form::default();
            self.consent = None;
            self.outcome = None;
            self.job = None;
            self.wizard.reset();
        }
        if !self.enabled {
            return;
        }
        if ui
            .add_enabled_ui(!busy, |ui| self.form.show(ui, pool))
            .inner
        {
            self.consent = None;
            self.outcome = None;
        }
        super::warn_text(
            ui,
            if WRITES {
                tr("Keep the repository idle. Listing, checks and preview run without cache or locks. Real jobs may take repository locks.")
            } else {
                tr("Use only a trusted, idle local repository with no concurrent writers. These operations run without a cache or repository lock.")
            },
        );
        theme::hint(ui, tr("Checks scan repository contents. A full check reads every pack; a backup preview scans the source but does not create a backup."));

        if busy {
            if let Some(job) = &self.job {
                ui.horizontal_wrapped(|ui| {
                    let cancelling = job.cancel.load(Ordering::Relaxed);
                    ui.spinner();
                    ui.label(if cancelling {
                        tr("Cancelling restic operation…")
                    } else {
                        tr("Running restic operation…")
                    });
                    if ui
                        .add_enabled(!cancelling, egui::Button::new(tr("Cancel")))
                        .clicked()
                    {
                        job.cancel();
                    }
                });
            }
            return;
        }

        if let Some((done, result)) = &self.outcome {
            report::show(ui, result);
            if let (Action::PoolSend { ticket, .. }, Err(_)) = (&done.action, result) {
                report::ticket(ui, ticket);
            }
            // A completed or possibly occupied destination is not a retry target.
            if matches!(
                done.action,
                Action::Restore { .. } | Action::PoolRecover { .. }
            ) && matches!(
                result,
                Ok(_) | Err(Problem::PartialRestore | Problem::Unconfirmed)
            ) {
                return;
            }
        }
        let request = self
            .form
            .request(pool)
            .map(|base| next(base, self.outcome.as_ref()));
        let (confirmation, button) = labels(request.as_ref().map(|r| &r.action));
        if matches!(
            request.as_ref().map(|r| &r.action),
            Some(Action::Backup { .. } | Action::PoolSend { .. })
        ) && ui.button(tr("Discard preview or plan")).clicked()
        {
            self.invalidate_card();
            return;
        }
        let mut armed = request.is_some() && self.consent == request;
        if ui
            .add_enabled(
                request.is_some(),
                egui::Checkbox::new(&mut armed, confirmation),
            )
            .changed()
        {
            self.consent = if armed { request } else { None };
        }
        if ui.add_enabled(armed, egui::Button::new(button)).clicked() {
            if let Some(request) = self.consent.take() {
                self.outcome = None;
                self.job = None;
                match Job::start(request.clone(), rclone.to_owned()) {
                    Ok(job) => self.job = Some(job),
                    Err(_) => self.outcome = Some((request, Err(Problem::Failed))),
                }
                ui.ctx().request_repaint();
            }
        }
    }
}

/// Only a matching successful preview or plan can replace the ordinary action.
/// The report supplying the token is discarded before the worker starts.
fn next(mut base: Request, outcome: Option<&Outcome>) -> Request {
    let Some((done, Ok(report))) = outcome else {
        return base;
    };
    if done != &base {
        return base;
    }
    base.action = match (&base.action, &report.data) {
        (Action::Preview { source }, Data::Preview { approval, .. })
            if LOCAL_WRITES
                && approval.len() == 64
                && approval.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            Action::Backup {
                source: source.clone(),
                confirm: approval.clone(),
            }
        }
        (
            Action::PoolPlan { target },
            Data::PoolPlan {
                ticket, snapshot, ..
            },
        ) if POOL_WRITES && !ticket.is_empty() && snapshot == &target.snapshot => {
            Action::PoolSend {
                target: target.clone(),
                ticket: ticket.clone(),
            }
        }
        _ => return base,
    };
    base
}

/// A lost reply for these operations cannot prove that nothing was written.
fn mutating(action: &Action) -> bool {
    matches!(
        action,
        Action::Backup { .. }
            | Action::Restore { .. }
            | Action::PoolSend { .. }
            | Action::PoolResume { .. }
            | Action::PoolRecover { .. }
    )
}

/// Consent is separate from each action button, including the second step.
fn labels(action: Option<&Action>) -> (&'static str, &'static str) {
    match action {
        Some(Action::Backup { .. }) => (
            tr("I reviewed the preview and approve one backup to this idle repository."),
            tr("Create backup"),
        ),
        Some(Action::Restore { .. }) => (
            tr("I approve restoring this exact snapshot to the new folder shown above."),
            tr("Restore files"),
        ),
        Some(Action::PoolPlan { .. }) => (
            tr("I approve an online plan for this entire sealed repository."),
            tr("Plan RPool delivery online"),
        ),
        Some(Action::PoolSend { .. }) => (
            tr("I saved the ticket separately and approve sending the entire repository once."),
            tr("Send entire repository"),
        ),
        Some(Action::PoolResume { .. }) => (
            tr("I checked the previous outcome and approve resuming this whole delivery."),
            tr("Resume RPool delivery"),
        ),
        Some(Action::PoolRecover { .. }) => (
            tr("I approve recovering a separate repository at the new path shown above."),
            tr("Recover repository from RPool"),
        ),
        _ => (
            tr("I trust this repository and confirm it is idle for this one run."),
            tr("Run"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protection::restic::Target;
    use std::path::PathBuf;

    fn target() -> Target {
        Target {
            pool: "vault".into(),
            routes: PathBuf::from("/routes"),
            snapshot: "a".repeat(64),
        }
    }

    #[test]
    fn a_lost_reply_is_ambiguous_only_for_writing_actions() {
        let source = PathBuf::from("/source");
        assert!(mutating(&Action::Backup {
            source: source.clone(),
            confirm: "b".repeat(64),
        }));
        assert!(mutating(&Action::Restore {
            snapshot: "a".repeat(64),
            to: PathBuf::from("/to"),
            confirm_restore: true,
        }));
        for action in [
            Action::PoolSend {
                target: target(),
                ticket: "t".into(),
            },
            Action::PoolResume {
                target: target(),
                ticket: "t".into(),
            },
            Action::PoolRecover {
                target: target(),
                ticket: "t".into(),
                confirm_recover: true,
            },
        ] {
            assert!(mutating(&action));
        }
        for action in [
            Action::Snapshots,
            Action::Check { read_data: true },
            Action::Preview { source },
            Action::PoolPlan { target: target() },
        ] {
            assert!(!mutating(&action));
        }
    }

    #[test]
    fn every_writing_step_has_its_own_confirmation() {
        let writes = [
            Action::Backup {
                source: PathBuf::from("/source"),
                confirm: "b".repeat(64),
            },
            Action::Restore {
                snapshot: "a".repeat(64),
                to: PathBuf::from("/to"),
                confirm_restore: true,
            },
            Action::PoolPlan { target: target() },
            Action::PoolSend {
                target: target(),
                ticket: "t".into(),
            },
            Action::PoolResume {
                target: target(),
                ticket: "t".into(),
            },
            Action::PoolRecover {
                target: target(),
                ticket: "t".into(),
                confirm_recover: true,
            },
        ];
        let plain = labels(Some(&Action::Snapshots));
        assert_eq!(plain, labels(None));
        let mut seen = vec![plain.0];
        for action in &writes {
            let (confirmation, button) = labels(Some(action));
            assert!(!seen.contains(&confirmation));
            assert_ne!(confirmation, button);
            seen.push(confirmation);
        }
    }
}
