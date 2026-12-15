//! Review step panel: what the plan really does in a few numbers (data that
//! changes disk, upload, peak space, headroom, time, unknown and lost
//! entries), recommendations, the checks before starting and the comparison
//! with the previous plan. It adds to the guards of the review step and
//! replaces none of them: the pool-still-matches check, the skipped-file
//! acknowledgement and the quota verdict are computed here and enforced by
//! the Start button of the review step.
use super::disk_change::{self, ChangeIntent, Drift, PlanFacts, PlanKind};
use super::intent_view::{check_row, headroom_text, metric, size_text, tone_label, StartChecks};
use super::state::format_eta;
use crate::gui::i18n::{tr, trf};
use crate::gui::state::GuiState;
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use crate::migration::drive_model::DrivePlan;
use crate::migration::model::Plan;
use crate::presentation::format_bytes;
use eframe::egui;

fn account_list(list: &[(String, u64)]) -> String {
    list.iter()
        .map(|(name, bytes)| format!("{name} ({})", format_bytes(*bytes)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The numbers that decide between strategies, one wrapping line each.
fn numbers(ui: &mut egui::Ui, plan: &Plan, facts: &PlanFacts, drive: Option<&DrivePlan>) {
    metric(
        ui,
        tr("Stays in place"),
        &trf("{n} archive(s)", &[("n", &facts.kept)]),
        StatusTone::Neutral,
    );
    metric(
        ui,
        tr("Moved or rebuilt"),
        &trf("{n} archive(s)", &[("n", &facts.movable())]),
        StatusTone::Neutral,
    );
    let changes = match facts.logical_move_bytes {
        Some(bytes) => match facts.move_share_percent() {
            Some(percent) => trf(
                "{size} (about {percent}% of the stored data)",
                &[("size", &format_bytes(bytes)), ("percent", &percent)],
            ),
            None => format_bytes(bytes),
        },
        None => tr("unknown").to_string(),
    };
    metric(
        ui,
        tr("Data that changes disk"),
        &changes,
        StatusTone::Neutral,
    );
    let upload = match facts.upload_share_percent() {
        Some(percent) => trf(
            "{size} (about {percent}% of re-uploading everything: {full})",
            &[
                ("size", &format_bytes(facts.upload_bytes)),
                ("percent", &percent),
                ("full", &format_bytes(facts.full_reupload_bytes)),
            ],
        ),
        None => format_bytes(facts.upload_bytes),
    };
    metric(ui, tr("Upload"), &upload, StatusTone::Neutral);
    metric(
        ui,
        tr("Download"),
        &format_bytes(facts.download_bytes),
        StatusTone::Neutral,
    );
    metric(
        ui,
        tr("Peak extra space"),
        &size_text(facts.peak_extra_bytes),
        StatusTone::Neutral,
    );
    metric(
        ui,
        tr("Tightest headroom at the peak"),
        &headroom_text(facts.min_headroom),
        if facts.min_headroom.is_some_and(|h| h < 0) {
            StatusTone::Error
        } else {
            StatusTone::Neutral
        },
    );
    metric(
        ui,
        tr("Estimated time"),
        &format_eta(facts.estimated_seconds),
        if facts.estimated_seconds.is_none() {
            StatusTone::Warning
        } else {
            StatusTone::Neutral
        },
    );
    let unknown = plan.counts.unknown + drive.map_or(0, |d| d.counts.unknown);
    metric(
        ui,
        tr("Unknown entries"),
        &unknown.to_string(),
        if unknown > 0 {
            StatusTone::Warning
        } else {
            StatusTone::Neutral
        },
    );
    if unknown > 0 {
        theme::hint(ui, tr("Unknown entries could not be checked (provider error). They are retried on the next run and never counted as lost."));
    }
    let lost = facts.lost + drive.map_or(0, |d| d.counts.lost);
    metric(
        ui,
        tr("Lost files"),
        &lost.to_string(),
        if lost > 0 {
            StatusTone::Error
        } else {
            StatusTone::Neutral
        },
    );
    if !facts.leaving.is_empty() {
        metric(
            ui,
            tr("Leaving accounts"),
            &facts.leaving.join(", "),
            StatusTone::Neutral,
        );
    }
    if !facts.unreachable.is_empty() {
        metric(
            ui,
            tr("Not readable from this PC"),
            &facts.unreachable.join(", "),
            StatusTone::Warning,
        );
    }
    if !facts.receiving.is_empty() || !facts.giving.is_empty() {
        egui::CollapsingHeader::new(tr("Accounts receiving and giving data"))
            .id_salt("migration-review-flows")
            .show(ui, |ui| {
                if !facts.receiving.is_empty() {
                    metric(
                        ui,
                        tr("Receive data"),
                        &account_list(&facts.receiving),
                        StatusTone::Neutral,
                    );
                }
                if !facts.giving.is_empty() {
                    metric(
                        ui,
                        tr("Give up data"),
                        &account_list(&facts.giving),
                        StatusTone::Neutral,
                    );
                }
            });
    }
    let copy_heavy = match (facts.copy_bytes, facts.logical_move_bytes) {
        (Some(copy), Some(moved)) => copy >= moved.saturating_mul(2) && copy > 0,
        _ => false,
    };
    if copy_heavy && plan.minimal_ack.is_none() && facts.kind != PlanKind::Recode {
        theme::hint(
            ui,
            tr("A relocation writes full new copies, so more is copied than changes disk. Minimal transfer (an advanced option on the plan step) copies only what changes disk; it needs every PC upgraded and stopped."),
        );
    }
}

/// Review step: what the plan really does (checked against what the user said
/// they changed), recommendations, the checks before starting and the
/// comparison with the previous plan. Returns what the Start button needs.
pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut GuiState,
    plan: &Plan,
    facts: &PlanFacts,
    drive: Option<&DrivePlan>,
) -> StartChecks {
    ui.separator();
    ui.label(egui::RichText::new(tr("What this plan does")).strong());
    let intent = state.migration.plan_intent;
    ui.horizontal_wrapped(|ui| {
        status_badge(ui, facts.kind.label(), StatusTone::Info);
        if intent != ChangeIntent::Unspecified {
            ui.label(trf("You said: {intent}", &[("intent", &intent.label())]));
        }
    });
    if let Some(text) = disk_change::intent_mismatch(intent, facts) {
        tone_label(ui, StatusTone::Warning, &text);
    }
    numbers(ui, plan, facts, drive);

    let mut replan: Option<ChangeIntent> = None;
    for item in disk_change::recommendations(intent, facts) {
        ui.horizontal_wrapped(|ui| {
            tone_label(ui, item.tone, &item.text);
            if let Some((label, next)) = item.replan {
                if ui.button(label).clicked() {
                    replan = Some(next);
                }
            }
        });
    }

    ui.add_space(4.0);
    ui.label(egui::RichText::new(tr("Before you start")).strong());
    let saved = state.pool_definitions.get(&plan.pool);
    let drift_items = saved
        .map(|saved| disk_change::drift(saved, &plan.target))
        .unwrap_or_default();
    let blocked = saved.is_none() || drift_items.iter().any(Drift::blocking);
    if saved.is_none() {
        check_row(ui, StatusTone::Warning, tr("The saved pool or its storage paths do not match this plan. Review the original destinations before continuing."));
    } else if drift_items.is_empty() {
        check_row(
            ui,
            StatusTone::Success,
            tr("The pool still matches this plan."),
        );
    }
    for item in &drift_items {
        // A placement change has its own notice in the review step.
        if !matches!(item, Drift::Placement) {
            let tone = if item.blocking() {
                StatusTone::Error
            } else {
                StatusTone::Warning
            };
            check_row(ui, tone, &item.text());
        }
    }
    if blocked {
        check_row(
            ui,
            StatusTone::Error,
            tr("Go back and create a new plan for the pool as it is now. Starting stays disabled until then."),
        );
    }
    let (label, tone) = super::review_step::quota_verdict(plan.quota_ok);
    check_row(ui, tone, label);
    if drive.is_some_and(|d| d.quota_ok == Some(false)) {
        check_row(
            ui,
            StatusTone::Error,
            tr("The drive does not fit the free space"),
        );
    }
    if let Some(bytes) = facts.scratch_peak_bytes {
        check_row(
            ui,
            StatusTone::Neutral,
            &trf(
                "Needs up to {size} of free local disk for temporary files while it runs.",
                &[("size", &format_bytes(bytes))],
            ),
        );
    }
    check_row(
        ui,
        StatusTone::Neutral,
        tr("Originals are kept. Nothing is deleted before you clean up in the last step."),
    );
    let mut names: Vec<&String> = facts.leaving.iter().chain(&facts.unreachable).collect();
    names.sort();
    names.dedup();
    if !names.is_empty() {
        let list = names
            .iter()
            .map(|n| n.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        check_row(
            ui,
            StatusTone::Info,
            &trf(
                "Keep the old disk ({names}) connected and its account configured on this PC until clean-up has finished.",
                &[("names", &list)],
            ),
        );
    }
    let skipped = facts.lost + drive.map_or(0, |d| d.counts.lost);
    let mut ack_missing = false;
    if skipped > 0 {
        check_row(
            ui,
            StatusTone::Warning,
            &trf(
                "{n} file(s) cannot be moved and are skipped; they are listed under Lost files. Their originals stay where they are.",
                &[("n", &skipped)],
            ),
        );
        let id = plan.migration_id.clone();
        let mut acked = state.migration.ack_skipped.as_deref() == Some(id.as_str());
        if ui
            .checkbox(
                &mut acked,
                tr("I understand that these files are skipped and nothing is deleted"),
            )
            .changed()
        {
            state.migration.ack_skipped = acked.then_some(id);
        }
        ack_missing = !acked;
    }
    check_row(
        ui,
        StatusTone::Neutral,
        tr("If the app closes or the PC sleeps mid-run, the run just stops and its progress stays in the cloud. Come back here: Existing migrations > Resume continues this same plan."),
    );

    super::strategy_view::compare(ui, state, plan, facts, drive);

    let mut left_review = false;
    if let Some(next) = replan {
        state.migration.back_to_plan_keeping();
        state.migration.intent = next;
        next.apply(
            &mut state.migration.rebalance,
            &mut state.migration.reapply_placement,
        );
        left_review = true;
    }
    StartChecks {
        blocked,
        ack_missing,
        left_review,
    }
}
