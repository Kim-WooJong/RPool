//! Storage › Account changes › Pool change migration: plan what moves when
//! a pool's accounts or coding change, review it, run it (pause / resume
//! from any PC), adopt the migrated drive, clean up replaced data and list the
//! files that cannot be recovered. A single workflow strip (flow_view) shows
//! where the migration is and what is next; the review step compares
//! strategies (review_panel, strategy_view) and folds the technical details. Mirrors
//! `rpool pool migrate plan|run|status|adopt|lost|abandon|retire|restore`.
mod adopt_step;
pub(crate) mod cleanup_state;
mod cleanup_step;
#[cfg(test)]
pub(crate) mod cleanup_tests;
mod disk_change;
mod drive_part;
mod discard_copies;
mod flow_view;
mod intent_view;
mod live_controls;
mod lost;
mod plan_step;
mod review_panel;
mod review_step;
mod run_step;
pub(crate) mod state;
mod strategy_view;
#[cfg(test)]
pub(crate) mod tests;
mod transfer_view;

pub(crate) use state::MigrationForm;

use crate::gui::i18n::tr;
use crate::gui::state::GuiState;
use crate::gui::task::TaskRunner;
use crate::gui::theme;
use eframe::egui;
use state::Step;

/// Migration wizard card on the Account changes section: polls background
/// work and the watched task, refreshes the status list, shows the steps bar
/// and the current step (plus existing migrations on the plan step).
pub(crate) fn card(ui: &mut egui::Ui, state: &mut GuiState, task: &mut TaskRunner) {
    let form = &mut state.migration;
    if form.pool.is_empty() {
        if let Some(first) = state.pool_names.first() {
            form.select_pool(&first.clone());
        }
    }
    form.watch_task(task);
    let busy = form.poll() | form.cleanup.poll() | form.discard_copies.poll();
    if form.status_due(std::time::Instant::now()) {
        form.start_status(&state.settings.rclone);
    }
    // Frozen plan facts of the recorded migrations, for the resume checks.
    form.start_briefs_if_needed(&state.settings.rclone);
    if busy || matches!(form.step, Step::Run | Step::Adopt) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
    }

    theme::card_section(
        ui,
        tr("Pool change migration"),
        Some(tr("Choose what moves, copy and verify, adopt the drive, then clean up. Progress is kept in the cloud so any PC can resume. Nothing is deleted until you clean up.")),
        |_| {},
        |ui| {
            // One strip: where you are in the safe order, what is next and why
            // something is blocked (replaces the old seven step labels).
            if state.migration.step != Step::DiscardCopies {
                flow_view::show(ui, state, task.is_running());
            }
            if let Some(error) = &state.migration.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            if let Some(notice) = &state.migration.notice {
                ui.label(notice);
            }
            match state.migration.step {
                Step::Plan => plan_step::show(ui, state, task),
                Step::Review => review_step::show(ui, state, task),
                Step::Run => run_step::show(ui, state, task),
                Step::Adopt => adopt_step::show(ui, state, task),
                Step::Lost => lost::show(ui, state),
                Step::Cleanup => cleanup_step::show(ui, state, task),
                Step::DiscardCopies => discard_copies::show(ui, state, task),
            }
            if matches!(state.migration.step, Step::Plan) {
                ui.separator();
                run_step::existing(ui, state, task);
            }
        },
    );
}
