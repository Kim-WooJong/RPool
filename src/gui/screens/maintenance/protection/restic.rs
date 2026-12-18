//! Session-only local restic card, kept apart from pool and receipt evidence.

/// Result presentation without repository or source metadata.
mod report;

use crate::gui::i18n::tr;
use crate::gui::theme;
use crate::protection::restic::{execute, Action, Problem, Report, Request};
use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};

/// One selectable operation; the preview source is separate form state.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Operation {
    /// Enumerate snapshots.
    #[default]
    Snapshots,
    /// Check repository structure.
    Check,
    /// Check repository structure and read all packs.
    FullCheck,
    /// Scan an optional local source, without creating a backup.
    Preview,
}

impl Operation {
    /// Display name for the operation selector.
    fn label(self) -> &'static str {
        match self {
            Self::Snapshots => tr("List restic snapshots"),
            Self::Check => tr("Check restic repository"),
            Self::FullCheck => tr("Full restic check"),
            Self::Preview => tr("Preview restic backup"),
        }
    }
}

/// Session-only form; native paths are never round-tripped through text.
#[derive(Default)]
struct Form {
    /// Selected trusted executable.
    executable: Option<PathBuf>,
    /// Expected executable digest, supplied by the user, never computed here.
    sha256: String,
    /// Selected existing local repository folder.
    repository: Option<PathBuf>,
    /// Selected protected password file; the form never reads it.
    password_file: Option<PathBuf>,
    /// Local source folder, required only for a preview.
    source: Option<PathBuf>,
    /// Action for the next request.
    operation: Operation,
}

impl Form {
    /// Builds an exact request using only in-memory validation; all I/O and
    /// actual preflight checks belong to the backend.
    fn request(&self) -> Option<Request> {
        let sha256 = self.sha256.trim();
        let executable = self.executable.as_ref()?;
        let repository = self.repository.as_ref()?;
        let password_file = self.password_file.as_ref()?;
        if sha256.len() != 64
            || !sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || !executable.is_absolute()
            || !repository.is_absolute()
            || !password_file.is_absolute()
        {
            return None;
        }
        let action = match self.operation {
            Operation::Snapshots => Action::Snapshots,
            Operation::Check => Action::Check { read_data: false },
            Operation::FullCheck => Action::Check { read_data: true },
            Operation::Preview => {
                let source = self.source.as_ref()?;
                if !source.is_absolute() {
                    return None;
                }
                Action::Preview {
                    source: source.clone(),
                }
            }
        };
        Some(Request {
            executable: executable.clone(),
            sha256: sha256.to_ascii_lowercase(),
            repository: repository.clone(),
            password_file: password_file.clone(),
            action,
        })
    }

    /// Draws the inputs and reports any edit, including edits which normalize
    /// to the same request (for example, changing the digest's letter case).
    fn show(&mut self, ui: &mut egui::Ui) -> bool {
        let previous = self.operation;
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Restic action"));
            egui::ComboBox::from_id_salt("restic-action")
                .selected_text(self.operation.label())
                .show_ui(ui, |ui| {
                    for operation in [
                        Operation::Snapshots,
                        Operation::Check,
                        Operation::FullCheck,
                        #[cfg(not(windows))]
                        Operation::Preview,
                    ] {
                        ui.selectable_value(&mut self.operation, operation, operation.label());
                    }
                });
        });
        let mut changed = previous != self.operation;
        changed |= pick_path(
            ui,
            tr("Trusted restic 0.20.0 executable"),
            &mut self.executable,
            false,
        );
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Executable SHA-256"));
            changed |= ui.text_edit_singleline(&mut self.sha256).changed();
        });
        theme::hint(ui, tr("Enter the 64 hexadecimal digits for this executable from an independent trusted source. Do not trust a digest computed from the file you just selected."));
        changed |= pick_path(
            ui,
            tr("Existing local restic repository"),
            &mut self.repository,
            true,
        );
        changed |= pick_path(
            ui,
            tr("Protected password file"),
            &mut self.password_file,
            false,
        );
        if self.operation == Operation::Preview {
            changed |= pick_path(
                ui,
                tr("Local preview source folder"),
                &mut self.source,
                true,
            );
        }
        changed
    }
}

/// Opens a native picker only on request. Display formatting never replaces
/// the original OS path returned by the picker.
fn pick_path(ui: &mut egui::Ui, label: &str, path: &mut Option<PathBuf>, folder: bool) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.label(label);
        if ui.button(tr("Browse…")).clicked() {
            let dialog = rfd::FileDialog::new();
            let picked = if folder {
                dialog.pick_folder()
            } else {
                dialog.pick_file()
            };
            if let Some(picked) = picked {
                changed = path.as_ref() != Some(&picked);
                *path = Some(picked);
            }
        }
        if path.is_some() && ui.small_button(tr("Clear")).clicked() {
            *path = None;
            changed = true;
        }
        if let Some(path) = path.as_ref() {
            ui.small(path.display().to_string());
        }
    });
    changed
}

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
}

impl Job {
    /// Spawns a single worker that owns its request and cancellation reference.
    fn start(request: Request) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker_request = request.clone();
        let thread = thread::Builder::new().spawn(move || {
            let result = execute(&worker_request, &worker_cancel);
            let _ = tx.send(result);
        })?;
        Ok(Self {
            request,
            rx,
            cancel,
            thread: Some(thread),
            settled: false,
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
}

impl Card {
    /// Receives a terminal message without blocking; true while work is active.
    pub(super) fn poll(&mut self) -> bool {
        if let Some(job) = self.job.as_mut().filter(|job| !job.settled) {
            let result = match job.rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => Err(Problem::Failed),
            };
            // Cancel may arrive after the worker sends its result but before this frame.
            let result = if job.cancel.load(Ordering::Acquire) {
                Err(Problem::Cancelled)
            } else {
                result
            };
            job.settled = true;
            self.outcome = Some((job.request.clone(), result));
        }
        false
    }

    /// Whether a worker has yet to report completion.
    pub(super) fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|job| !job.settled)
    }

    /// Leaving disarms consent without interrupting an already confirmed job.
    pub(super) fn leave(&mut self) {
        self.consent = None;
    }

    /// Draws the always-available card without consulting native pool state.
    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        theme::card_section(
            ui,
            tr("Local restic repository"),
            Some(tr(
                "Optional session-only checks, separate from rpool protection evidence.",
            )),
            |_| {},
            |ui| self.body(ui),
        );
    }

    /// Draws the opt-in form, confirmation, running state and matching result.
    fn body(&mut self, ui: &mut egui::Ui) {
        let busy = self.busy();
        if ui
            .add_enabled(
                !busy,
                egui::Checkbox::new(&mut self.enabled, tr("Enable local restic checks")),
            )
            .changed()
        {
            self.form = Form::default();
            self.consent = None;
            self.outcome = None;
            self.job = None;
        }
        if !self.enabled {
            return;
        }
        if ui.add_enabled_ui(!busy, |ui| self.form.show(ui)).inner {
            self.consent = None;
            self.outcome = None;
        }
        super::warn_text(ui, tr("Use only a trusted, idle local repository with no concurrent writers. These operations run without a cache or repository lock."));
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

        let request = self.form.request();
        let mut armed = request.is_some() && self.consent == request;
        if ui
            .add_enabled(
                request.is_some(),
                egui::Checkbox::new(
                    &mut armed,
                    tr("I trust this repository and confirm it is idle for this one run."),
                ),
            )
            .changed()
        {
            self.consent = if armed { request.clone() } else { None };
        }
        if ui
            .add_enabled(armed, egui::Button::new(tr("Run")))
            .clicked()
        {
            if let Some(request) = self.consent.take() {
                self.outcome = None;
                // Polling has already observed a terminal worker, if any.
                // Retire it before starting another worker.
                self.job = None;
                match Job::start(request.clone()) {
                    Ok(job) => self.job = Some(job),
                    Err(_) => self.outcome = Some((request, Err(Problem::Failed))),
                }
                ui.ctx().request_repaint();
                return;
            }
        }
        if let Some((done, result)) = &self.outcome {
            if request.as_ref() == Some(done) {
                report::show(ui, result);
            }
        }
    }
}
