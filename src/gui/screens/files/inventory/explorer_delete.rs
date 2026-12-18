//! Exact, app-workspace-only batch logical deletion. The worker revalidates
//! the entire snapshot; this UI never submits a filtered subset or retries.

use super::drive_state::{DriveForm, DriveTree};
use crate::drive_history::{app_session, explorer_delete::delete_batch};
use crate::gui::i18n::{tr, trf};
use crate::pool::browse_local::MountedStamp;
use eframe::egui;
use std::collections::BTreeSet;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

const MODAL_ID: &str = "explorer-delete-batch";

#[derive(Debug, PartialEq, Eq)]
struct Draft {
    pool: String,
    folder: String,
    focused: Option<String>,
    stamp: MountedStamp,
    listing: Instant,
    files: Vec<(String, String)>,
}

impl Draft {
    fn current(form: &DriveForm) -> Option<Self> {
        let selected = form.explorer.selected_paths()?;
        if form.pool.is_empty()
            || !form.query.is_empty()
            || form.explorer.search_all
            || !(2..=64).contains(&selected.len())
        {
            return None;
        }
        let (tree, stamp, listing) = form.explorer_delete_listing()?;
        if !stamp.is_session(&app_session::session_id(&form.pool)?) {
            return None;
        }
        let folder = form.explorer.nav.current();
        let files = exact_files(tree, folder, selected, |path| form.published_revision(path))?;
        Some(Self {
            pool: form.pool.clone(),
            folder: folder.into(),
            focused: form.explorer.selected.clone(),
            stamp: stamp.clone(),
            listing,
            files,
        })
    }
}

fn exact_files(
    tree: &DriveTree,
    folder: &str,
    selected: &BTreeSet<String>,
    published: impl Fn(&str) -> Option<String>,
) -> Option<Vec<(String, String)>> {
    if !(2..=64).contains(&selected.len()) || tree.folder(folder).is_none() {
        return None;
    }
    // With no search, the rows are exactly the direct children (before
    // sorting/virtualization). BTreeSet iteration gives strict path order.
    selected
        .iter()
        .map(|path| {
            let node = &tree.nodes[tree.find(path)?];
            if node.is_dir
                || node.folder_path() != folder
                || path.len() > 4096
                || crate::mount::namespace::valid_path(path).is_err()
            {
                return None;
            }
            let revision = published(path).filter(|id| {
                id.len() == 64 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })?;
            Some((path.clone(), revision))
        })
        .collect()
}

#[derive(Debug)]
struct Running {
    pool: String,
    count: usize,
    rx: Receiver<Result<(), String>>,
}

#[derive(Debug)]
struct Notice {
    pool: String,
    message: String,
    error: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ExplorerDelete {
    draft: Option<Draft>,
    running: Option<Running>,
    notice: Option<Notice>,
}

impl ExplorerDelete {
    /// Discard unsubmitted consent only. A dispatched transaction cannot be
    /// canceled by leaving a page or changing pools.
    pub(crate) fn cancel(&mut self) {
        self.draft = None;
    }

    pub(crate) fn running(&self) -> bool {
        self.running.is_some()
    }

    /// Collect even if the Explorer is no longer shown. Treat a lost reply
    /// as unconfirmed and request an originating-pool refresh either way.
    pub(super) fn poll(&mut self) -> Option<String> {
        let work = self.running.as_ref()?;
        let result = work.rx.try_recv();
        if matches!(result, Err(TryRecvError::Empty)) {
            return None;
        }
        let (message, error) = match result {
            Ok(Ok(())) => (
                trf(
                    "Deleted {n} files in this workspace. Other PCs update during sync.",
                    &[("n", &work.count)],
                ),
                false,
            ),
            Ok(Err(error)) => (
                trf(
                    "Batch deletion not confirmed: {error}. Check the refreshed listing before trying again.",
                    &[("error", &error)],
                ),
                true,
            ),
            Err(_) => (
                tr("Batch deletion result not confirmed. Check the refreshed listing before trying again.").into(),
                true,
            ),
        };
        let pool = work.pool.clone();
        self.running = None;
        self.notice = Some(Notice { pool: pool.clone(), message, error });
        Some(pool)
    }

    fn changed(&mut self, pool: &str) {
        if self.draft.take().is_some() {
            self.notice = Some(Notice {
                pool: pool.into(),
                message: tr("The Explorer changed. Review the selected files again before deleting.").into(),
                error: true,
            });
        }
    }

    pub(super) fn show_status(&mut self, ui: &mut egui::Ui, pool: &str) {
        if let Some(work) = &self.running {
            if work.pool == pool {
                ui.spinner();
                ui.label(tr("Deleting the reviewed files in this workspace…"));
            }
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        if let Some(notice) = self.notice.as_ref().filter(|notice| notice.pool == pool) {
            let dismiss = ui.horizontal_wrapped(|ui| {
                let color = if notice.error {
                    crate::gui::theme::error_colors(ui.visuals().dark_mode).1
                } else {
                    crate::gui::theme::success_colors(ui.visuals().dark_mode).1
                };
                ui.colored_label(color, &notice.message);
                ui.small_button("×").on_hover_text(tr("Close")).clicked()
            }).inner;
            if dismiss {
                self.notice = None;
            }
        }
    }
}

/// Do not place the delete modal over an existing modal belonging to another
/// feature. The explicit panel guards additionally cover this frame's actions.
fn other_modal(ctx: &egui::Context) -> bool {
    ctx.memory(|mem| {
        mem.top_modal_layer().is_some_and(|layer| {
            layer.id != egui::Id::new(("history-dialog", MODAL_ID))
        })
    })
}

/// Draw the explicit entry point before the listing consumes the available
/// height. Validate again *after* the listing processes its input this frame.
pub(super) fn button(ui: &mut egui::Ui, form: &mut DriveForm, blocked: bool) {
    if blocked || other_modal(ui.ctx()) || form.explorer_delete.running() {
        form.explorer_delete.cancel();
        return;
    }
    let candidate = Draft::current(form);
    if form.explorer_delete.draft.is_some() {
        if form.explorer_delete.draft != candidate {
            form.explorer_delete.changed(&form.pool);
            ui.ctx().request_repaint();
        }
        return;
    }
    let Some(candidate) = candidate else { return };
    if ui
        .add_enabled(
            !form.explorer_delete_probe_pending(),
            egui::Button::new(trf(
                "Review deletion of {n} selected files…",
                &[("n", &candidate.files.len())],
            )),
        )
        .clicked()
    {
        form.explorer_delete.notice = None;
        form.explorer_delete.draft = Some(candidate);
        ui.ctx().request_repaint();
    }
}

pub(super) fn review(ui: &mut egui::Ui, form: &mut DriveForm, blocked: bool) {
    if form.explorer_delete.draft.is_none() {
        return;
    }
    if blocked || other_modal(ui.ctx()) {
        form.explorer_delete.cancel();
        return;
    }
    if form.explorer_delete.draft != Draft::current(form) {
        form.explorer_delete.changed(&form.pool);
        ui.ctx().request_repaint();
        return;
    }
    let draft = form.explorer_delete.draft.as_ref().expect("validated draft");
    let probing = form.explorer_delete_probe_pending();
    let ((confirm, cancel), dismissed) = super::history::confirm_modal(
        ui.ctx(),
        MODAL_ID,
        tr("Review batch deletion"),
        560.0,
        |ui| {
            ui.strong(trf(
                "Pool {pool} · {n} files",
                &[("pool", &draft.pool), ("n", &draft.files.len())],
            ));
            ui.label(tr("This records logical deletions in this workspace. Other PCs update during sync. It does not physically erase data now, and restoration is not guaranteed."));
            ui.label(tr("Exact paths and published revisions:"));
            egui::ScrollArea::vertical()
                .id_salt("batch-delete-files")
                .max_height((ui.ctx().content_rect().height() * 0.36).min(320.0))
                .show(ui, |ui| {
                    for (path, revision) in &draft.files {
                        ui.add(egui::Label::new(format!("/{path}")).wrap());
                        ui.add(egui::Label::new(egui::RichText::new(revision).monospace()).wrap());
                        ui.separator();
                    }
                });
            if probing {
                ui.weak(tr("Checking the current workspace listing…"));
            }
            ui.horizontal_wrapped(|ui| {
                let cancel = ui.button(tr("Cancel")).clicked();
                let confirm = ui.add_enabled(!probing, egui::Button::new(tr("Confirm logical deletion"))).clicked();
                (confirm, cancel)
            }).inner
        },
    );
    if cancel || dismissed {
        form.explorer_delete.cancel();
    } else if confirm {
        if form.explorer_delete_probe_pending() || form.explorer_delete.draft != Draft::current(form) {
            form.explorer_delete.changed(&form.pool);
            ui.ctx().request_repaint();
            return;
        }
        let draft = form.explorer_delete.draft.take().expect("confirmed draft");
        let pool = draft.pool.clone();
        let count = draft.files.len();
        match super::drive_drop::background(ui.ctx(), move || {
            delete_batch(&draft.pool, &draft.stamp, &draft.files)
        }) {
            Ok(rx) => form.explorer_delete.running = Some(Running { pool, count, rx }),
            Err(error) => form.explorer_delete.notice = Some(Notice {
                pool,
                message: trf("Could not start batch deletion: {error}", &[("error", &error)]),
                error: true,
            }),
        }
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests;
