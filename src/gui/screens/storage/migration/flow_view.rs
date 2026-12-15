//! The workflow strip of the migration wizard. One strip replaces the old row
//! of seven step labels and the separate safe-order line: where the migration
//! is in the safe order, what the next action is and, when something blocks
//! it, why. It only shows state; every action that changes data stays an
//! explicit button of its own step with the guards it already has. A phase is
//! marked done only when the cloud journal says so; clean-up and
//! disconnecting the old disk are never marked done here.
use super::disk_change::{self, Phase};
use super::intent_view::tone_label;
use super::state::{Step, Watched};
use crate::gui::i18n::{tr, trf};
use crate::gui::state::GuiState;
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use eframe::egui;

/// What happens to the sources in a phase. The old-disk phase says that this
/// screen confirms nothing about it.
fn phase_note(phase: Phase) -> &'static str {
    match phase {
        Phase::Detach => tr("Clean-up has to finish first. This screen does not confirm that the old disk is no longer needed; check the Clean up step before you disconnect it."),
        other => other.source_note(),
    }
}

/// The numbered strip, the next action and the reminder about the old disk.
/// Not shown for the discard-copies step, which belongs to no running plan.
pub(super) fn show(ui: &mut egui::Ui, state: &GuiState, busy: bool) {
    let form = &state.migration;
    let drive = form.active_drive_status();
    let phase = disk_change::current_phase(form.step, form.active_status(), drive);
    let facts = form.active_facts();
    let leaving: Vec<String> = facts
        .iter()
        .flat_map(|f| f.leaving.iter().chain(&f.unreachable))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut phases = vec![Phase::Plan, Phase::Copy];
    if drive.is_some() || form.drive_plan.is_some() {
        phases.push(Phase::Adopt);
    }
    phases.push(Phase::Cleanup);
    if !leaving.is_empty() {
        phases.push(Phase::Detach);
    }
    let p = theme::pal(ui);
    ui.horizontal_wrapped(|ui| {
        for (index, item) in phases.iter().enumerate() {
            if index > 0 {
                ui.label(egui::RichText::new("›").color(p.muted));
            }
            let label = format!("{}. {}", index + 1, item.label());
            let text = if *item < phase {
                egui::RichText::new(format!("✓ {label}")).color(p.muted)
            } else if *item == phase {
                egui::RichText::new(format!("→ {label}"))
                    .strong()
                    .color(p.accent)
            } else {
                egui::RichText::new(label).color(p.muted)
            };
            ui.label(text).on_hover_text(phase_note(*item));
        }
    });
    theme::hint(ui, phase_note(phase));
    let (blocked, tone, text) = next_action(state, phase, busy);
    if !text.is_empty() {
        ui.horizontal_wrapped(|ui| {
            status_badge(
                ui,
                if blocked {
                    tr("Blocked")
                } else {
                    tr("Next step")
                },
                tone,
            );
            tone_label(ui, tone, &text);
        });
    }
    if !leaving.is_empty()
        && phase < Phase::Detach
        && !matches!(form.step, Step::Plan | Step::Review)
    {
        tone_label(
            ui,
            StatusTone::Info,
            &trf(
                "Keep the old disk ({names}) connected and its account configured on this PC until clean-up has finished.",
                &[("names", &leaving.join(", "))],
            ),
        );
    }
    ui.add_space(theme::SUBSECTION_GAP);
}

/// Whether this window's own task of the given kind is the running one.
fn ours(state: &GuiState, kind: fn(String) -> Watched) -> bool {
    let Some(id) = state.migration.active_id.as_ref() else {
        return false;
    };
    state.migration.watched.as_ref() == Some(&kind(id.clone()))
}

/// What to do next and, when it cannot be done, why: (blocked, tone, text).
/// Reads state only. The reasons of a disabled button are listed next to the
/// button itself; this line names the step, not the guard.
fn next_action(state: &GuiState, phase: Phase, busy: bool) -> (bool, StatusTone, String) {
    let form = &state.migration;
    let wait = || {
        (
            true,
            StatusTone::Warning,
            tr("Another task is running on this PC. Actions that start work stay disabled until it ends.").to_string(),
        )
    };
    match form.step {
        Step::Plan => {
            if form.planning() {
                (false, StatusTone::Info, tr("Planning reads the pool and changes nothing. Wait for the result.").to_string())
            } else if form.pool.is_empty() {
                (true, StatusTone::Warning, tr("Select a pool to plan.").to_string())
            } else {
                (false, StatusTone::Info, tr("Choose what you changed, then create the plan.").to_string())
            }
        }
        Step::Review => (
            false,
            StatusTone::Info,
            tr("Check the numbers and the checks before you start, then press Start migration. Nothing is changed until you do.").to_string(),
        ),
        Step::Run => {
            if busy && ours(state, Watched::Run) {
                return (false, StatusTone::Info, tr("Running. You can pause at any time; progress stays in the cloud and any PC can resume.").to_string());
            }
            if busy {
                return wait();
            }
            if let Some(error) = &form.status_error {
                return (
                    true,
                    StatusTone::Warning,
                    trf("The progress could not be read: {error}", &[("error", error)]),
                );
            }
            match form.active_status() {
                None => (false, StatusTone::Neutral, tr("Loading progress from the cloud journal…").to_string()),
                Some(status) if status.abandoned => (
                    true,
                    StatusTone::Warning,
                    tr("This migration was discarded; nothing more runs. Plan again if you still need a change.").to_string(),
                ),
                Some(status) if !status.complete => (
                    false,
                    StatusTone::Info,
                    tr("Resume to continue where it stopped. Finished entries are not repeated.").to_string(),
                ),
                Some(_) => match phase {
                    Phase::Adopt => (false, StatusTone::Info, tr("Copy and verify finished. Next: adopt the new drive layout.").to_string()),
                    Phase::Cleanup => (false, StatusTone::Info, tr("Copy and verify finished. Replaced originals are removed only by Clean up, quarantine first.").to_string()),
                    _ => (false, StatusTone::Info, tr("The archives are done; the drive part still has to finish. Resume to continue.").to_string()),
                },
            }
        }
        Step::Adopt => {
            if busy && ours(state, Watched::Adopt) {
                return (false, StatusTone::Info, tr("Adopting waits for PCs on the current drive to stop uploading, then publishes the new layout and reads it back. Nothing is deleted.").to_string());
            }
            if busy {
                return wait();
            }
            match form.active_drive_status() {
                None => (true, StatusTone::Warning, tr("This migration has no drive part, or its progress is still loading.").to_string()),
                Some(drive) if drive.adopted.is_some() => (
                    false,
                    StatusTone::Success,
                    tr("The new drive layout is adopted. Next: switch this PC's drive workspace if you need to, then Clean up.").to_string(),
                ),
                Some(drive) if !drive.bootstrap_ok => (
                    true,
                    StatusTone::Error,
                    tr("Adoption would be refused: the drive has too many files for a new PC to open in one go.").to_string(),
                ),
                Some(drive) if !drive.ready => (
                    false,
                    StatusTone::Info,
                    tr("The drive is not ready yet. Finish the run first, or adopt now and let adoption catch up the rest.").to_string(),
                ),
                Some(_) => (false, StatusTone::Info, tr("Next: adopt the new drive layout. Adopting deletes nothing.").to_string()),
            }
        }
        Step::Lost => (
            false,
            StatusTone::Neutral,
            tr("Lost files are skipped and their originals stay where they are. Nothing on this screen deletes them.").to_string(),
        ),
        Step::Cleanup => {
            if busy {
                wait()
            } else {
                (
                    false,
                    StatusTone::Info,
                    tr("Clean-up moves replaced originals to quarantine first; permanent deletion waits for the grace period and checks references again.").to_string(),
                )
            }
        }
        Step::DiscardCopies => (false, StatusTone::Neutral, String::new()),
    }
}
