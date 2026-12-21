//! Read-only conflict preview and one confirmed mount request.
use crate::drive_history::conflict_resolution::{self, Preview, Receipt};
use crate::gui::i18n::{tr, trf};
use crate::mount::peer_projection::Conflict;
use crate::presentation::format_bytes;
use eframe::egui;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;

type Response<T> = Receiver<Result<T, String>>;

#[derive(Debug)]
enum Phase {
    Loading(Response<Preview>),
    Review(Preview),
    Applying(Response<Receipt>),
    Finished(String),
}

#[derive(Debug)]
struct Job {
    pool: String,
    group: Arc<Conflict>,
    acknowledged: bool,
    phase: Phase,
}

#[derive(Debug, Default)]
pub(crate) struct Resolution(Option<Job>);

impl Resolution {
    pub(super) fn busy(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|job| !matches!(job.phase, Phase::Finished(_)))
    }

    pub(super) fn start(
        &mut self,
        ctx: &egui::Context,
        pool: String,
        group: Arc<Conflict>,
        id: String,
    ) {
        if self.busy() {
            return;
        }
        let source = pool.clone();
        let listed = group.clone();
        let phase = match super::super::drive_drop::background(ctx, move || {
            let preview = conflict_resolution::preview(&source, &listed.path, &id)?;
            let plan = &preview.plan;
            // The clicked revision may still exist even after a third PC joined.
            // Never substitute a different set of aliases for the one shown.
            anyhow::ensure!(
                plan.path == listed.path
                    && plan.selected == id
                    && plan.candidates.len() == listed.branches.len()
                    && listed.branches.iter().all(|branch| {
                        plan.candidates.iter().any(|candidate| {
                            candidate.id == branch.revision
                                && candidate.worker == branch.worker
                                && Some(&candidate.display_path) == branch.file.as_ref()
                        })
                    }),
                "{}",
                tr("The conflict changed. Check the current versions and preview again.")
            );
            Ok(preview)
        }) {
            Ok(rx) => Phase::Loading(rx),
            Err(error) => Phase::Finished(error.to_string()),
        };
        self.0 = Some(Job {
            pool,
            group,
            acknowledged: false,
            phase,
        });
    }

    /// A background listing can change while the dialog is open. Disarm the
    /// choice; never silently update its candidates or interrupt an apply.
    pub(super) fn observe(&mut self, pool: &str, current: Option<&Conflict>) {
        if let Some(job) = &mut self.0 {
            if job.pool == pool
                && matches!(job.phase, Phase::Loading(_) | Phase::Review(_))
                && Some(job.group.as_ref()) != current
            {
                job.phase = Phase::Finished(
                    tr("The conflict changed. Check the current versions and preview again.").into(),
                );
            }
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        pool: &str,
    ) -> Option<(String, bool, String)> {
        let job = self.0.as_mut()?;
        let refresh = match &job.phase {
            Phase::Loading(rx) => {
                match rx.try_recv() {
                    Ok(Ok(preview)) => job.phase = Phase::Review(preview),
                    Ok(Err(error)) => job.phase = Phase::Finished(error),
                    Err(TryRecvError::Disconnected) => {
                        job.phase = Phase::Finished(tr("No conflict preview was received.").into())
                    }
                    Err(TryRecvError::Empty) => (),
                }
                None
            }
            Phase::Applying(rx) => match rx.try_recv() {
                Err(TryRecvError::Empty) => None,
                result => {
                    let success = matches!(&result, Ok(Ok(_)));
                    let message = match result {
                        Ok(Ok(receipt)) => format!(
                            "{}\n{}",
                            trf(
                                "Saved /{path} on this PC. Publication has not been confirmed.",
                                &[("path", &receipt.path)],
                            ),
                            receipt.revision
                        ),
                        Ok(Err(error)) => error,
                        _ => tr("Resolution result not confirmed; refresh before retrying.").into(),
                    };
                    job.phase = Phase::Finished(message.clone());
                    Some((job.pool.clone(), success, message))
                }
            },
            _ => None,
        };
        if job.pool != pool {
            if !matches!(job.phase, Phase::Applying(_)) {
                self.0 = None;
            }
            return refresh;
        }
        let title = tr("Use selected version as canonical…");
        let ((apply, close), dismissed) = super::confirm_modal(
            ctx,
            "resolve-file-conflict",
            title,
            580.0,
            |ui| match &job.phase {
                Phase::Loading(_) => {
                    ui.spinner();
                    ui.label(tr("Reading conflict candidates…"));
                    (false, ui.button(tr("Cancel")).clicked())
                }
                Phase::Applying(_) => {
                    ui.spinner();
                    ui.label(tr("Verifying all edits before saving the reviewed resolution…"));
                    (false, false)
                }
                Phase::Finished(message) => {
                    ui.label(message);
                    (false, ui.button(tr("Close")).clicked())
                }
                Phase::Review(preview) => {
                    ui.label(format!("{}:/{}", job.pool, preview.plan.path));
                    ui.label(trf(
                        "{n} published edits. A later offline edit can reopen the conflict.",
                        &[("n", &preview.plan.candidates.len())],
                    ));
                    ui.label(tr("The selected content becomes a new version. Earlier versions remain subject to the pool retention policy."));
                    egui::ScrollArea::vertical()
                        .max_height(230.0)
                        .show(ui, |ui| {
                            for path in &job.group.originals {
                                ui.weak(trf("Common original: {path}", &[("path", path)]));
                            }
                            for candidate in &preview.plan.candidates {
                                let chosen = candidate.id == preview.plan.selected;
                                ui.label(format!(
                                    "{} · {} · {}",
                                    if chosen {
                                        tr("Use as canonical")
                                    } else {
                                        tr("Keep in version history")
                                    },
                                    candidate.worker,
                                    format_bytes(candidate.size)
                                ));
                                ui.label(format!("/{}", candidate.display_path));
                                ui.monospace(&candidate.id);
                            }
                        });
                    ui.label(tr("Unselected copies can become eligible for cleanup as soon as the resolution is recorded. Save important copies first."));
                    ui.checkbox(
                        &mut job.acknowledged,
                        tr("I have saved any copies I need outside version history."),
                    );
                    ui.horizontal_wrapped(|ui| {
                        (
                            ui.add_enabled(
                                job.acknowledged,
                                egui::Button::new(tr("Confirm canonical version")),
                            ).clicked(),
                            ui.button(tr("Leave conflict open")).clicked(),
                        )
                    })
                    .inner
                }
            },
        );
        if apply && job.acknowledged && !dismissed {
            if let Phase::Review(preview) = &job.phase {
                let preview = preview.clone();
                let pool = job.pool.clone();
                job.phase = match super::super::drive_drop::background(ctx, move || {
                    conflict_resolution::resolve(
                        &pool,
                        &preview.plan.path,
                        &preview.plan.selected,
                        &preview.confirm,
                    )
                }) {
                    Ok(rx) => Phase::Applying(rx),
                    Err(error) => Phase::Finished(error.to_string()),
                };
            }
        } else if (close || dismissed) && !matches!(job.phase, Phase::Applying(_)) {
            self.0 = None;
        }
        refresh
    }
}
