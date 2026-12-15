//! Step 3: run / pause / resume a migration, and the list of migrations of
//! the selected pool recorded in the cloud.
use super::state::{short_id, Step, Watched};
use crate::gui::i18n::{tr, trf};
use crate::gui::state::GuiState;
use crate::gui::task::TaskRunner;
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use crate::migration::drive_model::DriveStatus;
use crate::migration::model::MigrationStatus;
use eframe::egui;

/// Label and tone of a migration's state (discarded, complete, in progress, not started).
pub(super) fn state_label(status: &MigrationStatus) -> (&'static str, StatusTone) {
    if status.abandoned {
        (tr("Discarded"), StatusTone::Neutral)
    } else if status.complete {
        (tr("Complete"), StatusTone::Success)
    } else if status.switched > 0 || status.verified > 0 {
        (tr("In progress"), StatusTone::Info)
    } else {
        (tr("Not started"), StatusTone::Warning)
    }
}

/// A drive still needs the run phase until its new archives are ready or adopted.
fn drive_run_pending(drive: Option<&DriveStatus>) -> bool {
    drive.is_some_and(|drive| !drive.ready && drive.adopted.is_none())
}

/// Archive completion alone must not prevent resuming the drive part.
pub(super) fn can_resume(status: &MigrationStatus, drive: Option<&DriveStatus>) -> bool {
    !status.abandoned && (!status.complete || drive_run_pending(drive))
}

/// Avoid presenting archive-only completion as completion of a pending drive.
fn combined_state_label(
    status: &MigrationStatus,
    drive: Option<&DriveStatus>,
) -> (&'static str, StatusTone) {
    if !status.abandoned && status.complete && drive_run_pending(drive) {
        (tr("Archives complete; drive pending"), StatusTone::Info)
    } else {
        state_label(status)
    }
}

/// "done/total switched" progress text of a migration.
pub(super) fn progress_text(status: &MigrationStatus) -> String {
    trf(
        "{done}/{total} switched",
        &[("done", &status.switched), ("total", &status.to_move)],
    )
}

/// True when the running task is this window's run of migration `id`.
fn our_run_active(state: &GuiState, task: &TaskRunner, id: &str) -> bool {
    task.is_running() && state.migration.watched == Some(Watched::Run(id.to_string()))
}

/// Renders step 3 for the active migration: state badge, progress, and the
/// run / pause / resume controls.
pub(super) fn show(ui: &mut egui::Ui, state: &mut GuiState, task: &mut TaskRunner) {
    let Some(id) = state.migration.active_id.clone() else {
        state.migration.reset_to_plan();
        return;
    };
    let running = our_run_active(state, task, &id);
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(trf("Migration {id}", &[("id", &short_id(&id))])).strong());
        if running {
            status_badge(
                ui,
                if state.migration.pausing {
                    tr("Pausing after the archives in progress finish…")
                } else {
                    tr("Running")
                },
                StatusTone::Info,
            );
        } else if let Some(status) = state.migration.active_status() {
            let (label, tone) = combined_state_label(status, state.migration.active_drive_status());
            status_badge(ui, label, tone);
        }
        if state.migration.status_loading() {
            ui.small(tr("Loading progress from the cloud journal…"));
        }
    });

    let status = state.migration.active_status().cloned();
    match &status {
        Some(status) => {
            let fraction = if status.to_move == 0 {
                1.0
            } else {
                status.switched as f32 / status.to_move as f32
            };
            ui.add(
                egui::ProgressBar::new(fraction)
                    .desired_height(theme::PROGRESS_BAR_HEIGHT)
                    .text(progress_text(status)),
            );
            ui.horizontal_wrapped(|ui| {
                status_badge(
                    ui,
                    &trf("{n} verified", &[("n", &status.verified)]),
                    StatusTone::Neutral,
                );
                status_badge(
                    ui,
                    &trf("{n} lost", &[("n", &status.lost.len())]),
                    if status.lost.is_empty() {
                        StatusTone::Neutral
                    } else {
                        StatusTone::Error
                    },
                );
                if status.failed_unknown > 0 {
                    status_badge(
                        ui,
                        &trf("{n} unknown (retry)", &[("n", &status.failed_unknown)]),
                        StatusTone::Warning,
                    );
                }
            });
            if !status.failures.is_empty() {
                egui::CollapsingHeader::new(tr("Provider failure causes (first cause retained)"))
                    .id_salt("migration-provider-failures")
                    .show(ui, |ui| {
                        for cause in &status.failures {
                            ui.monospace(cause.to_string());
                        }
                        theme::hint(ui, tr("Unknown writes are not automatically re-sent. A later pause/stop does not replace these causes."));
                    });
            }
            if !status.pcs.is_empty() {
                theme::hint(
                    ui,
                    &trf("Worked on by: {pcs}", &[("pcs", &status.pcs.join(", "))]),
                );
            }
        }
        None => theme::hint(
            ui,
            state
                .migration
                .status_error
                .as_deref()
                .unwrap_or(tr("Loading progress from the cloud journal…")),
        ),
    }
    let drive = state.migration.active_drive_status().cloned();
    if let Some(drive) = &drive {
        super::drive_part::progress(ui, drive);
    }
    if running {
        if let Some(current) = task.current_task() {
            super::transfer_view::show(ui, state, &current.progress.storage_traffic);
        }
        if let Some(line) = task.logs().last() {
            theme::hint(ui, &line.text);
        }
    } else if let Some(previous) =
        super::transfer_view::last_task(task, super::state::RUN_TASK, &id)
    {
        theme::hint(ui, tr("Last run on this PC"));
        super::transfer_view::show(ui, state, &previous.progress.storage_traffic);
    }

    // Resume continues this same migration. It has the guards Start has (a
    // plan never started must still match the pool and fit the space), and
    // asks for an acknowledgement when the pool changed since it was started.
    let gate = status
        .as_ref()
        .map(|s| super::intent_view::gate_for(state, s, drive.as_ref()));
    if !running {
        if let (Some(gate), Some(s)) = (&gate, &status) {
            super::intent_view::resume_panel(
                ui,
                &mut state.migration,
                gate,
                &id,
                s,
                drive.as_ref(),
            );
        }
    }
    let idle = !task.is_running();
    if !running {
        if let Some(reason) = gate.as_ref().and_then(|g| {
            super::intent_view::resume_wait_reason(&state.migration, g, &id, idle)
        }) {
            super::intent_view::tone_label(ui, StatusTone::Warning, &reason);
        }
    }
    let resumable = state.migration.status_error.is_none()
        && status.as_ref().is_some_and(|s| can_resume(s, drive.as_ref()));
    ui.horizontal_wrapped(|ui| {
        if running {
            if ui
                .add_enabled(!state.migration.pausing, egui::Button::new(tr("Pause")))
                .on_hover_text(tr("Stops cleanly after the current entry. Resume later from any PC."))
                .clicked()
            {
                if let Err(error) = state.migration.request_pause() {
                    state.migration.error = Some(error);
                }
            }
        } else {
            let may_resume = gate.as_ref().map_or(idle && resumable, |g| {
                super::intent_view::resume_enabled(&state.migration, g, &id, idle)
            });
            let mut resume = theme::primary_button(ui, may_resume, tr("Resume"));
            if let Some(reason) = gate.as_ref().and_then(|g| g.blocked.as_deref()) {
                resume = resume.on_disabled_hover_text(reason);
            }
            if resume.clicked() {
                if let Err(error) = state.migration.start_run(task, &state.settings.rclone, &id) {
                    state.migration.error = Some(error);
                }
            }
            ui.checkbox(&mut state.migration.take_over, tr("Take over work of a stopped PC"))
                .on_hover_text(tr("Use only if the other PC crashed or was turned off. Its unfinished claims otherwise expire after 2 hours."));
        }
        if let Some(drive) = &drive {
            let label = if drive.adopted.is_some() {
                tr("Drive adopted…")
            } else {
                tr("Adopt drive…")
            };
            if ui
                .button(label)
                .on_hover_text(tr("Switch the drive to the migrated layout on every PC."))
                .clicked()
            {
                state.migration.step = Step::Adopt;
            }
        }
        let lost = state.migration.active_lost().len();
        if ui
            .add_enabled(lost > 0, egui::Button::new(trf("Lost files ({n})", &[("n", &lost)])))
            .clicked()
        {
            state.migration.step = Step::Lost;
        }
        if ui
            .add_enabled(
                !state.migration.status_loading(),
                egui::Button::new(tr("Refresh")),
            )
            .clicked()
        {
            state.migration.forget_failed_briefs();
            state.migration.start_status(&state.settings.rclone);
        }
        let complete = status.as_ref().is_some_and(|s| s.complete && !s.abandoned);
        if ui
            .add_enabled(complete, egui::Button::new(tr("Clean up")))
            .on_hover_text(tr("After completion: free the space of the replaced originals and of partial copies (quarantine first, permanent deletion after a grace period)."))
            .clicked()
        {
            state.migration.step = Step::Cleanup;
        }
        if status.as_ref().is_some_and(|s|s.abandoned) && ui.add_enabled(!running,egui::Button::new(tr("Discard unused NEW copies"))).clicked() {
            state.migration.step=Step::DiscardCopies;
        }
        if ui.button(tr("Back to plan")).clicked() {
            state.migration.reset_to_plan();
        }
    });
    if !running {
        // Speed tuning of the next run: rarely needed, so folded.
        egui::CollapsingHeader::new(tr("Run speed options"))
            .id_salt("migration-run-speed")
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let hint = tr("How many archives migrate at the same time (1 = one after another). Each one also uses the pool's workers, so higher values mean more simultaneous transfers.");
                    ui.label(tr("Archives at once")).on_hover_text(hint);
                    ui.add(
                        egui::DragValue::new(&mut state.migration.parallel.0)
                            .range(1..=crate::migration::execute::MAX_PARALLEL),
                    )
                    .on_hover_text(hint);
                    let hint = tr("Slow run: shards moved at once (archives then one at a time). 0 = the pool's workers.");
                    ui.label(tr("Shards at once")).on_hover_text(hint);
                    ui.add(egui::DragValue::new(&mut state.migration.transfers).range(0..=256))
                        .on_hover_text(hint);
                    let hint = tr("Bandwidth limit of the whole run, rclone --bwlimit syntax with timetables, e.g. 10M or 01:00,20M 08:00,2M. Empty = no limit.");
                    ui.label(tr("Bandwidth")).on_hover_text(hint);
                    ui.add(
                        egui::TextEdit::singleline(&mut state.migration.bwlimit)
                            .hint_text("01:00,20M 08:00,2M")
                            .desired_width(160.0),
                    )
                    .on_hover_text(hint);
                });
            });
    }
    if running {
        super::live_controls::show(ui, &mut state.migration, &id);
    }
    if drive.is_none() {
        theme::hint(
            ui,
            tr("No drive part: this pool has no drive, or it was left out of the plan."),
        );
    }
}

/// Height factor of the existing-migrations list.
const EXISTING_SCALE: f32 = 3.0;

/// Migrations of the selected pool found in the cloud.
pub(super) fn existing(ui: &mut egui::Ui, state: &mut GuiState, task: &mut TaskRunner) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(tr("Existing migrations"));
        let loading = state.migration.status_loading();
        if ui
            .add_enabled(
                !loading && !state.migration.pool.is_empty(),
                egui::Button::new(tr("Refresh")),
            )
            .clicked()
        {
            state.migration.forget_failed_briefs();
            state.migration.start_status(&state.settings.rclone);
        }
    });
    if let Some(error) = &state.migration.status_error {
        ui.colored_label(ui.visuals().warn_fg_color, error);
    }
    if state.migration.statuses.is_empty() {
        theme::hint(
            ui,
            tr("No migration of this pool is recorded in the cloud."),
        );
        return;
    }
    let idle = !task.is_running();
    let rows = state.migration.statuses.clone();
    // The same resume guards as the run step, per row.
    let gates: Vec<_> = rows
        .iter()
        .map(|status| {
            let drive = state.migration.drive_statuses.get(&status.migration_id);
            super::intent_view::gate_for(state, status, drive)
        })
        .collect();
    // Three times the rows' height (and cap): one or two migrations in a
    // one-line box were hard to read.
    let height = (EXISTING_SCALE * (rows.len() as f32 * (theme::ROW_HEIGHT + 4.0) + 40.0))
        .min(EXISTING_SCALE * theme::list_height(ui.ctx().content_rect().height()));
    let size = egui::vec2(ui.available_width(), height);
    let mut action: Option<(u8, String)> = None;
    theme::fixed_pane_wide(ui, "migration-existing", size, |ui| {
        egui::Grid::new("migration-existing-grid")
            .striped(true)
            .num_columns(6)
            .show(ui, |ui| {
                for head in [
                    tr("Id"),
                    tr("Created"),
                    tr("Progress"),
                    tr("Lost"),
                    tr("State"),
                    "",
                ] {
                    ui.strong(head);
                }
                ui.end_row();
                for (status, gate) in rows.iter().zip(&gates) {
                    ui.monospace(short_id(&status.migration_id))
                        .on_hover_text(&status.migration_id);
                    ui.label(format!(
                        "{} · {}",
                        status.created_by,
                        crate::gui::i18n::relative_age(status.created_unix)
                    ));
                    let drive = state.migration.drive_statuses.get(&status.migration_id);
                    match drive {
                        Some(drive) => ui.label(format!(
                            "{} · {}",
                            progress_text(status),
                            super::drive_part::drive_state(drive).0
                        )),
                        None => ui.label(progress_text(status)),
                    };
                    ui.label(status.lost.len().to_string());
                    let (label, tone) = combined_state_label(status, drive);
                    status_badge(ui, label, tone);
                    ui.horizontal(|ui| {
                        let enabled = super::intent_view::resume_enabled(
                            &state.migration,
                            gate,
                            &status.migration_id,
                            idle,
                        );
                        let mut resume =
                            ui.add_enabled(enabled, egui::Button::new(tr("Resume")));
                        if let Some(reason) = &gate.blocked {
                            resume = resume.on_disabled_hover_text(reason.as_str());
                        } else if gate.needs_ack {
                            resume = resume.on_disabled_hover_text(tr("The pool changed since this plan. Open the migration to review the change first."));
                        }
                        if resume.clicked() {
                            action = Some((0, status.migration_id.clone()));
                        }
                        if status.abandoned && ui.add_enabled(idle,egui::Button::new(tr("Discard unused NEW copies"))).clicked() {
                            action=Some((3,status.migration_id.clone()));
                        }
                        if ui.button(tr("Open")).clicked() {
                            action = Some((1, status.migration_id.clone()));
                        }
                        if ui
                            .add_enabled(
                                idle && !status.abandoned,
                                egui::Button::new(tr("Discard")),
                            )
                            .clicked()
                        {
                            action = Some((2, status.migration_id.clone()));
                        }
                    });
                    ui.end_row();
                }
            });
    });
    let rclone = state.settings.rclone.clone();
    let result = match action {
        Some((0, id)) => state.migration.start_run(task, &rclone, &id),
        Some((1, id)) => {
            state.migration.open(&id);
            Ok(())
        }
        Some((3,id))=>{state.migration.open(&id);state.migration.step=Step::DiscardCopies;Ok(())}
        Some((_, id)) => state.migration.start_abandon(task, &rclone, &id),
        None => Ok(()),
    };
    if let Err(error) = result {
        state.migration.error = Some(error);
    }
}
