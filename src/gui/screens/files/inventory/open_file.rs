//! A click selects one version. Preparation and OS hand-off are separate,
//! explicit actions. No background result can initiate an OS launch.
use super::drive_drop::background;
use super::drive_state::{DriveForm, DriveLoad};
use super::history::confirm_modal;
use crate::drive_history::{
    app_session::{self, Prepared},
    launch::{self, Kind},
};
use crate::gui::i18n::tr;
use crate::presentation::format_bytes;
use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

type Job<T> = Receiver<Result<T, String>>;

struct Preparing {
    job: Job<Prepared>,
    cancel: Arc<AtomicBool>,
}

// Includes dismissal, replacement of the selection, leaving Explorer and
// dropping the form. No joining a download or waiting for IPC on the UI thread.
impl Drop for Preparing {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

#[derive(PartialEq, Eq)]
struct Target {
    pool: String,
    path: String,
    revision: String,
    author: String,
    size: u64,
    hash: String,
    session: Option<String>,
    kind: Kind,
    rclone: String,
}

impl Target {
    fn selected(form: &DriveForm, path: &str, rclone: &str) -> Option<Self> {
        if form.explorer.single_selection() != Some(path)
            || form.history.trash_open
            || form.history.dialog.is_some()
            || form.history.rollback.is_some()
        {
            return None;
        }
        let revision = form.published_revision(path)?;
        let DriveLoad::Ready(tree) = form.current()? else {
            return None;
        };
        let node = &tree.nodes[tree.find(path)?];
        let version = tree.versions.get(path)?;
        let stored = version.published_content(node.size)?;
        let session = app_session::session_id(&form.pool);
        if (tree.mode == "v6-explorer") != session.is_some() {
            return None;
        }
        let kind = launch::classify(&node.name).ok()?;
        if !launch::valid_size(kind, node.size) {
            return None;
        }
        Some(Self {
            pool: form.pool.clone(),
            path: path.into(),
            revision,
            author: version.visible.as_ref()?.worker.clone(),
            size: node.size,
            hash: stored.hash.to_hex().to_string(),
            session,
            kind,
            rclone: rclone.into(),
        })
    }

    fn prepare(&self, ctx: &egui::Context) -> Result<Preparing, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        // Test builds never reach rclone or the workspace IPC.
        #[cfg(test)]
        let job = {
            let _ = ctx;
            tests::fake_prepare(self)?
        };
        #[cfg(not(test))]
        let job = {
            let stopped = cancel.clone();
            let (rclone, pool, path, id, session) = (
                self.rclone.clone(),
                self.pool.clone(),
                self.path.clone(),
                self.revision.clone(),
                self.session.clone(),
            );
            background(ctx, move || {
                app_session::prepare_cancellable(
                    &rclone,
                    &pool,
                    &path,
                    &id,
                    session.as_deref(),
                    &stopped,
                )
            })
            .map_err(|e| e.to_string())?
        };
        Ok(Preparing { job, cancel })
    }
}

struct Review {
    target: Target,
    preparing: Option<Preparing>,
    ready: Option<(Prepared, Instant)>,
}

#[derive(Default)]
pub(crate) struct Panel {
    review: Option<Review>,
    preparation: Weak<AtomicBool>,
    launched: Option<Job<()>>,
    message: Option<String>,
}
impl std::fmt::Debug for Panel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenFile")
            .field("busy", &self.busy())
            .finish()
    }
}
impl Panel {
    pub(crate) fn leave(&mut self) {
        self.review = None;
        self.message = None;
    }
    pub(crate) fn busy(&self) -> bool {
        self.review.is_some() || self.preparing() || self.handing_off()
    }
    /// Includes a cancelled background job while it unwinds its private copy.
    pub(crate) fn preparing(&self) -> bool {
        self.preparation.strong_count() != 0
    }
    pub(crate) fn handing_off(&self) -> bool {
        self.launched.is_some()
    }
    pub(crate) fn poll(&mut self) {
        if let Some(job) = &self.launched {
            self.message = Some(match job.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(Ok(())) => tr("Open request sent to the operating system.").into(),
                Ok(Err(error)) => error,
                Err(_) => tr("The open request could not be confirmed.").into(),
            });
            self.launched = None;
        }
    }
}

/// Pin a link to the selected published revision right now, before the next
/// frame. The regular review keeps rechecking the target through handoff.
pub(super) fn review_link(form: &mut DriveForm, path: &str, revision: &str, rclone: &str) {
    if form.opening.busy() { return; }
    form.explorer.open_request = None;
    form.opening.message = None;
    match Target::selected(form, path, rclone).filter(|target| target.revision == revision) {
        Some(target) => form.opening.review = Some(Review { target, preparing: None, ready: None }),
        None => form.opening.message = Some(tr("Select a current published file in a supported format. For other files, use Versions or Save local copy.").into()),
    }
}

enum Choice {
    Wait,
    Prepare,
    Launch,
    Cancel,
}

pub(super) fn show(ui: &mut egui::Ui, form: &mut DriveForm, rclone: &str) {
    if let Some(path) = form
        .explorer
        .open_request
        .take()
        .filter(|_| !form.opening.busy())
    {
        form.opening.message = None;
        match Target::selected(form, &path, rclone) {
            Some(target) => form.opening.review = Some(Review { target, preparing: None, ready: None }),
            None => form.opening.message = Some(tr("Select a current published file in a supported format. For other files, use Versions or Save local copy.").into()),
        }
    }
    if let Some(message) = &form.opening.message {
        let close = ui
            .horizontal_wrapped(|ui| {
                ui.label(message);
                ui.small_button("×").on_hover_text(tr("Close")).clicked()
            })
            .inner;
        if close {
            form.opening.message = None;
        }
    }
    let Some(mut review) = form.opening.review.take() else {
        return;
    };
    let target = &review.target;
    if Target::selected(form, &target.path, rclone).as_ref() != Some(target)
        || review
            .ready
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(300))
    {
        form.opening.message =
            Some(tr("The selection, version or workspace changed. Select the file again.").into());
        return;
    }
    if let Some(preparing) = &review.preparing {
        match preparing.job.try_recv() {
            Ok(Ok(file))
                if file.receipt.size == target.size && file.receipt.hash == target.hash =>
            {
                review.preparing = None;
                review.ready = Some((file, Instant::now()));
            }
            Err(TryRecvError::Empty) => ui.ctx().request_repaint_after(Duration::from_millis(200)),
            Ok(Err(error)) => {
                form.opening.message = Some(error);
                return;
            }
            _ => {
                form.opening.message = Some(tr("The open request could not be confirmed.").into());
                return;
            }
        }
    }
    let (choice, dismissed) = confirm_modal(
        ui.ctx(),
        "explorer-open-file",
        tr("Open file"),
        530.0,
        |ui| {
            ui.strong(format!("{}:/{}", target.pool, target.path));
            ui.label(format!(
                "{}  ·  {}  ·  {}",
                format_bytes(target.size),
                target.author,
                target.revision.chars().take(12).collect::<String>()
            ));
            ui.label(
                egui::RichText::new(format!("BLAKE3  {}", target.hash))
                    .monospace()
                    .small(),
            );
            ui.separator();
            ui.label(tr("This may download data. A private temporary copy stays on this PC. Edits are not synced back."));
            ui.label(tr("Only open files from trusted sources. A matching hash does not prove a document is safe."));
            if review.ready.is_some() {
                ui.strong(tr("Verified copy ready"));
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button(tr("Cancel")).clicked() {
                    return Choice::Cancel;
                }
                if review.preparing.is_some() {
                    ui.spinner();
                    ui.label(tr("Verifying file…"));
                } else if review.ready.is_some() {
                    if ui.button(tr("Open with default app")).clicked() {
                        return Choice::Launch;
                    }
                } else if ui.button(tr("Prepare verified copy")).clicked() {
                    return Choice::Prepare;
                }
                Choice::Wait
            })
            .inner
        },
    );
    if dismissed {
        return;
    }
    match choice {
        Choice::Cancel => return,
        Choice::Prepare => match target.prepare(ui.ctx()) {
            Ok(job) => {
                form.opening.preparation = Arc::downgrade(&job.cancel);
                review.preparing = Some(job);
            }
            Err(error) => {
                form.opening.message = Some(error);
                return;
            }
        },
        Choice::Launch => {
            let Some((file, _)) = review.ready.take() else {
                return;
            };
            let kind = target.kind;
            match background(ui.ctx(), move || file.hand_off(kind)) {
                Ok(job) => form.opening.launched = Some(job),
                Err(error) => form.opening.message = Some(error.to_string()),
            }
            return;
        }
        Choice::Wait => {}
    }
    form.opening.review = Some(review);
}
