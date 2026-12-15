//! Two plans of the same pool side by side, so the user can choose between
//! strategies (for example keep files in place or spread them onto a new
//! disk) by what each really does: data moved, peak space, headroom, time,
//! unknown and lost entries and what must hold before it can start. Wide
//! windows show two columns, narrow ones stack the two cards; no table that
//! could grow wider than the window. The plan that is not used stays in the
//! cloud as not started; nothing is discarded or deleted here.
use super::disk_change::{self, ChangeIntent, Drift, PlanFacts};
use super::intent_view::{headroom_text, metric, size_text};
use super::state::format_eta;
use crate::gui::i18n::{relative_age, tr, trf};
use crate::gui::state::GuiState;
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use crate::migration::drive_model::DrivePlan;
use crate::migration::model::Plan;
use crate::models::PoolDefinition;
use crate::presentation::format_bytes;
use eframe::egui;

/// Content width from which the two plans sit side by side.
const SIDE_BY_SIDE_MIN: f32 = 640.0;

/// One plan of the comparison with what the checks need to read.
struct Side<'a> {
    intent: ChangeIntent,
    plan: &'a Plan,
    facts: &'a PlanFacts,
    drive: Option<&'a DrivePlan>,
    saved: Option<&'a PoolDefinition>,
    /// The plan under review (true) or the previously reviewed one.
    current: bool,
}

fn diff_text(now: u64, before: u64) -> String {
    let delta = i128::from(now) - i128::from(before);
    let size = u64::try_from(delta.unsigned_abs()).map_or_else(|_| "?".to_string(), format_bytes);
    match delta {
        0 => "–".to_string(),
        d if d > 0 => format!("+{size}"),
        _ => format!("−{size}"),
    }
}

/// A size, with the difference to the other plan on the plan under review.
fn bytes_value(side: &Side<'_>, now: u64, was: u64) -> String {
    let text = format_bytes(now);
    if side.current && now != was {
        format!(
            "{text} ({})",
            trf(
                "{diff} vs the previous plan",
                &[("diff", &diff_text(now, was))],
            )
        )
    } else {
        text
    }
}

/// What would stop this plan from starting, judged from the plan and the
/// saved pool. The review step applies the same rules to the plan under review
/// and its buttons stay the single place that enforces them.
fn blockers(side: &Side<'_>) -> Vec<&'static str> {
    let mut out = Vec::new();
    if crate::migration::plan::ensure_complete(side.plan).is_err() {
        out.push(tr("The plan is incomplete"));
    }
    if side.plan.quota_ok == Some(false) {
        out.push(tr("Does not fit the free space"));
    }
    if side.drive.is_some_and(|d| d.quota_ok == Some(false)) {
        out.push(tr("The drive does not fit the free space"));
    }
    let stale = match side.saved {
        None => true,
        Some(saved) => disk_change::drift(saved, &side.plan.target)
            .iter()
            .any(Drift::blocking),
    };
    if stale {
        out.push(tr("The pool no longer matches this plan"));
    }
    out
}

fn side_card(ui: &mut egui::Ui, side: &Side<'_>, other: &Side<'_>) {
    theme::card(ui)
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let facts = side.facts;
            ui.horizontal_wrapped(|ui| {
                status_badge(
                    ui,
                    if side.current {
                        tr("This plan")
                    } else {
                        tr("Previous plan")
                    },
                    if side.current {
                        StatusTone::Info
                    } else {
                        StatusTone::Neutral
                    },
                );
                ui.label(egui::RichText::new(side.intent.label()).strong());
            });
            theme::hint(
                ui,
                &format!(
                    "{} · {} {}",
                    facts.kind.label(),
                    tr("Created"),
                    relative_age(side.plan.created_unix)
                ),
            );
            metric(
                ui,
                tr("Moved or rebuilt"),
                &trf("{n} archive(s)", &[("n", &facts.movable())]),
                StatusTone::Neutral,
            );
            let changes = match (facts.logical_move_bytes, other.facts.logical_move_bytes) {
                (Some(now), Some(was)) => bytes_value(side, now, was),
                (Some(now), None) => format_bytes(now),
                (None, _) => tr("unknown").to_string(),
            };
            metric(
                ui,
                tr("Data that changes disk"),
                &changes,
                StatusTone::Neutral,
            );
            metric(
                ui,
                tr("Download"),
                &bytes_value(side, facts.download_bytes, other.facts.download_bytes),
                StatusTone::Neutral,
            );
            metric(
                ui,
                tr("Upload"),
                &bytes_value(side, facts.upload_bytes, other.facts.upload_bytes),
                StatusTone::Neutral,
            );
            if side.drive.is_some() || other.drive.is_some() {
                let mine = side.drive.map_or(0, |d| d.upload_bytes);
                let theirs = other.drive.map_or(0, |d| d.upload_bytes);
                metric(
                    ui,
                    tr("Drive upload"),
                    &bytes_value(side, mine, theirs),
                    StatusTone::Neutral,
                );
            }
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
            if !facts.short_accounts.is_empty() {
                metric(
                    ui,
                    tr("Short at the peak on"),
                    &facts.short_accounts.join(", "),
                    StatusTone::Error,
                );
            }
            if let Some(bytes) = facts.scratch_peak_bytes {
                metric(
                    ui,
                    tr("Local temporary space"),
                    &format_bytes(bytes),
                    StatusTone::Neutral,
                );
            }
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
            let unknown = side.plan.counts.unknown + side.drive.map_or(0, |d| d.counts.unknown);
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
            let lost = facts.lost + side.drive.map_or(0, |d| d.counts.lost);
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
            if lost > 0 {
                metric(
                    ui,
                    tr("Needs your confirmation"),
                    &trf(
                        "{n} skipped file(s) must be acknowledged before it starts",
                        &[("n", &lost)],
                    ),
                    StatusTone::Warning,
                );
            }
            let stops = blockers(side);
            if stops.is_empty() {
                metric(
                    ui,
                    tr("Stops it from starting"),
                    tr("nothing found in the plan"),
                    StatusTone::Neutral,
                );
            } else {
                metric(
                    ui,
                    tr("Stops it from starting"),
                    &stops.join("; "),
                    StatusTone::Error,
                );
            }
        });
}

/// Shows the plan under review next to the previously reviewed plan of the
/// same pool, when there is one, and the button that swaps them.
pub(super) fn compare(
    ui: &mut egui::Ui,
    state: &mut GuiState,
    plan: &Plan,
    facts: &PlanFacts,
    drive: Option<&DrivePlan>,
) {
    let swap;
    {
        let Some(previous) = &state.migration.previous else {
            return;
        };
        if previous.plan.pool != plan.pool || previous.plan.migration_id == plan.migration_id {
            return;
        }
        let saved = state.pool_definitions.get(&plan.pool);
        ui.add_space(4.0);
        ui.label(egui::RichText::new(tr("Compare with the previous plan")).strong());
        let current = Side {
            intent: state.migration.plan_intent,
            plan,
            facts,
            drive,
            saved,
            current: true,
        };
        let before = Side {
            intent: previous.intent,
            plan: &previous.plan,
            facts: &previous.facts,
            drive: previous.drive.as_ref(),
            saved,
            current: false,
        };
        if ui.available_width() >= SIDE_BY_SIDE_MIN {
            ui.columns(2, |columns| {
                side_card(&mut columns[0], &current, &before);
                side_card(&mut columns[1], &before, &current);
            });
        } else {
            side_card(ui, &current, &before);
            ui.add_space(theme::SUBSECTION_GAP);
            side_card(ui, &before, &current);
        }
        theme::hint(
            ui,
            tr("The plan you do not use stays in the cloud as Not started. Discard it from Existing migrations if you do not need it; nothing is deleted."),
        );
        swap = ui
            .button(tr("Review the previous plan instead"))
            .on_hover_text(tr("Swaps the two plans on this screen. Every check before starting applies to the plan you choose."))
            .clicked();
    }
    if swap {
        state.migration.use_previous_plan();
    }
}
