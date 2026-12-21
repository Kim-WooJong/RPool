use super::{Cause, Issue, Tracker};
use std::collections::BTreeSet;
use std::sync::TryLockError;

#[test]
fn pending_or_recovered_pull_cannot_consume_the_previous_approval() {
    let tracker = Tracker::default();
    assert!(tracker.hold_conflict(0).is_none());
    tracker.begin().finish(false, BTreeSet::new());
    let epoch = tracker.conflict_epoch().unwrap();
    let pending = tracker.begin();
    assert!(tracker.hold_conflict(epoch).is_none());
    pending.finish(true, BTreeSet::from([Issue::unlocated(Cause::MissingRecord)]));
    tracker.begin().finish(false, BTreeSet::new());
    assert!(tracker.hold_conflict(epoch).is_none());
    let fresh = tracker.conflict_epoch().unwrap();
    assert_ne!(fresh, epoch);
    assert!(tracker.hold_conflict(fresh).is_some());
}

#[test]
fn final_decision_excludes_a_new_pull_but_does_not_block_status_reads() {
    let tracker = Tracker::default();
    tracker.begin().finish(false, BTreeSet::new());
    let epoch = tracker.conflict_epoch().unwrap();
    let commit = tracker.hold_conflict(epoch).unwrap();
    std::thread::scope(|s| {
        s.spawn(|| {
            assert!(matches!(tracker.1.try_lock(), Err(TryLockError::WouldBlock)));
            assert!(tracker.snapshot(30).unwrap().failure.is_none());
        }).join().unwrap();
    });
    drop(commit);
    let next = tracker.begin();
    assert!(tracker.conflict_epoch().is_none());
    next.finish(false, BTreeSet::new());
    assert_eq!(tracker.conflict_epoch(), Some(epoch));
}
