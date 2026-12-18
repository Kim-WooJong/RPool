//! Explicitly open or close an Explorer-only workspace. Never mount a drive.
use super::{drive_drop::background, history::confirm_modal};
use crate::drive_history::app_session::Worker;
use crate::gui::i18n::{tr, trf};
use crate::gui::screens::storage::mount::MountForm;
use crate::gui::settings::{GuiSettings, MountProfile};
use crate::gui::widgets::{status_badge, StatusTone};
use eframe::egui;
use std::ffi::OsString;
use std::path::Path;
use std::sync::mpsc::{Receiver, TryRecvError};

struct Review {
    pool: String,
    original: MountProfile,
    draft: MountProfile,
    error: Option<String>,
}
struct Run {
    pool: String,
    profile: MountProfile,
    original: MountProfile,
    starting: Option<Receiver<Result<Worker, String>>>,
    child: Option<Worker>,
    closing: bool,
}

#[derive(Default)]
pub(crate) struct Panel {
    run: Option<Run>,
    review: Option<Review>,
    notice: Option<String>,
}
impl std::fmt::Debug for Panel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workspace")
            .field("active", &self.busy())
            .finish()
    }
}

impl Panel {
    pub(crate) fn busy(&self) -> bool {
        self.run.is_some()
    }
    pub(crate) fn cancel_review(&mut self) {
        self.review = None;
    }
    pub(crate) fn owns(&self, pool: &str) -> bool {
        self.run.as_ref().is_some_and(|r| r.pool == pool)
    }
    pub(crate) fn stop(&mut self) {
        if let Some(run) = &mut self.run {
            run.closing = true;
            if let Some(child) = &mut run.child {
                child.stop();
            }
        }
    }
    pub(crate) fn poll(
        &mut self,
        mount: &mut MountForm,
        settings: &mut GuiSettings,
    ) -> Option<String> {
        let run = self.run.as_mut()?;
        let pool = run.pool.clone();
        if let Some(start) = &run.starting {
            match start.try_recv() {
                Err(TryRecvError::Empty) => return None,
                Ok(Ok(mut child)) => {
                    if run.closing {
                        child.stop();
                    }
                    run.child = Some(child);
                    run.starting = None;
                }
                error => {
                    self.notice = Some(match error {
                        Ok(Err(text)) => text,
                        _ => tr(
                            "Workspace startup failed. Check the local folder and pool connection.",
                        )
                        .into(),
                    });
                    self.run = None;
                    return Some(pool);
                }
            }
        }
        let child = run.child.as_mut()?;
        let ready = child.ready();
        match child.poll() {
            Ok(Some(success)) => {
                if self.notice.is_none() {
                    self.notice = Some(if success {
                        tr("Workspace closed. Pending files stay on this PC until the next sync.")
                    } else {
                        tr("Workspace startup failed. Check the local folder and pool connection.")
                    }.into());
                }
                self.run = None;
                Some(pool)
            }
            Ok(None) if ready != child.ready() => {
                // Do not retain a rejected path or overwrite an edit made
                // while discovery and the first metadata pull were running.
                let stored = if mount.explorer_profile(&pool, settings) != run.original {
                    Err(
                        tr("The selection, version or workspace changed. Select the file again.")
                            .to_owned(),
                    )
                } else {
                    mount.save_explorer_profile(&pool, &run.profile, settings)
                };
                if let Err(error) = stored {
                    self.notice = Some(error);
                    self.stop();
                }
                Some(pool)
            }
            Ok(None) => None,
            Err(error) => {
                self.notice = Some(error.to_string());
                self.stop();
                Some(pool)
            }
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        pool: &str,
        mount: &mut MountForm,
        settings: &mut GuiSettings,
        mounted: bool,
        busy: bool,
    ) -> bool {
        let mut block = false;
        ui.horizontal_wrapped(|ui| {
            if let Some(run) = &self.run {
                let ready = run.child.as_ref().is_some_and(Worker::ready);
                let closing = run.closing || run.child.as_ref().is_some_and(Worker::stopping);
                block = run.pool == pool && (!ready || closing);
                if ready {
                    status_badge(ui, tr("In-app workspace"), StatusTone::Success);
                } else {
                    ui.spinner();
                    ui.label(if closing {
                        tr("Closing workspace…")
                    } else {
                        tr("Opening workspace…")
                    });
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(200));
                }
                ui.strong(&run.pool).on_hover_text(&run.profile.workspace);
                budget(ui, &run.profile);
                if run.profile.native_read_only {
                    ui.strong(tr("Read only"));
                }
                if ui
                    .add_enabled(!closing && !busy, egui::Button::new(tr("Close workspace")))
                    .clicked()
                {
                    block = run.pool == pool;
                    self.stop();
                }
            } else if !pool.is_empty() && !mounted {
                let profile = mount.explorer_profile(pool, settings);
                if ui
                    .add_enabled(!busy, egui::Button::new(tr("Open workspace…")))
                    .clicked()
                {
                    self.review = Some(Review {
                        pool: pool.into(),
                        original: profile.clone(),
                        draft: profile.clone(),
                        error: None,
                    });
                }
                ui.weak(tr("No OS mount required"));
                budget(ui, &profile);
            }
        });
        if let Some(notice) = self.notice.as_deref() {
            let dismiss = ui
                .horizontal_wrapped(|ui| {
                    ui.label(notice);
                    ui.small_button("×").on_hover_text(tr("Close")).clicked()
                })
                .inner;
            if dismiss {
                self.notice = None;
            }
        }
        let Some(review) = &mut self.review else {
            return block;
        };
        if pool != review.pool || mounted || busy {
            self.review = None;
            return block;
        }
        let ((start, cancel), dismiss) = confirm_modal(
            ui.ctx(),
            "app-workspace",
            tr("Open workspace…"),
            520.0,
            |ui| {
                ui.strong(pool);
                ui.label(tr("Use the same local cache and pending files as Drive. No drive letter, mount folder or OS driver is needed."));
                ui.separator();
                let draft = &mut review.draft;
                ui.label(tr("Workspace"));
                if review.original.workspace.trim().is_empty() {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut draft.workspace)
                                .desired_width((ui.available_width() - 90.0).max(80.0)),
                        );
                        if ui.button(tr("Browse…")).clicked() {
                            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                                draft.workspace = path.display().to_string();
                            }
                        }
                    });
                    ui.weak(tr(
                        "Choose an empty local folder or this pool's existing workspace.",
                    ));
                } else {
                    ui.monospace(&draft.workspace);
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label(tr("Clean shard cache"));
                    ui.add(
                        egui::DragValue::new(&mut draft.cache.shard_gib)
                            .range(1..=1048576)
                            .suffix(" GiB"),
                    );
                    ui.label(tr("Pending write limit"));
                    ui.add(
                        egui::DragValue::new(&mut draft.cache.spool_gib)
                            .range(1..=1048576)
                            .suffix(" GiB"),
                    );
                });
                ui.label(if draft.native_read_only { tr("Read only") } else {
                tr("Opening resumes background uploads and sync. Cache limits are shared with Drive and saved on this PC.")
            });
                if let Some(message) = &review.error {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                }
                ui.horizontal(|ui| {
                    (
                        ui.add_enabled(
                            Path::new(draft.workspace.trim()).is_absolute(),
                            egui::Button::new(tr("Open")),
                        )
                        .clicked(),
                        ui.button(tr("Cancel")).clicked(),
                    )
                })
                .inner
            },
        );
        if cancel || dismiss {
            self.review = None;
        } else if start {
            match review.start(ui.ctx(), mount, settings) {
                Ok(run) => {
                    self.run = Some(run);
                    self.review = None;
                    self.notice = None;
                    return true;
                }
                Err(error) => review.error = Some(error),
            }
        }
        block
    }
}

fn budget(ui: &mut egui::Ui, profile: &MountProfile) {
    ui.weak(trf(
        "Cache {cache} GiB · Pending {pending} GiB",
        &[
            ("cache", &profile.cache.shard_gib),
            ("pending", &profile.cache.spool_gib),
        ],
    ));
}

impl Review {
    fn start(
        &mut self,
        ctx: &egui::Context,
        mount: &mut MountForm,
        settings: &mut GuiSettings,
    ) -> Result<Run, String> {
        let pool = self.pool.clone();
        if mount.explorer_profile(&pool, settings) != self.original {
            return Err(tr("Refresh").into());
        }
        let mut profile = self.draft.clone();
        profile.workspace = profile.workspace.trim().to_owned();
        if let Some(blocked) = mount.explorer_conflict(&pool, &profile.workspace) {
            return Err(blocked.message());
        }
        profile.cache.validate()?;
        let mut args: Vec<OsString> = vec![
            "--rclone".into(),
            settings.rclone.clone().into(),
            "mount".into(),
            format!("--pool={pool}").into(),
            format!("--interval-seconds={}", profile.interval_seconds).into(),
            format!("--cache-gib={}", profile.cache.shard_gib).into(),
            format!("--spool-gib={}", profile.cache.spool_gib).into(),
        ];
        if settings.workers > 0 {
            args.push(format!("--workers={}", settings.workers.clamp(1, 256)).into());
        }
        if !profile.pc_name.trim().is_empty() {
            args.push(format!("--pool-worker={}", profile.pc_name.trim()).into());
        }
        if profile.native_read_only {
            args.push("--native-read-only".into());
        }
        if profile.seek_ranged_only {
            args.push("--seek-ranged-only".into());
        } else if profile.smart_read {
            args.push("--smart-read".into());
        }
        let (target, path, read_only) = (
            pool.clone(),
            profile.workspace.clone(),
            profile.native_read_only,
        );
        let starting = background(ctx, move || {
            Worker::start(&target, Path::new(&path), read_only, &args)
        })
        .map_err(|e| e.to_string())?;
        Ok(Run {
            pool,
            profile,
            original: self.original.clone(),
            starting: Some(starting),
            child: None,
            closing: false,
        })
    }
}
