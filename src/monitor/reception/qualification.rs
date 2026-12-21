use super::{Cause, Issue, Tracker};
use std::collections::BTreeSet;

fn clean(tracker: &Tracker) -> u64 {
    tracker.begin().finish(false, BTreeSet::new());
    tracker.conflict_epoch().expect("complete observation")
}

#[test]
fn conflict_epoch_requires_initial_success_and_pauses_during_clean_refresh() {
    let tracker = Tracker::default();
    assert_eq!(tracker.conflict_epoch(), None);
    let startup = tracker.begin();
    assert_eq!(tracker.conflict_epoch(), None);
    startup.finish(false, BTreeSet::new());
    let reviewed = tracker.conflict_epoch().unwrap();

    let refresh = tracker.begin();
    assert_eq!(tracker.conflict_epoch(), None);
    refresh.finish(false, BTreeSet::new());
    assert_eq!(tracker.conflict_epoch(), Some(reviewed));
}

#[test]
fn conflict_epoch_rejects_old_approval_after_same_second_recovery() {
    for (partial, cause) in [(true, Cause::InvalidRecord), (false, Cause::Connection)] {
        let tracker = Tracker::default();
        let reviewed = clean(&tracker);
        // Replay the same success timestamp even if the clock ticks during retry.
        let second = tracker.0.lock().unwrap().last_success.unwrap();
        tracker
            .begin()
            .finish(partial, BTreeSet::from([Issue::unlocated(cause)]));
        assert_eq!(tracker.conflict_epoch(), None);
        let retry = tracker.begin();
        assert_eq!(tracker.conflict_epoch(), None);
        retry.finish(false, BTreeSet::new());
        tracker.0.lock().unwrap().last_success = Some(second);
        let recovered = tracker.conflict_epoch().unwrap();
        assert_ne!(recovered, reviewed);
        assert_eq!(clean(&tracker), recovered);
    }
}

#[test]
fn conflict_epoch_interrupted_pull_invalidates_review_even_after_retry() {
    let tracker = Tracker::default();
    let reviewed = clean(&tracker);
    drop(tracker.begin());
    assert_eq!(tracker.conflict_epoch(), None);
    assert_ne!(clean(&tracker), reviewed);
}

#[test]
fn conflict_epoch_late_success_cannot_clear_newer_failure() {
    let tracker = Tracker::default();
    let reviewed = clean(&tracker);
    let older = tracker.begin();
    tracker
        .begin()
        .finish(false, BTreeSet::from([Issue::unlocated(Cause::Timeout)]));
    older.finish(false, BTreeSet::new());
    assert_eq!(tracker.conflict_epoch(), None);
    assert_ne!(clean(&tracker), reviewed);
}

#[test]
fn conflict_epoch_late_failure_revokes_review_but_preserves_newer_success() {
    let tracker = Tracker::default();
    let reviewed = clean(&tracker);
    let older = tracker.begin();
    tracker.begin().finish(false, BTreeSet::new());
    assert_eq!(tracker.conflict_epoch(), None);
    older.finish(false, BTreeSet::from([Issue::unlocated(Cause::Connection)]));
    let recovered = tracker.conflict_epoch().expect("newer success still applies");
    assert_ne!(recovered, reviewed);
    assert_eq!(clean(&tracker), recovered);
}
