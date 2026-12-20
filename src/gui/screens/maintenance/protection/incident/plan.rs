//! Pure guidance rules of the incident guide: which plain-language notes and
//! checklist items a piece of typed evidence earns. Nothing here reads a file,
//! starts a process or draws; the wording lives in "view".
//!
//! Order matters: an interrupted or uncertain run always comes first, a present
//! or unreadable lock is never read as stale or idle, unreadable is never read
//! as safe, and a restart never clears an uncertain run.

use super::flow::{Count, Evidence, Facts, Lock};
use crate::protection::readiness::{Clock, Phase};

/// The one-word read of the evidence, strongest concern first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Headline {
    /// Intent or Uncertain recorded: the outcome of a run is not known.
    Unconfirmed,
    /// Nothing trustworthy was read, or the original PC cannot be consulted.
    Unknown,
    /// Something in the record needs a person to look.
    Attention,
    /// No interruption recorded. Still not a health verdict.
    Quiet,
}

/// One plain sentence of guidance. The wording is in "view".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Note {
    /// Intent or Uncertain phase.
    Unconfirmed,
    /// A restart or clock change on top of an uncertain run.
    RestartKeepsUncertain,
    /// An attempt later than the last saved slot.
    NewerAttempt,
    /// Phase Preparing.
    Preparing,
    /// Phase PreviewFailed.
    PreviewHeld,
    /// Phase PolicyChanged.
    PolicyChanged,
    /// A clock or restart problem in the record or right now.
    ClockTrouble,
    /// A lock exists.
    LockPresent,
    /// No lock was seen at the moment of the check.
    LockNone,
    /// The lock state could not be read.
    LockUnknown,
    /// A snapshot object count is shown.
    CountCaveat,
    /// A count was requested but is not available.
    CountMissing,
    /// A Ready record with a current clock, no newer attempt and no lock seen.
    NothingRecorded,
    /// The check failed or its reply was not trustworthy.
    Unreadable,
    /// The user cannot consult the original PC.
    OriginalUnavailable,
    /// What to do if the original PC turns up.
    OriginalReturns,
    /// Preserve everything; never force, repair or edit.
    KeepAsIs,
    /// No retry, no new run, no "latest".
    NoRetry,
    /// Independent expected pool name and full IDs.
    FullIds,
    /// A new destination is a separate step with its own approvals.
    NewDestination,
}

impl Note {
    /// Whether the sentence is drawn as a warning.
    pub(super) fn urgent(self) -> bool {
        !matches!(
            self,
            Self::LockNone
                | Self::CountCaveat
                | Self::CountMissing
                | Self::NothingRecorded
                | Self::OriginalReturns
                | Self::KeepAsIs
                | Self::FullIds
                | Self::NewDestination
        )
    }
}

/// One local reminder. Ticking is a memory aid only: not consent, not saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Check {
    /// The last run is treated as unconfirmed, not saved.
    TreatUnconfirmed,
    /// No retry or new backup for now.
    NoNewRun,
    /// Nothing was deleted, moved, edited, repaired or unlocked.
    KeepAsIs,
    /// The original PC and disks stay untouched.
    OriginalKept,
    /// The expected pool name is at hand.
    Pool,
    /// The full archive ID is at hand.
    Archive,
    /// The full snapshot ID is at hand.
    Snapshot,
    /// The recovery record and its separate key file are located.
    RecordAndKey,
    /// A new destination gets its own approval later.
    NewDestination,
}

impl Check {
    /// One bit per item in the tick set.
    pub(super) fn bit(self) -> u32 {
        1 << (self as u32)
    }
}

/// True when the run itself is recorded as interrupted or uncertain.
pub(super) fn uncertain(facts: &Facts) -> bool {
    matches!(facts.checkpoint.phase, Phase::Intent | Phase::Uncertain)
}

/// An attempt later than the last saved slot has no recorded save.
pub(super) fn newer_attempt(facts: &Facts) -> bool {
    match (facts.last_attempt_slot, facts.checkpoint.last_saved_slot) {
        (Some(_), None) => true,
        (Some(attempt), Some(saved)) => attempt > saved,
        _ => false,
    }
}

/// The record itself, or the clock now, shows a clock or restart problem.
fn clock_trouble(facts: &Facts) -> bool {
    facts.checkpoint.clock != Clock::Current
        || matches!(
            facts.checkpoint.phase,
            Phase::ClockBackwards | Phase::BootChanged | Phase::ClockUnavailable
        )
}

/// How strongly the evidence asks for care. Unknown evidence is never quiet.
pub(super) fn headline(evidence: &Evidence) -> Headline {
    match evidence {
        Evidence::Unavailable | Evidence::Unreadable => Headline::Unknown,
        Evidence::Record(facts) => record_headline(facts),
    }
}

/// The headline of a record that was read.
fn record_headline(facts: &Facts) -> Headline {
    if uncertain(facts) {
        Headline::Unconfirmed
    } else if facts.checkpoint.phase != Phase::Ready
        || clock_trouble(facts)
        || newer_attempt(facts)
        || facts.lock != Lock::NoneObserved
    {
        Headline::Attention
    } else {
        Headline::Quiet
    }
}

/// Guidance for this evidence, most important first, then the fixed closing
/// advice. Never suggests a retry, a forced unlock, a repair or "latest".
pub(super) fn notes(evidence: &Evidence) -> Vec<Note> {
    let mut out = Vec::new();
    match evidence {
        Evidence::Unavailable => out.extend([Note::OriginalUnavailable, Note::OriginalReturns]),
        Evidence::Unreadable => out.push(Note::Unreadable),
        Evidence::Record(facts) => record_notes(facts, &mut out),
    }
    out.push(Note::KeepAsIs);
    if headline(evidence) != Headline::Quiet {
        out.push(Note::NoRetry);
    }
    out.extend([Note::FullIds, Note::NewDestination]);
    out
}

/// Notes that come from a record that was read.
fn record_notes(facts: &Facts, out: &mut Vec<Note>) {
    if uncertain(facts) {
        out.push(Note::Unconfirmed);
        if clock_trouble(facts) {
            out.push(Note::RestartKeepsUncertain);
        }
    } else {
        match facts.checkpoint.phase {
            Phase::Preparing => out.push(Note::Preparing),
            Phase::PreviewFailed => out.push(Note::PreviewHeld),
            Phase::PolicyChanged => out.push(Note::PolicyChanged),
            _ => {}
        }
        if newer_attempt(facts) {
            out.push(Note::NewerAttempt);
        }
        if clock_trouble(facts) {
            out.push(Note::ClockTrouble);
        }
        if record_headline(facts) == Headline::Quiet {
            out.push(Note::NothingRecorded);
        }
    }
    out.push(match facts.lock {
        Lock::Present => Note::LockPresent,
        Lock::NoneObserved => Note::LockNone,
        Lock::Unknown => Note::LockUnknown,
    });
    match facts.count {
        Count::NotRequested => {}
        Count::Unavailable => out.push(Note::CountMissing),
        Count::Objects(_) => out.push(Note::CountCaveat),
    }
}

/// The reminders for this evidence. Nothing in it approves or starts anything.
pub(super) fn checks(evidence: &Evidence) -> Vec<Check> {
    let head = headline(evidence);
    let unconfirmed = match evidence {
        Evidence::Record(facts) => head == Headline::Unconfirmed || newer_attempt(facts),
        _ => true,
    };
    let mut out = Vec::new();
    if unconfirmed {
        out.push(Check::TreatUnconfirmed);
    }
    if head != Headline::Quiet {
        out.push(Check::NoNewRun);
    }
    out.push(Check::KeepAsIs);
    if matches!(evidence, Evidence::Unavailable) {
        out.push(Check::OriginalKept);
    }
    out.extend([
        Check::Pool,
        Check::Archive,
        Check::Snapshot,
        Check::RecordAndKey,
        Check::NewDestination,
    ]);
    out
}
