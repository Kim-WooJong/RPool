//! A drop captures the shown folder; no writes run until confirmation.
use crate::drive_history::drop_import::{self, Exclusion, ExclusionReason, Report, Source, Target};
use crate::gui::i18n::{tr, trf};
use crate::pool::browse_local::MountedStamp;
use eframe::egui;
use std::sync::mpsc::{Receiver, TryRecvError};

type Outcome<T> = Result<T, String>;

#[derive(Debug, Default)]
pub(crate) struct NewFolder {
    draft: Option<(String, String, MountedStamp, String)>,
    running: Option<(String, Receiver<Outcome<String>>)>,
    notice: Option<(String, String)>,
}

impl NewFolder {
    pub(super) fn running(&self) -> bool { self.running.is_some() }
    pub(crate) fn cancel(&mut self) {
        self.draft = None;
    }
    pub(crate) fn reviewing(&self) -> bool {
        self.draft.is_some()
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        pool: &str,
        parent: &str,
        stamp: Option<MountedStamp>,
    ) -> bool {
        let mut refresh = false;
        if let Some((origin, rx)) = &self.running {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    if origin == pool {
                        ui.weak(tr("Creating folder…"));
                    }
                }
                result => {
                    let origin = origin.clone();
                    self.running = None;
                    let text = match result {
                        Ok(Ok(name)) => {
                            refresh = origin == pool;
                            trf(
                                "Created {name} here; other PCs update during sync.",
                                &[("name", &name)],
                            )
                        }
                        Ok(Err(error)) => error,
                        Err(_) => tr("Folder creation result not confirmed").into(),
                    };
                    self.notice = Some((origin, text));
                }
            }
        }
        if self
            .draft
            .as_ref()
            .is_some_and(|(p, f, _, _)| p != pool || f != parent)
        {
            self.cancel();
        }
        if let Some((origin, message)) = &self.notice {
            if origin == pool {
                ui.label(message);
            }
        }
        if let Some(stamp) = stamp.filter(|stamp| stamp.writable_native) {
            if ui
                .add_enabled(
                    self.running.is_none() && self.draft.is_none(),
                    egui::Button::new(tr("New folder…")),
                )
                .clicked()
            {
                self.notice = None;
                self.draft = Some((pool.into(), parent.into(), stamp, String::new()));
            }
        }
        let Some((_, folder, _, name)) = &mut self.draft else {
            return refresh;
        };
        let ((create, cancel), dismissed) = super::history::confirm_modal(
            ui.ctx(),
            "explorer-mkdir",
            tr("New folder…"),
            420.0,
            |ui| {
                ui.label(format!("{pool}:/{folder}"));
                ui.add(egui::TextEdit::singleline(name).hint_text(tr("Folder name")));
                ui.horizontal_wrapped(|ui| {
                    (
                        ui.add_enabled(!name.is_empty(), egui::Button::new(tr("Create folder")))
                            .clicked(),
                        ui.button(tr("Cancel")).clicked(),
                    )
                })
                .inner
            },
        );
        if create {
            let (pool, folder, stamp, name) = self.draft.take().expect("folder creation dialog");
            let origin = pool.clone();
            match background(ui.ctx(), move || {
                let target = Target::observed(&pool, &folder, &stamp)?;
                drop_import::mkdir(target, name.clone())?;
                Ok(name)
            }) {
                Ok(rx) => self.running = Some((origin, rx)),
                Err(error) => self.notice = Some((origin, error.to_string())),
            }
        } else if cancel || dismissed {
            self.cancel();
        }
        refresh
    }
}

#[derive(Debug, Default)]
pub(crate) struct DriveDrop {
    pending: Option<Pending>,
    running: Option<(String, Receiver<Outcome<Report>>)>,
    notice: Option<(String, String)>,
    details: Vec<(String, String)>,
    submitted_names: Vec<String>,
}
#[derive(Debug)]
struct Pending {
    pool: String,
    folder: String,
    prepare: Option<Receiver<Outcome<Review>>>,
    review: Option<Review>,
}
#[derive(Debug)]
struct Review {
    target: Target,
    files: Vec<Source>,
    excluded: Vec<Exclusion>,
}

pub(super) fn background<T: Send + 'static>(
    ctx: &egui::Context,
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> std::io::Result<Receiver<Outcome<T>>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name("rpool-drive-drop".into())
        .spawn(move || {
            let _ = tx.send(work().map_err(|error| format!("{error:#}")));
            ctx.request_repaint();
        })?;
    Ok(rx)
}

impl DriveDrop {
    pub(super) fn running(&self) -> bool { self.running.is_some() }
    pub(crate) fn cancel_review(&mut self) {
        self.pending = None;
    }
    pub(crate) fn reviewing(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        pool: &str,
        folder: &str,
        stamp: Option<MountedStamp>,
    ) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.pool != pool || p.folder != folder)
        {
            self.cancel_review();
        }
        let mut refresh = false;
        if let Some((origin, receiver)) = &self.running {
            match receiver.try_recv() {
                Err(TryRecvError::Empty) => {
                    if origin == pool {
                        ui.weak(tr("Copying files to the drive…"));
                    }
                }
                result => {
                    let origin = origin.clone();
                    self.running = None;
                    let message = match result.unwrap_or_else(|_| {
                        Err(tr("The drive copy stopped without a receipt.").into())
                    }) {
                        Ok(report) => {
                            refresh = !report.copied.is_empty() && origin == pool;
                            self.details.extend(receipt_rows(&report));
                            report_message(report)
                        }
                        Err(error) => {
                            self.details.extend(
                                self.submitted_names
                                    .drain(..)
                                    .map(|name| (name, tr("Copy result not confirmed").into())),
                            );
                            trf(
                                "Could not finish the drive copy: {error}",
                                &[("error", &error)],
                            )
                        }
                    };
                    self.submitted_names.clear();
                    self.notice = Some((origin, message));
                }
            }
        }
        let stamp = stamp.filter(|stamp| stamp.writable_native);
        let mut paths: Vec<_> = ui.ctx().input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .filter_map(|file| {
                    (!file.path().as_os_str().is_empty()).then(|| file.path().to_path_buf())
                })
                .collect()
        });
        if stamp.is_some() {
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(paths.is_empty() && self.pending.is_none() && self.running.is_none(),
                    egui::Button::new(tr("Add files…"))).clicked() {
                    paths = rfd::FileDialog::new().pick_files().unwrap_or_default();
                }
                ui.weak(tr("Drop PC files here to copy them into the current drive folder."));
            });
        }
        if !paths.is_empty() && (self.pending.is_some() || self.running.is_some()) {
            self.notice = Some((
                pool.into(),
                tr("Finish the current file copy before dropping more files.").into(),
            ));
        }
        if !paths.is_empty() && self.pending.is_none() && self.running.is_none() {
            self.notice = None;
            self.details.clear();
            if let Some(stamp) = stamp {
                let (p, f) = (pool.to_owned(), folder.to_owned());
                match background(ui.ctx(), move || {
                    let target = Target::observed(&p, &f, &stamp)?;
                    let (files, excluded) = drop_import::sources(paths)?;
                    Ok(Review {
                        target,
                        files,
                        excluded,
                    })
                }) {
                    Ok(rx) => {
                        self.pending = Some(Pending {
                            pool: pool.into(),
                            folder: folder.into(),
                            prepare: Some(rx),
                            review: None,
                        })
                    }
                    Err(error) => self.notice = Some((pool.into(), error.to_string())),
                }
            } else {
                self.notice = Some((
                    pool.into(),
                    tr("Open a writable workspace to manage files.").into(),
                ));
            }
        }
        if let Some((origin, notice)) = &self.notice {
            if origin == pool {
                ui.label(notice);
                if !self.details.is_empty() {
                    egui::CollapsingHeader::new(tr("File-by-file results"))
                        .id_salt("drive-drop-results")
                        .show(ui, |ui| result_list(ui, "drop-receipt", &self.details));
                }
            }
        }
        let Some(pending) = &mut self.pending else {
            return refresh;
        };
        if let Some(receiver) = &pending.prepare {
            match receiver.try_recv() {
                Ok(Ok(review)) => {
                    pending.prepare = None;
                    pending.review = Some(review);
                }
                Err(TryRecvError::Empty) => {
                    ui.weak(tr("Checking the dropped files…"));
                    return refresh;
                }
                result => {
                    let error = result
                        .ok()
                        .and_then(Result::err)
                        .unwrap_or_else(|| tr("The drive copy stopped without a receipt.").into());
                    self.notice = Some((pool.into(), error));
                    self.cancel_review();
                    ui.ctx().request_repaint();
                    return refresh;
                }
            }
        }
        let review = pending.review.as_ref().expect("prepared review");
        let ((accept, cancel), dismissed) = super::history::confirm_modal(
            ui.ctx(),
            "explorer-drive-drop",
            tr("Copy files to the drive"),
            460.0,
            |ui| {
                ui.label(format!(
                    "{}:/{}",
                    review.target.mount.pool, review.target.folder
                ));
                if review.target.mount.frontend == "explorer" {
                    ui.weak(tr("In-app workspace")).on_hover_text(&review.target.mount.workspace);
                } else {
                    ui.weak(&review.target.mount.mountpoint);
                }
                let height = ui.text_style_height(&egui::TextStyle::Body);
                egui::ScrollArea::vertical().max_height(110.0).show_rows(
                    ui,
                    height,
                    review.files.len(),
                    |ui, rows| {
                        for file in &review.files[rows] {
                            ui.add(egui::Label::new(&file.name).truncate());
                        }
                    },
                );
                if !review.excluded.is_empty() {
                    ui.weak(trf(
                        "{n} unsupported item(s) excluded.",
                        &[("n", &review.excluded.len())],
                    ));
                    result_list(ui, "drop-exclusions", &exclusion_rows(&review.excluded));
                }
                ui.label(tr(
                    "Existing files will not be replaced. Copies sync in the background.",
                ));
                ui.horizontal_wrapped(|ui| {
                    (
                        ui.add_enabled(
                            !review.files.is_empty(),
                            egui::Button::new(tr("Copy files")),
                        )
                        .clicked(),
                        ui.button(tr("Cancel")).clicked(),
                    )
                })
                .inner
            },
        );
        if accept {
            let review = self
                .pending
                .take()
                .and_then(|p| p.review)
                .expect("review is visible");
            self.details = exclusion_rows(&review.excluded);
            self.submitted_names = review.files.iter().map(|file| file.name.clone()).collect();
            match background(ui.ctx(), move || {
                drop_import::send(review.target, review.files)
            }) {
                Ok(rx) => self.running = Some((pool.into(), rx)),
                Err(error) => self.notice = Some((pool.into(), error.to_string())),
            }
        } else if cancel || dismissed {
            self.cancel_review();
        }
        refresh
    }
}

fn report_message(report: Report) -> String {
    let (copied, skipped) = (report.copied.len(), report.collisions.len());
    let mut message = trf(
        "{copied} copied locally (sync is asynchronous), {skipped} skipped because names exist.",
        &[("copied", &copied), ("skipped", &skipped)],
    );
    if let Some((name, error)) = report.stopped_at {
        message.push('\n');
        message.push_str(&trf(
            "Stopped at {name}: {error}. {n} not attempted.",
            &[
                ("name", &name),
                ("error", &error),
                ("n", &report.not_attempted),
            ],
        ));
    }
    message
}

fn exclusion_rows(excluded: &[Exclusion]) -> Vec<(String, String)> {
    excluded
        .iter()
        .map(|item| {
            (
                item.name.clone(),
                match &item.reason {
                    ExclusionReason::InvalidName => tr("Invalid drive file name").into(),
                    ExclusionReason::Folder => tr("Folders are not imported here").into(),
                    ExclusionReason::Link => tr("Links are not followed").into(),
                    ExclusionReason::CannotOpen(error) => {
                        trf("Cannot open this local file: {error}", &[("error", error)])
                    }
                },
            )
        })
        .collect()
}
fn receipt_rows(report: &Report) -> Vec<(String, String)> {
    let mut rows: Vec<_> = report
        .copied
        .iter()
        .map(|name| (name.clone(), tr("Saved here · upload pending").into()))
        .chain(
            report
                .collisions
                .iter()
                .map(|name| (name.clone(), tr("Skipped: name already exists").into())),
        )
        .collect();
    if let Some((name, error)) = &report.stopped_at {
        rows.push((name.clone(), error.clone()));
    }
    rows.extend(
        report
            .remaining_names
            .iter()
            .map(|name| (name.clone(), tr("Not attempted").into())),
    );
    rows
}
fn result_list(ui: &mut egui::Ui, id: &'static str, rows: &[(String, String)]) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(112.0)
        .show(ui, |ui| {
            for (name, reason) in rows {
                ui.label(format!("{name} — {reason}")).on_hover_text(name);
            }
        });
}
