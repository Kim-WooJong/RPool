//! Guidance rules: what each kind of evidence earns, and what it must never
//! be read as. Pure; no UI.

use super::flow::{Count, Evidence, Facts, Lock};
use super::plan::*;
use crate::protection::readiness::{Clock, Phase, ScheduleReport};

const ALL_CHECKS: [Check; 9] = [
    Check::TreatUnconfirmed,
    Check::NoNewRun,
    Check::KeepAsIs,
    Check::OriginalKept,
    Check::Pool,
    Check::Archive,
    Check::Snapshot,
    Check::RecordAndKey,
    Check::NewDestination,
];

fn record(phase: Phase, clock: Clock, attempt: Option<u64>, lock: Lock, count: Count) -> Evidence {
    Evidence::Record(Facts {
        checkpoint: ScheduleReport {
            phase,
            clock,
            interval_seconds: 3600,
            next_due: 7200,
            last_saved_slot: Some(3600),
            missed_slots: 0,
            unrecorded_missed_slots: 0,
            due: false,
        },
        last_attempt_slot: attempt,
        lock,
        count,
    })
}

fn calm() -> Evidence {
    record(Phase::Ready, Clock::Current, Some(3600), Lock::NoneObserved, Count::NotRequested)
}

#[test]
fn intent_and_uncertain_come_first() {
    for phase in [Phase::Intent, Phase::Uncertain] {
        let e = record(phase, Clock::Current, Some(3600), Lock::NoneObserved, Count::NotRequested);
        assert_eq!(headline(&e), Headline::Unconfirmed);
        assert_eq!(notes(&e)[0], Note::Unconfirmed);
        assert!(checks(&e).contains(&Check::TreatUnconfirmed));
    }
}

#[test]
fn a_restart_never_overrides_an_uncertain_run() {
    for clock in [Clock::BootChanged, Clock::Backwards, Clock::Unavailable] {
        let e = record(Phase::Uncertain, clock, Some(3600), Lock::NoneObserved, Count::NotRequested);
        assert_eq!(headline(&e), Headline::Unconfirmed);
        let n = notes(&e);
        assert_eq!(n[0], Note::Unconfirmed);
        assert!(n.contains(&Note::RestartKeepsUncertain));
    }
    let calm_clock = notes(&record(
        Phase::Uncertain,
        Clock::Current,
        None,
        Lock::NoneObserved,
        Count::NotRequested,
    ));
    assert!(!calm_clock.contains(&Note::RestartKeepsUncertain));
}

#[test]
fn a_quiet_record_is_still_not_a_verdict() {
    let e = calm();
    assert_eq!(headline(&e), Headline::Quiet);
    let n = notes(&e);
    assert!(n.contains(&Note::NothingRecorded));
    assert!(n.contains(&Note::LockNone));
    assert!(!n.contains(&Note::NoRetry));
    assert!(!checks(&e).contains(&Check::NoNewRun));
    assert!(!checks(&e).contains(&Check::TreatUnconfirmed));
}

#[test]
fn a_present_lock_is_not_proof_of_stale_or_idle() {
    let e = record(Phase::Ready, Clock::Current, Some(3600), Lock::Present, Count::NotRequested);
    assert_eq!(headline(&e), Headline::Attention);
    let n = notes(&e);
    assert!(n.contains(&Note::LockPresent));
    assert!(!n.contains(&Note::LockNone));
    assert!(!n.contains(&Note::NothingRecorded));
    assert!(n.contains(&Note::NoRetry));
    assert!(Note::LockPresent.urgent());
}

#[test]
fn an_unreadable_lock_is_not_safe() {
    let e = record(Phase::Ready, Clock::Current, Some(3600), Lock::Unknown, Count::NotRequested);
    assert_eq!(headline(&e), Headline::Attention);
    let n = notes(&e);
    assert!(n.contains(&Note::LockUnknown));
    assert!(!n.contains(&Note::NothingRecorded));
    assert!(Note::LockUnknown.urgent());
}

#[test]
fn an_attempt_newer_than_the_last_save_is_unconfirmed() {
    let newer = record(Phase::Ready, Clock::Current, Some(7200), Lock::NoneObserved, Count::NotRequested);
    assert_eq!(headline(&newer), Headline::Attention);
    assert!(notes(&newer).contains(&Note::NewerAttempt));
    assert!(checks(&newer).contains(&Check::TreatUnconfirmed));
    let same = record(Phase::Ready, Clock::Current, Some(3600), Lock::NoneObserved, Count::NotRequested);
    assert!(!notes(&same).contains(&Note::NewerAttempt));
    let older = record(Phase::Ready, Clock::Current, Some(1800), Lock::NoneObserved, Count::NotRequested);
    assert_eq!(headline(&older), Headline::Quiet);
}

#[test]
fn an_attempt_without_any_saved_slot_is_newer() {
    let Evidence::Record(mut facts) = calm() else { unreachable!() };
    facts.checkpoint.last_saved_slot = None;
    facts.last_attempt_slot = Some(3600);
    assert!(newer_attempt(&facts));
    facts.last_attempt_slot = None;
    assert!(!newer_attempt(&facts));
}

#[test]
fn other_phases_and_clock_problems_need_attention() {
    for (phase, note) in [
        (Phase::Preparing, Note::Preparing),
        (Phase::PreviewFailed, Note::PreviewHeld),
        (Phase::PolicyChanged, Note::PolicyChanged),
    ] {
        let e = record(phase, Clock::Current, Some(3600), Lock::NoneObserved, Count::NotRequested);
        assert_eq!(headline(&e), Headline::Attention);
        assert!(notes(&e).contains(&note));
    }
    for phase in [Phase::ClockBackwards, Phase::BootChanged, Phase::ClockUnavailable] {
        let e = record(phase, Clock::Current, Some(3600), Lock::NoneObserved, Count::NotRequested);
        assert_eq!(headline(&e), Headline::Attention);
        assert!(notes(&e).contains(&Note::ClockTrouble));
    }
    let now = record(Phase::Ready, Clock::BootChanged, Some(3600), Lock::NoneObserved, Count::NotRequested);
    assert_eq!(headline(&now), Headline::Attention);
    assert!(notes(&now).contains(&Note::ClockTrouble));
}

#[test]
fn a_count_is_a_caveat_not_a_success() {
    let counted = record(Phase::Ready, Clock::Current, Some(3600), Lock::NoneObserved, Count::Objects(12));
    assert!(notes(&counted).contains(&Note::CountCaveat));
    // A count never changes how strongly the record asks for care.
    assert_eq!(headline(&counted), Headline::Quiet);
    let missing = record(Phase::Ready, Clock::Current, Some(3600), Lock::NoneObserved, Count::Unavailable);
    assert!(notes(&missing).contains(&Note::CountMissing));
    assert!(!notes(&calm()).contains(&Note::CountCaveat));
    assert!(!notes(&calm()).contains(&Note::CountMissing));
}

#[test]
fn an_unavailable_original_is_unknown_and_never_quiet() {
    let e = Evidence::Unavailable;
    assert_eq!(headline(&e), Headline::Unknown);
    let n = notes(&e);
    assert_eq!(n[0], Note::OriginalUnavailable);
    assert!(n.contains(&Note::OriginalReturns));
    assert!(n.contains(&Note::NoRetry));
    assert!(!n.contains(&Note::NothingRecorded));
    let c = checks(&e);
    assert!(c.contains(&Check::OriginalKept));
    assert!(c.contains(&Check::TreatUnconfirmed));
    assert!(c.contains(&Check::NoNewRun));
}

#[test]
fn unreadable_is_unknown_and_never_safe() {
    let e = Evidence::Unreadable;
    assert_eq!(headline(&e), Headline::Unknown);
    let n = notes(&e);
    assert_eq!(n[0], Note::Unreadable);
    assert!(n.contains(&Note::NoRetry));
    assert!(!n.contains(&Note::NothingRecorded));
    assert!(!checks(&e).contains(&Check::OriginalKept));
    assert!(checks(&e).contains(&Check::TreatUnconfirmed));
}

#[test]
fn every_case_keeps_the_closing_advice_and_the_independent_ids() {
    let cases = [
        calm(),
        Evidence::Unavailable,
        Evidence::Unreadable,
        record(Phase::Intent, Clock::BootChanged, None, Lock::Present, Count::Objects(1)),
        record(Phase::Ready, Clock::Current, Some(9000), Lock::Unknown, Count::Unavailable),
    ];
    for e in cases {
        let n = notes(&e);
        for needed in [Note::KeepAsIs, Note::FullIds, Note::NewDestination] {
            assert!(n.contains(&needed));
        }
        // The fixed advice is last and in a fixed order.
        assert_eq!(&n[n.len() - 2..], [Note::FullIds, Note::NewDestination]);
        let c = checks(&e);
        for needed in [
            Check::KeepAsIs,
            Check::Pool,
            Check::Archive,
            Check::Snapshot,
            Check::RecordAndKey,
            Check::NewDestination,
        ] {
            assert!(c.contains(&needed));
        }
        // No duplicate rows.
        for (i, a) in c.iter().enumerate() {
            assert!(!c[i + 1..].contains(a));
        }
        let mut n_sorted = n.clone();
        n_sorted.dedup();
        assert_eq!(n_sorted.len(), n.len());
    }
}

#[test]
fn guidance_is_a_warning_only_where_it_must_be() {
    for urgent in [Note::Unconfirmed, Note::NoRetry, Note::Unreadable, Note::NewerAttempt] {
        assert!(urgent.urgent());
    }
    for calm in [Note::KeepAsIs, Note::FullIds, Note::NewDestination, Note::LockNone] {
        assert!(!calm.urgent());
    }
}

#[test]
fn checklist_bits_are_distinct_and_fit() {
    let mut seen = 0u32;
    for check in ALL_CHECKS {
        let bit = check.bit();
        assert_eq!(bit.count_ones(), 1);
        assert_eq!(seen & bit, 0);
        seen |= bit;
    }
}
