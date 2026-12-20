//! R9 review: only a scope cap hold is releasable, and only by a human review
//! that neither replays the claimed slot nor crosses a clock or boot barrier.
use super::{Phase, Timeline};

fn claimed(now: u64) -> Timeline {
    let mut time = Timeline::new(100, 60).unwrap();
    assert!(time.observe(now, Some(true)));
    time.start(60).unwrap();
    assert_eq!(time.phase, Phase::Preparing);
    time
}

#[test]
fn pre_intent_hold_records_the_claim_missed_and_never_replays_it() {
    let mut time = claimed(160);
    time.phase = Phase::ScopeHeld;
    time.recover();
    assert_eq!(time.phase, Phase::ScopeHeld);
    assert!(time.clone().start(60).is_err());
    time.reviewed(60, 170, Some(true)).unwrap();
    assert_eq!(time.phase, Phase::Ready);
    assert_eq!(time.missed_slots, 1);
    assert_eq!(time.last_missed_slot, Some(160));
    assert_eq!(time.last_attempt_slot, None);
    assert_eq!(time.last_saved_slot, None);
    assert_eq!(time.observed_at, 170);
    assert_eq!(time.next_due, 220);
    assert!(time.observe(219, Some(true)));
    time.start(60).unwrap();
    assert_eq!(time.phase, Phase::Ready);
    assert!(time.observe(220, Some(true)));
    time.start(60).unwrap();
    assert_eq!(time.last_attempt_slot, Some(220));
}

#[test]
fn post_save_hold_keeps_the_reconciled_save() {
    let mut time = claimed(160);
    time.intent(60).unwrap();
    time.saved(60).unwrap();
    time.phase = Phase::ScopeHeld;
    time.reviewed(60, 200, Some(true)).unwrap();
    assert_eq!(time.phase, Phase::Ready);
    assert_eq!(time.last_saved_slot, Some(160));
    assert_eq!(time.last_attempt_slot, Some(160));
    assert_eq!(time.missed_slots, 0);
}

#[test]
fn no_other_hold_or_intent_is_ever_released() {
    for phase in [
        Phase::Ready,
        Phase::Preparing,
        Phase::Intent,
        Phase::PreviewFailed,
        Phase::PolicyChanged,
        Phase::ClockBackwards,
        Phase::BootChanged,
        Phase::ClockUnavailable,
        Phase::Uncertain,
    ] {
        let mut time = claimed(160);
        time.phase = phase;
        let before = time.clone();
        assert!(time.reviewed(60, 170, Some(true)).is_err(), "{phase:?}");
        assert!(time == before, "{phase:?}");
    }
}

#[test]
fn review_needs_a_trusted_clock_and_keeps_a_boot_change_barrier() {
    let mut held = claimed(160);
    held.phase = Phase::ScopeHeld;
    for (now, boot) in [(170, None), (159, Some(true)), (159, Some(false))] {
        let mut time = held.clone();
        assert!(time.reviewed(60, now, boot).is_err());
        assert!(time == held);
    }
    for interval in [0, 59, 31_536_001] {
        let mut time = held.clone();
        assert!(time.reviewed(interval, 170, Some(true)).is_err());
        assert!(time == held);
    }
    let mut time = held.clone();
    time.missed_slots = u64::MAX;
    let before = time.clone();
    assert!(time.reviewed(60, 170, Some(true)).is_err());
    assert!(time == before);
    // A reboot during the hold still needs its own explicit renewal.
    let mut time = held;
    time.reviewed(60, 400, Some(false)).unwrap();
    assert_eq!(time.phase, Phase::BootChanged);
    assert_eq!(time.last_attempt_slot, time.last_saved_slot);
    assert!(time.clone().start(60).is_err());
    time.renew("a", "b".into(), 400, 60).unwrap();
    assert_eq!(time.phase, Phase::Ready);
}

#[test]
fn scope_hold_serializes_within_the_v1_field_set() {
    let mut time = claimed(160);
    time.phase = Phase::ScopeHeld;
    let value = serde_json::to_value(&time).unwrap();
    assert_eq!(value["phase"], "scope-held");
    assert_eq!(value.as_object().unwrap().len(), 8);
    let back: Timeline = serde_json::from_value(value).unwrap();
    assert!(back == time);
}
