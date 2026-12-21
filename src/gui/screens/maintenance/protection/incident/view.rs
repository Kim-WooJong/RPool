//! Wording of the incident guide: one fixed, content-free sentence per note and
//! reminder, plus the read-only facts block. No path, ID or command message is
//! ever shown. The sentences are short on purpose.

use super::flow::{Count, Facts, Lock};
use super::plan::{Check, Headline, Note};
use crate::gui::i18n::{tr, trf};
use crate::gui::widgets::{status_badge, StatusTone};
use crate::protection::readiness::{Clock, Phase};
use eframe::egui;

/// Badge text and tone for the headline.
pub(super) fn headline_label(headline: Headline) -> (&'static str, StatusTone) {
    match headline {
        Headline::Unconfirmed => (tr("Unconfirmed run"), StatusTone::Error),
        Headline::Unknown => (tr("State unknown"), StatusTone::Warning),
        Headline::Attention => (tr("Attention needed"), StatusTone::Warning),
        Headline::Quiet => (tr("No interruption recorded"), StatusTone::Info),
    }
}

/// The sentence for a note.
pub(super) fn note_text(note: Note) -> &'static str {
    match note {
        Note::Unconfirmed => tr("The record shows a run that may have been interrupted (Intent or Uncertain). Treat its outcome as unconfirmed: neither saved nor failed."),
        Note::RestartKeepsUncertain => tr("A restart or clock change never clears an uncertain run."),
        Note::NewerAttempt => tr("An attempt later than the last saved slot is recorded. Its outcome is unconfirmed."),
        Note::Preparing => tr("A run was recorded as preparing. Treat it as unfinished and not saved until you confirm."),
        Note::PreviewHeld => tr("A preview failed and is held. Find out why before anything runs."),
        Note::PolicyChanged => tr("The schedule policy changed after the record was made. Review it yourself."),
        Note::ScopeHeld => tr("A scope limit was exceeded, so the schedule is held for human review. The hold can come before a run started or after a save was already recorded, so do not assume that nothing was saved, or that a save is complete or within limits. This view does not retry, resume or widen anything."),
        Note::ScopeReview => tr("Releasing a hold needs your own explicit assessment: compare the last saved slot and the repository with what you expect, and decide why the limit was exceeded and whether the scope should stay as it is. Do not raise a limit just to clear the hold. A review never widens the scope and nothing resumes automatically. This guide cannot review, release or resume it."),
        Note::ScopeExpired => tr("This schedule's scope has expired, so no new run will start. Expiry only limits new starts: a save begun earlier may still be running or unconfirmed. The schedule is not protecting new data now. Settle anything unconfirmed, held or missed first. A scope review or renew-after-boot cannot renew it, and the authorization is immutable. Nothing here renews or widens it."),
        Note::OutsideWindow => tr("The time is outside the allowed UTC window of this schedule's scope, so no new run will start. The window only limits new starts: a save begun earlier may still be running or unconfirmed. This is expected, not a failure, but it is not an all-clear, and earlier records are not cleared."),
        Note::ClockTrouble => tr("The record shows a clock or restart problem, so its timing cannot be trusted."),
        Note::LockPresent => tr("A lock is present. That does not show it is stale or idle: a backup may still be using the repository, maybe from another computer. Do not remove it."),
        Note::LockNone => tr("No lock was seen just now. That does not show that nothing ran or that the data is complete."),
        Note::LockUnknown => tr("The lock state could not be read. Unreadable is not safe: assume the repository may be in use."),
        Note::CountCaveat => tr("The count is of unverified snapshot objects. It is not a count of successful saves and does not show that a restore works."),
        Note::CountMissing => tr("A count was requested but is not available."),
        Note::NothingRecorded => tr("The local record shows no interruption. This is not a health verdict: it says nothing about remote data or whether a restore works."),
        Note::Unreadable => tr("No trustworthy record was read. Unreadable is not safe: treat the state as unknown and check the folder and its storage yourself."),
        Note::OriginalUnavailable => tr("Without the original PC, the last run is unconfirmed. Do not assume the latest backup is complete."),
        Note::OriginalReturns => tr("If the original PC turns up, leave it as it is and check its repository here before any backup runs."),
        Note::KeepAsIs => tr("Keep the repository, its records and any copies as they are. Do not delete, move, edit or repair them, and never force an unlock."),
        Note::NoRetry => tr("Do not retry or start another backup into this repository until the outcome is understood. Do not use 'latest'."),
        Note::FullIds => tr("Use the pool name and the full archive and snapshot IDs from your own independent records, not from this screen and not shortened."),
        Note::NewDestination => tr("Restoring or copying to a new destination is a separate step with its own approvals."),
    }
}

/// The sentence for a checklist item.
pub(super) fn check_text(check: Check) -> &'static str {
    match check {
        Check::TreatUnconfirmed => tr("I treat the last run as unconfirmed, not as saved."),
        Check::NoNewRun => tr("I will not retry or start a backup into this repository for now."),
        Check::KeepAsIs => tr("I have not deleted, moved, edited, repaired or unlocked anything."),
        Check::OriginalKept => tr("I leave the original PC and its disks untouched until I can inspect them."),
        Check::Pool => tr("I have the expected pool name from my own records."),
        Check::Archive => tr("I have the full archive ID from my own records."),
        Check::Snapshot => tr("I have the full snapshot ID, not shortened and not 'latest'."),
        Check::RecordAndKey => tr("I know where the recovery record and its separate key file are."),
        Check::NewDestination => tr("Any new destination will get its own approval later."),
        Check::ScopeNotNothing => tr("I do not assume that nothing was saved: a save may already be recorded."),
        Check::ScopeAssess => tr("I will assess the scope hold myself and will not widen a limit just to clear it."),
        Check::ScopeInactive => tr("I do not assume this schedule is protecting new data while its scope is expired."),
    }
}

/// Phase name, shared wording with the schedule card.
fn phase_text(phase: Phase) -> &'static str {
    match phase {
        Phase::Ready => tr("Ready"),
        Phase::Preparing => tr("Preparing"),
        Phase::Intent => tr("Intent recorded"),
        Phase::PreviewFailed => tr("Preview failed"),
        Phase::PolicyChanged => tr("Policy changed"),
        Phase::ClockBackwards => tr("Clock went backwards"),
        Phase::BootChanged => tr("Boot changed"),
        Phase::ClockUnavailable => tr("Clock unavailable"),
        Phase::Uncertain => tr("Uncertain"),
        Phase::ScopeHeld => tr("Scope held for review"),
    }
}

/// Tone of the phase badge: only Ready is calm, and never "healthy".
fn phase_tone(phase: Phase) -> StatusTone {
    match phase {
        Phase::Ready => StatusTone::Info,
        Phase::Preparing => StatusTone::Neutral,
        Phase::Intent | Phase::Uncertain => StatusTone::Error,
        _ => StatusTone::Warning,
    }
}

/// Clock name.
fn clock_text(clock: Clock) -> &'static str {
    match clock {
        Clock::Current => tr("Current"),
        Clock::Backwards => tr("Went backwards"),
        Clock::BootChanged => tr("Boot changed"),
        Clock::Unavailable => tr("Unavailable"),
        Clock::WindowOpen => tr("Inside the allowed UTC time window"),
        Clock::OutsideWindow => tr("Outside the allowed UTC time window"),
        Clock::Expired => tr("Scope expired"),
    }
}

/// Unix seconds as an explicit UTC time.
fn utc(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map_or_else(
            || tr("Time unavailable").to_owned(),
            |time| time.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        )
}

/// Every observed field, none folded into a verdict.
pub(super) fn show_facts(ui: &mut egui::Ui, facts: &Facts) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr("Phase"));
        status_badge(
            ui,
            phase_text(facts.checkpoint.phase),
            phase_tone(facts.checkpoint.phase),
        );
    });
    ui.label(trf(
        "Clock: {state}",
        &[("state", &clock_text(facts.checkpoint.clock))],
    ));
    ui.label(match facts.checkpoint.last_saved_slot {
        Some(slot) => trf("Last saved slot: {time}", &[("time", &utc(slot))]),
        None => tr("Last saved slot: none recorded").to_owned(),
    });
    ui.label(match facts.last_attempt_slot {
        Some(slot) => trf("Last attempt slot: {time}", &[("time", &utc(slot))]),
        None => tr("Last attempt slot: none recorded").to_owned(),
    });
    ui.label(match facts.lock {
        Lock::Present => tr("Lock: present"),
        Lock::NoneObserved => tr("Lock: none seen just now"),
        Lock::Unknown => tr("Lock: could not be read"),
    });
    match facts.count {
        Count::NotRequested => {}
        Count::Unavailable => {
            ui.label(tr("Snapshot objects: count not available"));
        }
        Count::Objects(n) => {
            ui.label(trf(
                "Snapshot objects counted (unverified): {n}",
                &[("n", &n)],
            ));
        }
    }
}
