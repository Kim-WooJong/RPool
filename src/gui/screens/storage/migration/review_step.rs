//! Step 2: what the plan moves, how much and how long, and whether it fits.
//! The decision numbers, checks and the comparison come first (review_panel);
//! the full technical summary and the drive part are folded under Plan
//! details. Start says why it is disabled.
use super::state::{self, short_id, Step};
use crate::gui::i18n::{tr, trf};
use crate::gui::state::GuiState;
use crate::gui::task::TaskRunner;
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use crate::migration::model::Plan;
use crate::presentation::format_bytes;
use eframe::egui;

mod space;

/// Label, tone of the quota verdict.
pub(super) fn quota_verdict(quota_ok: Option<bool>) -> (&'static str, StatusTone) {
    match quota_ok {
        Some(true) => (tr("Fits the free space"), StatusTone::Success),
        Some(false) => (tr("Does not fit the free space"), StatusTone::Error),
        None => (tr("Free space unknown"), StatusTone::Neutral),
    }
}

/// Count badges and the size / ETA / quota grid of a plan, plus its notes.
pub(super) fn summary(ui: &mut egui::Ui, plan: &Plan) {
    let c = &plan.counts;
    ui.horizontal_wrapped(|ui| {
        status_badge(
            ui,
            &trf("{n} unaffected", &[("n", &c.unaffected)]),
            StatusTone::Neutral,
        );
        status_badge(
            ui,
            &trf("{n} relocate", &[("n", &c.relocate)]),
            StatusTone::Info,
        );
        status_badge(
            ui,
            &trf("{n} re-encode", &[("n", &c.reencode)]),
            StatusTone::Info,
        );
        status_badge(
            ui,
            &trf("{n} lost", &[("n", &c.lost)]),
            if c.lost > 0 {
                StatusTone::Error
            } else {
                StatusTone::Neutral
            },
        );
        status_badge(
            ui,
            &trf("{n} unknown", &[("n", &c.unknown)]),
            if c.unknown > 0 {
                StatusTone::Warning
            } else {
                StatusTone::Neutral
            },
        );
    });
    egui::Grid::new("migration-review-grid")
        .num_columns(2)
        .spacing([16.0, 6.0])
        .show(ui, |ui| {
            ui.label(tr("Download"));
            ui.label(format_bytes(plan.download_bytes));
            ui.end_row();
            ui.label(tr("Upload"));
            ui.label(format_bytes(plan.upload_bytes));
            ui.end_row();
            ui.label(tr("New cloud space"));
            ui.label(format_bytes(plan.new_storage_bytes))
                .on_hover_text(tr(
                    "Originals are kept until retired, so this is extra space.",
                ));
            ui.end_row();
            ui.label(tr("Estimated time"));
            ui.label(state::format_eta(plan.estimated_seconds));
            ui.end_row();
            ui.label(tr("Speeds used"));
            ui.label(match (plan.download_mib_s, plan.upload_mib_s) {
                (None, None) => tr("unknown").to_string(),
                (d, u) => format!(
                    "↓ {} / ↑ {} MiB/s",
                    d.map_or("?".into(), |v| format!("{v:.1}")),
                    u.map_or("?".into(), |v| format!("{v:.1}"))
                ),
            });
            ui.end_row();
            ui.label(tr("Quota"));
            let (label, tone) = quota_verdict(plan.quota_ok);
            status_badge(ui, label, tone);
            ui.end_row();
        });
    if let Some(preview) = &plan.storage_preview {
        space::show(ui, preview);
    }
    for note in &plan.notes {
        theme::hint(ui, &format!("• {note}"));
    }
}

/// Renders step 2: the decision panel, why Start is disabled when it is, the
/// Start / Lost files / Discard / Back buttons, then the folded plan details;
/// falls back to the plan step without a plan.
pub(super) fn show(ui: &mut egui::Ui, state: &mut GuiState, task: &mut TaskRunner) {
    let Some(plan) = state.migration.plan.clone() else {
        state.migration.reset_to_plan();
        return;
    };
    ui.label(
        egui::RichText::new(trf(
            "Plan {id} for pool '{pool}'",
            &[("id", &short_id(&plan.migration_id)), ("pool", &plan.pool)],
        ))
        .strong(),
    );
    let stale_placement = state
        .pool_definitions
        .get(&plan.pool)
        .is_some_and(|saved| saved.placement != plan.target.placement);
    if stale_placement {
        let (_, color) = theme::warning_colors(ui.visuals().dark_mode);
        ui.colored_label(color, tr("The pool placement changed after this plan was made. Make a new plan to use the saved placement."));
    }
    let drive = state.migration.drive_plan.clone();
    // What the plan really does, the checks before starting (pool still
    // matches, skipped files acknowledged) and the comparison with the
    // previous plan. They add to the guards below; none replaces one.
    let facts = state
        .migration
        .review_facts()
        .unwrap_or_else(|| super::disk_change::PlanFacts::from_plan(&plan));
    let checks = super::review_panel::show(ui, state, &plan, &facts, drive.as_ref());
    if checks.left_review {
        return;
    }
    let idle = !task.is_running();
    let movable = plan.counts.relocate + plan.counts.reencode;
    let drive_quota = drive.as_ref().and_then(|d| d.quota_ok);
    let lost = state.migration.active_lost().len();
    // Every condition of the Start button, with its reason. Start is enabled
    // only when the list is empty; the conditions are the ones Start always had.
    let mut reasons: Vec<String> = Vec::new();
    if !idle {
        reasons.push(tr("Another task is running on this PC. Wait until it finishes.").to_string());
    }
    // A drive part runs even when nothing moves: it freezes the drive for
    // the adoption.
    if movable == 0 && drive.is_none() {
        reasons.push(tr("Nothing needs to move for this pool.").to_string());
    }
    if let Err(error) = crate::migration::plan::ensure_complete(&plan) {
        reasons.push(trf(
            "The plan is incomplete: {error}",
            &[("error", &format!("{error:#}"))],
        ));
    }
    if plan.quota_ok == Some(false) || drive_quota == Some(false) {
        reasons.push(tr("The plan does not fit the free space. Free space or add an account, then plan again.").to_string());
    }
    if stale_placement {
        reasons.push(tr("The pool placement changed after this plan was made. Make a new plan to use the saved placement.").to_string());
    }
    if checks.blocked {
        reasons.push(tr("The pool no longer matches this plan: go back and create a new plan.").to_string());
    }
    if checks.ack_missing {
        reasons.push(tr("Tick the acknowledgement about skipped files above.").to_string());
    }
    let can_start = reasons.is_empty();
    ui.add_space(4.0);
    if can_start {
        super::intent_view::tone_label(
            ui,
            StatusTone::Success,
            tr("Nothing blocks starting. Nothing changes until you press Start migration; originals are kept."),
        );
    } else {
        ui.label(egui::RichText::new(tr("Start is disabled because:")).strong());
        for reason in &reasons {
            super::intent_view::check_row(ui, StatusTone::Warning, reason);
        }
    }
    ui.horizontal_wrapped(|ui| {
        if theme::primary_button(ui, can_start, tr("Start migration")).clicked() {
            let id = plan.migration_id.clone();
            if let Err(error) = state.migration.start_run(task, &state.settings.rclone, &id) {
                state.migration.error = Some(error);
            }
        }
        if lost > 0
            && ui
                .button(trf("Lost files ({n})", &[("n", &lost)]))
                .clicked()
        {
            state.migration.step = Step::Lost;
        }
        if theme::danger_button(ui, idle, tr("Discard"))
            .on_hover_text(tr(
                "Marks this migration abandoned in the cloud. Nothing is deleted.",
            ))
            .clicked()
        {
            let id = plan.migration_id.clone();
            if let Err(error) = state
                .migration
                .start_abandon(task, &state.settings.rclone, &id)
            {
                state.migration.error = Some(error);
            }
        }
        if ui.button(tr("Back")).clicked() {
            // The plan stays recorded in the cloud and in memory, to compare
            // with the next one.
            state.migration.back_to_plan_keeping();
        }
    });
    // The technical summary: counts, transfer sizes, speeds, quota, the
    // per-account space table, plan notes and the drive part.
    egui::CollapsingHeader::new(tr("Plan details"))
        .id_salt("migration-review-details")
        .show(ui, |ui| {
            summary(ui, &plan);
            match &drive {
                Some(drive) => super::drive_part::review(ui, drive),
                None => theme::hint(
                    ui,
                    tr("No drive part: this pool has no drive, or it was left out of the plan."),
                ),
            }
        });
}
