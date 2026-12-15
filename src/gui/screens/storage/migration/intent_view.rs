//! Views of the disk change guidance (see `disk_change`): the intent picker
//! on the plan step, the banner for an unfinished migration, what a plan
//! really does with checks before starting and a comparison with the previous
//! plan, the resume panel of the run step and the safe order strip. They only
//! show state and set options or the plan on screen; every action that
//! changes data (start, resume, discard, clean up) stays an explicit button
//! with its existing guards.
//! Views of the disk change guidance (see disk_change): the intent picker on
//! the plan step, the banner for an unfinished migration and the resume panel
//! of the run step, plus the small shared pieces (tone colors, checklist rows,
//! metric lines) the review views use. The workflow strip is in flow_view, the
//! review numbers in review_panel and the plan comparison in strategy_view.
//! They only show state and set options or the plan on screen; every action
//! that changes data (start, resume, discard, clean up) stays an explicit
//! button with its existing guards.
use super::disk_change::{self, ChangeIntent, ResumeGate, ResumeInput};
use super::run_step::{can_resume, progress_text};
use super::state::{format_eta, short_id, MigrationForm};
use crate::gui::i18n::{relative_age, tr, trf};
use crate::gui::state::GuiState;
use crate::gui::task::TaskRunner;
use crate::gui::theme;
use crate::gui::widgets::StatusTone;
use crate::migration::drive_model::DriveStatus;
use crate::migration::model::MigrationStatus;
use crate::presentation::format_bytes;
use eframe::egui;

/// The text in the tone's foreground color (neutral keeps its own color).
pub(super) fn tone_rich(ui: &egui::Ui, tone: StatusTone, text: egui::RichText) -> egui::RichText {
    let dark = ui.visuals().dark_mode;
    match tone {
        StatusTone::Success => text.color(theme::success_colors(dark).1),
        StatusTone::Warning => text.color(theme::warning_colors(dark).1),
        StatusTone::Error => text.color(theme::error_colors(dark).1),
        StatusTone::Info => text.color(theme::info_colors(dark).1),
        StatusTone::Neutral => text,
    }
}

/// Colored text in the tone's foreground color (neutral = muted hint).
pub(super) fn tone_label(ui: &mut egui::Ui, tone: StatusTone, text: &str) {
    if tone == StatusTone::Neutral {
        theme::hint(ui, text);
        return;
    }
    let rich = tone_rich(ui, tone, egui::RichText::new(text));
    ui.label(rich);
}

/// One wrapping line "label: value" with the value in bold and the tone's
/// color. Wraps in narrow windows; a grid of such pairs could not.
pub(super) fn metric(ui: &mut egui::Ui, label: &str, value: &str, tone: StatusTone) {
    ui.horizontal_wrapped(|ui| {
        let muted = theme::pal(ui).muted;
        ui.label(egui::RichText::new(format!("{label}:")).color(muted));
        let rich = tone_rich(ui, tone, egui::RichText::new(value).strong());
        ui.label(rich);
    });
}

/// A checklist row: a marker, then the text in the tone's color.
pub(super) fn check_row(ui: &mut egui::Ui, tone: StatusTone, text: &str) {
    let mark = match tone {
        StatusTone::Success => "✓",
        StatusTone::Warning | StatusTone::Error => "⚠",
        StatusTone::Info | StatusTone::Neutral => "•",
    };
    tone_label(ui, tone, &format!("{mark} {text}"));
}

/// This PC's name in the journal, read once (the lookup may start `hostname`).
fn this_pc() -> &'static str {
    static PC: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PC.get_or_init(crate::migration::execute::pc_id)
}

/// Size text, or "unknown" without a measurement.
pub(super) fn size_text(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| tr("unknown").to_string(), format_bytes)
}

/// Signed headroom text: how much remains, or how much is short.
pub(super) fn headroom_text(value: Option<i128>) -> String {
    match value {
        None => tr("unknown").to_string(),
        Some(bytes) => {
            let size = u64::try_from(bytes.unsigned_abs())
                .map_or_else(|_| format!("{} B", bytes.unsigned_abs()), format_bytes);
            if bytes < 0 {
                trf("Short by {size}", &[("size", &size)])
            } else {
                size
            }
        }
    }
}

/// Plan step: what the user changed. Picking one sets the matching plan
/// options (visible below and still editable); it plans nothing by itself.
pub(super) fn intent_picker(ui: &mut egui::Ui, form: &mut MigrationForm) {
    ui.label(egui::RichText::new(tr("What did you change?")).strong());
    let mut chosen = form.intent;
    for intent in ChangeIntent::PICKABLE {
        ui.radio_value(&mut chosen, intent, intent.label());
    }
    ui.radio_value(
        &mut chosen,
        ChangeIntent::Unspecified,
        ChangeIntent::Unspecified.label(),
    );
    if chosen != form.intent {
        form.intent = chosen;
        chosen.apply(&mut form.rebalance, &mut form.reapply_placement);
    }
    theme::hint(ui, form.intent.explain());
    if form.previous.is_some() {
        theme::hint(
            ui,
            tr("The previous plan is kept: after you create this plan, the review shows both side by side."),
        );
    }
    ui.add_space(theme::SUBSECTION_GAP);
}

/// Plan step: one line saying what Create plan will plan with the options as
/// they are now, and when they differ from the chosen preset.
pub(super) fn option_summary(ui: &mut egui::Ui, form: &MigrationForm) {
    let text = if form.reapply_placement {
        tr("This plan restores and re-uploads every file under the saved placement: the heaviest option.")
    } else if form.rebalance {
        tr("This plan relocates shards of accounts that left the pool and rebalances existing shards over the accounts.")
    } else {
        tr("This plan covers only what must move (accounts that left the pool, or a changed coding); everything else stays in place.")
    };
    let preset = match form.intent {
        ChangeIntent::AddSpread => Some(true),
        ChangeIntent::AddKeep | ChangeIntent::Replace => Some(false),
        ChangeIntent::Recode | ChangeIntent::Unspecified => None,
    };
    let differs = preset.is_some_and(|want| want != form.rebalance);
    // The chosen preset already explains itself; say what will be planned
    // only when the options are set by hand, for a re-encode, or when they
    // differ from the preset.
    if preset.is_none() || differs || form.reapply_placement {
        theme::hint(ui, text);
    }
    if form.intent == ChangeIntent::Recode && !form.reapply_placement {
        theme::hint(
            ui,
            tr("For a placement change, open Advanced options and tick Reapply placement."),
        );
    }
    if differs {
        tone_label(
            ui,
            StatusTone::Warning,
            tr("The options below differ from the choice above; the plan follows the options."),
        );
    }
}

/// The migration status in the unfinished banner and its gate.
pub(super) fn gate_for(
    state: &GuiState,
    status: &MigrationStatus,
    drive: Option<&DriveStatus>,
) -> ResumeGate {
    let form = &state.migration;
    disk_change::resume_gate(&ResumeInput {
        status,
        drive,
        resumable: form.status_error.is_none() && can_resume(status, drive),
        brief: form.briefs.get(&status.migration_id),
        saved: state.pool_definitions.get(&form.pool),
        pc: this_pc(),
        now: crate::utils::now_unix(),
        take_over: form.take_over,
    })
}

/// Whether Resume may be pressed now: idle, allowed, and the pool change
/// acknowledged when one is needed.
pub(super) fn resume_enabled(
    form: &MigrationForm,
    gate: &ResumeGate,
    id: &str,
    idle: bool,
) -> bool {
    idle && gate.allowed && (!gate.needs_ack || form.ack_drift.as_deref() == Some(id))
        && (gate.skipped == 0 || form.ack_skipped.as_deref() == Some(id))
}

/// Why Resume cannot be pressed right now when the reason is not already
/// shown as an error above the button (the gate's own reason is). None when
/// it may be pressed. Resume itself keeps its guards.
pub(super) fn resume_wait_reason(
    form: &MigrationForm,
    gate: &ResumeGate,
    id: &str,
    idle: bool,
) -> Option<String> {
    if gate.blocked.is_some() || resume_enabled(form, gate, id, idle) {
        return None;
    }
    if !idle {
        return Some(tr("Another task is running on this PC. Resume stays disabled until it ends.").to_string());
    }
    if !gate.allowed {
        return Some(tr("Nothing is left to resume: this migration is complete or discarded.").to_string());
    }
    if gate.needs_ack && form.ack_drift.as_deref() != Some(id) {
        return Some(tr("Tick the pool change acknowledgement above to resume.").to_string());
    }
    if gate.skipped > 0 && form.ack_skipped.as_deref() != Some(id) {
        return Some(tr("Tick the skipped files acknowledgement above to resume.").to_string());
    }
    None
}

/// The acknowledgement of a pool change since a started migration was planned.
fn drift_ack(ui: &mut egui::Ui, form: &mut MigrationForm, gate: &ResumeGate, id: &str) {
    if gate.skipped > 0 {
        tone_label(ui, StatusTone::Warning, &trf(
            "{n} file(s) cannot be moved and are skipped; they are listed under Lost files. Their originals stay where they are.",
            &[("n", &gate.skipped)],
        ));
        let mut acked = form.ack_skipped.as_deref() == Some(id);
        if ui.checkbox(&mut acked, tr("I understand that these files are skipped and nothing is deleted")).changed() {
            form.ack_skipped = acked.then(|| id.to_owned());
        }
    }
    if !gate.needs_ack {
        return;
    }
    let mut acked = form.ack_drift.as_deref() == Some(id);
    if ui
        .checkbox(
            &mut acked,
            tr("I understand: resuming finishes the earlier plan, not the pool as it is now"),
        )
        .changed()
    {
        form.ack_drift = acked.then(|| id.to_string());
    }
}

/// Run step: what Resume will do and what must be checked first.
pub(super) fn resume_panel(
    ui: &mut egui::Ui,
    form: &mut MigrationForm,
    gate: &ResumeGate,
    id: &str,
    status: &MigrationStatus,
    drive: Option<&DriveStatus>,
) {
    for (tone, text) in &gate.notes {
        tone_label(ui, *tone, text);
    }
    if !disk_change::has_started(status, drive) {
        if let Some(Ok(brief)) = form.briefs.get(id) {
            let facts = &brief.facts;
            theme::hint(
                ui,
                &trf(
                    "Plan not started yet: {n} archive(s) to move · upload {upload} · new cloud space {space} · {eta}",
                    &[
                        ("n", &facts.movable()),
                        ("upload", &format_bytes(facts.upload_bytes)),
                        ("space", &format_bytes(facts.new_storage_bytes)),
                        ("eta", &format_eta(facts.estimated_seconds)),
                    ],
                ),
            );
        }
    }
    if let Some(reason) = &gate.blocked {
        tone_label(ui, StatusTone::Error, reason);
    }
    drift_ack(ui, form, gate, id);
}

/// Plan step: an interrupted migration of the selected pool, with the way to
/// continue exactly that migration (same id, same plan) instead of planning
/// again. Nothing is started without the button.
pub(super) fn unfinished_banner(ui: &mut egui::Ui, state: &mut GuiState, task: &mut TaskRunner) {
    let form = &state.migration;
    let mut started: Option<MigrationStatus> = None;
    let mut planned: Option<MigrationStatus> = None;
    for status in &form.statuses {
        let drive = form.drive_statuses.get(&status.migration_id);
        if !can_resume(status, drive) {
            continue;
        }
        // The newest of each kind (the list is newest first).
        let slot = if disk_change::has_started(status, drive) {
            &mut started
        } else {
            &mut planned
        };
        if slot.is_none() {
            *slot = Some(status.clone());
        }
    }
    let Some(status) = started.clone().or(planned) else {
        return;
    };
    let id = status.migration_id.clone();
    let was_started = started.is_some();
    let drive = state.migration.drive_statuses.get(&id).cloned();
    let gate = gate_for(state, &status, drive.as_ref());
    let idle = !task.is_running();
    let (mut start, mut open) = (false, false);
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(if was_started {
                    trf("Unfinished migration {id}", &[("id", &short_id(&id))])
                } else {
                    trf("Plan {id} was never started", &[("id", &short_id(&id))])
                })
                .strong(),
            );
            ui.label(trf(
                "Planned by {who} · last activity {when}",
                &[
                    ("who", &status.created_by),
                    ("when", &relative_age(status.last_activity_unix)),
                ],
            ));
        });
        if was_started {
            let fraction = if status.to_move == 0 {
                1.0
            } else {
                status.switched as f32 / status.to_move as f32
            };
            ui.add(
                egui::ProgressBar::new(fraction)
                    .desired_height(theme::PROGRESS_BAR_HEIGHT)
                    .text(progress_text(&status)),
            );
            theme::hint(
                ui,
                tr("Continue this migration instead of planning again: it keeps the same plan and the same targets, and finished entries are not repeated."),
            );
        } else {
            theme::hint(
                ui,
                tr("Open it to review what it does before starting, or discard it from Existing migrations. Planning again is also fine."),
            );
        }
        for (tone, text) in &gate.notes {
            if was_started || *tone != StatusTone::Neutral {
                tone_label(ui, *tone, text);
            }
        }
        if let Some(reason) = &gate.blocked {
            tone_label(ui, StatusTone::Error, reason);
        }
        drift_ack(ui, &mut state.migration, &gate, &id);
        ui.horizontal_wrapped(|ui| {
            if was_started {
                let enabled = resume_enabled(&state.migration, &gate, &id, idle);
                let mut response =
                    theme::primary_button(ui, enabled, tr("Continue this migration"));
                if let Some(reason) = &gate.blocked {
                    response = response.on_disabled_hover_text(reason.as_str());
                }
                start |= response.clicked();
            }
            open |= ui.button(tr("Open details")).clicked();
            if status.pcs.first().is_some_and(|pc| pc.as_str() != this_pc()) {
                ui.checkbox(
                    &mut state.migration.take_over,
                    tr("Take over work of a stopped PC"),
                )
                .on_hover_text(tr("Use only if the other PC crashed or was turned off. Its unfinished claims otherwise expire after 2 hours."));
            }
        });
    });
    ui.add_space(theme::SUBSECTION_GAP);
    if start {
        let rclone = state.settings.rclone.clone();
        if let Err(error) = state.migration.start_run(task, &rclone, &id) {
            state.migration.error = Some(error);
        }
    } else if open {
        state.migration.open(&id);
    }
}

/// What the review step still needs from the checks.
pub(super) struct StartChecks {
    /// The pool changed since the plan: starting must stay disabled.
    pub(super) blocked: bool,
    /// Skipped files exist and the user has not acknowledged them yet.
    pub(super) ack_missing: bool,
    /// A recommendation sent the user back to the plan step this frame.
    pub(super) left_review: bool,
}
