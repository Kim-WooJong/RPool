//! Pure, session-only state for the optional schedule monitor. No UI, no I/O,
//! no clock reads: callers pass the instants. Nothing here is persisted and
//! nothing here can start a backup or notify outside the application.

use crate::protection::readiness::{AlertKind, ScheduleReport};
use std::time::{Duration, Instant};

/// Pause between the end of one check and the start of the next. Measured from
/// the end, so two checks can never overlap.
pub(super) const REFRESH: Duration = Duration::from_secs(60);

/// What one successful read said, reduced to what the tracker needs. Holds no
/// path, identifier or policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Reading {
    pub alert: AlertKind,
    /// Recorded plus unrecorded missed slots.
    pub missed: u64,
}

impl Reading {
    pub(super) fn of(report: &ScheduleReport) -> Self {
        Self {
            alert: report.alert(),
            missed: report
                .missed_slots
                .saturating_add(report.unrecorded_missed_slots),
        }
    }
}

/// The latest observation. A failed read is its own value: it is unknown, not
/// a pass and not any particular failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    Unreadable,
    Alert(AlertKind),
}

impl Seen {
    /// Failures and an unknown state call for the user; due and preparing are
    /// ordinary activity, clear is quiet. An outside-window notice is not a
    /// failure either, but it is never an all-clear (see `ends_episode`).
    pub(super) fn needs_attention(self) -> bool {
        match self {
            Self::Unreadable => true,
            Self::Alert(kind) => failure_bit(kind) != 0,
        }
    }
}

/// One bit per failure kind; 0 for activity, notices and clear. Exhaustive on
/// purpose: a new kind must be classified here. A held scope and an expired
/// scope are attention states: the schedule is not running new work.
fn failure_bit(kind: AlertKind) -> u8 {
    match kind {
        AlertKind::PreviewFailed => 1,
        AlertKind::Unconfirmed => 2,
        AlertKind::PolicyChanged => 4,
        AlertKind::Clock => 8,
        AlertKind::Missed => 16,
        AlertKind::ScopeHeld => 32,
        AlertKind::Expired => 64,
        AlertKind::Due | AlertKind::Preparing | AlertKind::OutsideWindow | AlertKind::Clear => 0,
    }
}

/// Whether a reading that is not a failure closes the current episode. Due,
/// preparing and clear do. Being outside the allowed window is only a notice
/// about the present time: it clears nothing, so an earlier failure (for
/// example missed slots) stays in the same episode and a pending unseen
/// warning is kept. Failure kinds never close an episode.
fn ends_episode(kind: AlertKind) -> bool {
    match kind {
        AlertKind::Due | AlertKind::Preparing | AlertKind::Clear => true,
        AlertKind::OutsideWindow
        | AlertKind::PreviewFailed
        | AlertKind::Unconfirmed
        | AlertKind::PolicyChanged
        | AlertKind::Clock
        | AlertKind::Missed
        | AlertKind::ScopeHeld
        | AlertKind::Expired => false,
    }
}

/// The state after the latest check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Status {
    pub seen: Seen,
    /// Missed slots in total at the last readable check.
    pub missed: u64,
    /// Missed slots added since the previous readable check; 0 on the first.
    pub new_missed: u64,
    /// Consecutive failed reads, 0 when the last read worked.
    pub unreadable: u32,
    /// Whether this check started something worth announcing again.
    pub fresh: bool,
}

/// Deduplicates warnings per episode. An episode is a run of failing checks;
/// failed reads do not end it, an activity or clear check does.
#[derive(Default)]
pub(super) struct Tracker {
    status: Option<Status>,
    /// Last readable alert; None until one read worked.
    last: Option<AlertKind>,
    missed: u64,
    unreadable: u32,
    /// Failure kinds already announced in this episode.
    announced: u8,
    /// A fresh warning the user has not marked as seen.
    unseen: bool,
}

impl Tracker {
    pub(super) fn status(&self) -> Option<Status> {
        self.status
    }

    pub(super) fn unseen(&self) -> bool {
        self.unseen
    }

    /// Keeps the warning visible but stops emphasizing it.
    pub(super) fn dismiss(&mut self) {
        self.unseen = false;
    }

    /// Records one completed check; None is a failed or untrustworthy read.
    pub(super) fn observe(&mut self, reading: Option<Reading>) -> Status {
        let status = match reading {
            None => {
                self.unreadable = self.unreadable.saturating_add(1);
                Status {
                    seen: Seen::Unreadable,
                    missed: self.missed,
                    new_missed: 0,
                    unreadable: self.unreadable,
                    // Once per streak; later failures repeat nothing new.
                    fresh: self.unreadable == 1,
                }
            }
            Some(read) => {
                self.unreadable = 0;
                let new_missed = match self.last {
                    Some(_) => read.missed.saturating_sub(self.missed),
                    None => 0,
                };
                let bit = failure_bit(read.alert);
                let fresh = bit != 0 && (self.announced & bit == 0 || new_missed > 0);
                if bit != 0 {
                    self.announced |= bit;
                } else if ends_episode(read.alert) {
                    self.announced = 0;
                }
                self.last = Some(read.alert);
                self.missed = read.missed;
                Status {
                    seen: Seen::Alert(read.alert),
                    missed: read.missed,
                    new_missed,
                    unreadable: 0,
                    fresh,
                }
            }
        };
        let closes = matches!(status.seen, Seen::Alert(kind) if ends_episode(kind));
        if status.fresh {
            self.unseen = true;
        } else if closes {
            self.unseen = false;
        }
        self.status = Some(status);
        status
    }
}

/// Spacing of checks, independent of the clock the schedule itself reports.
#[derive(Clone, Copy, Debug)]
pub(super) struct Pace {
    next: Instant,
}

impl Pace {
    /// The first check is due at once.
    pub(super) fn starting(now: Instant) -> Self {
        Self { next: now }
    }

    /// Time left until the next check; zero when it is due.
    pub(super) fn due_in(&self, now: Instant) -> Duration {
        self.next.saturating_duration_since(now)
    }

    /// A check ended: the next one waits a full interval from here.
    pub(super) fn finished(&mut self, now: Instant) {
        self.next = now + REFRESH;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protection::readiness::{Clock, Phase};

    fn read(alert: AlertKind, missed: u64) -> Option<Reading> {
        Some(Reading { alert, missed })
    }

    fn report(phase: Phase, clock: Clock) -> ScheduleReport {
        ScheduleReport {
            phase,
            clock,
            interval_seconds: 3_600,
            next_due: 36_000,
            last_saved_slot: Some(32_400),
            missed_slots: 0,
            unrecorded_missed_slots: 0,
            due: false,
        }
    }

    #[test]
    fn first_failure_is_fresh_and_a_repeat_is_not() {
        let mut t = Tracker::default();
        let first = t.observe(read(AlertKind::PreviewFailed, 0));
        assert!(first.fresh && t.unseen());
        assert_eq!(first.new_missed, 0);
        let again = t.observe(read(AlertKind::PreviewFailed, 0));
        assert!(!again.fresh);
        // Still unseen and still needing attention until dismissed.
        assert!(t.unseen() && again.seen.needs_attention());
        t.dismiss();
        assert!(!t.unseen());
        assert!(!t.observe(read(AlertKind::PreviewFailed, 0)).fresh);
        assert!(!t.unseen());
    }

    #[test]
    fn new_missed_slots_are_fresh_and_counted_once() {
        let mut t = Tracker::default();
        assert!(t.observe(read(AlertKind::Missed, 2)).fresh);
        t.dismiss();
        let same = t.observe(read(AlertKind::Missed, 2));
        assert!(!same.fresh && same.new_missed == 0);
        let more = t.observe(read(AlertKind::Missed, 5));
        assert!(more.fresh && more.new_missed == 3 && more.missed == 5);
        assert!(t.unseen());
        t.dismiss();
        // A smaller count is not new and does not end the episode.
        let fewer = t.observe(read(AlertKind::Missed, 4));
        assert!(!fewer.fresh && fewer.new_missed == 0);
        assert!(t.observe(read(AlertKind::Missed, 5)).new_missed == 1);
    }

    #[test]
    fn new_missed_slots_under_a_higher_priority_kind_still_count() {
        let mut t = Tracker::default();
        t.observe(read(AlertKind::Unconfirmed, 1));
        t.dismiss();
        let s = t.observe(read(AlertKind::Unconfirmed, 3));
        assert!(s.fresh && s.new_missed == 2);
    }

    #[test]
    fn clear_ends_the_episode() {
        let mut t = Tracker::default();
        t.observe(read(AlertKind::Missed, 3));
        t.dismiss();
        let clear = t.observe(read(AlertKind::Clear, 0));
        assert!(!clear.fresh && !clear.seen.needs_attention() && !t.unseen());
        let back = t.observe(read(AlertKind::Missed, 2));
        assert!(back.fresh && back.new_missed == 2);
    }

    #[test]
    fn activity_is_not_a_failure_but_ends_the_episode() {
        for activity in [AlertKind::Due, AlertKind::Preparing, AlertKind::Clear] {
            let mut t = Tracker::default();
            let s = t.observe(read(activity, 0));
            assert!(!s.fresh && !s.seen.needs_attention() && !t.unseen());
        }
        let mut t = Tracker::default();
        t.observe(read(AlertKind::PreviewFailed, 0));
        t.dismiss();
        assert!(!t.observe(read(AlertKind::Preparing, 0)).fresh);
        // The retried preview failing again is a new episode.
        assert!(t.observe(read(AlertKind::PreviewFailed, 0)).fresh);
    }

    #[test]
    fn each_failure_kind_is_announced_once_per_episode() {
        let mut t = Tracker::default();
        assert!(t.observe(read(AlertKind::Missed, 1)).fresh);
        assert!(t.observe(read(AlertKind::Clock, 1)).fresh);
        assert!(t.observe(read(AlertKind::Unconfirmed, 1)).fresh);
        assert!(t.observe(read(AlertKind::PolicyChanged, 1)).fresh);
        assert!(t.observe(read(AlertKind::PreviewFailed, 1)).fresh);
        for kind in [
            AlertKind::Missed,
            AlertKind::Clock,
            AlertKind::Unconfirmed,
            AlertKind::PolicyChanged,
            AlertKind::PreviewFailed,
        ] {
            assert!(!t.observe(read(kind, 1)).fresh, "{kind:?}");
        }
    }

    #[test]
    fn every_failure_kind_needs_attention() {
        for kind in [
            AlertKind::PreviewFailed,
            AlertKind::Unconfirmed,
            AlertKind::PolicyChanged,
            AlertKind::Clock,
            AlertKind::Missed,
        ] {
            assert!(Seen::Alert(kind).needs_attention(), "{kind:?}");
        }
        assert!(Seen::Unreadable.needs_attention());
    }

    #[test]
    fn a_failed_read_is_unknown_announced_once_and_keeps_the_episode() {
        let mut t = Tracker::default();
        t.observe(read(AlertKind::Missed, 3));
        t.dismiss();
        let first = t.observe(None);
        assert!(first.fresh && first.seen == Seen::Unreadable && first.unreadable == 1);
        assert_eq!(first.new_missed, 0);
        t.dismiss();
        let second = t.observe(None);
        assert!(!second.fresh && second.unreadable == 2 && !t.unseen());
        // The same warning after the outage is not announced again.
        let back = t.observe(read(AlertKind::Missed, 3));
        assert!(!back.fresh && back.unreadable == 0 && back.new_missed == 0);
        // A new outage is a new streak.
        assert!(t.observe(None).fresh);
    }

    #[test]
    fn a_failed_first_read_is_unknown_and_not_a_clear() {
        let mut t = Tracker::default();
        let s = t.observe(None);
        assert!(s.fresh && s.seen.needs_attention() && t.unseen());
        // No baseline yet, so the first readable check reports no "new" slots.
        let first = t.observe(read(AlertKind::Missed, 4));
        assert!(first.fresh && first.new_missed == 0);
    }

    #[test]
    fn an_unreadable_streak_does_not_overflow() {
        let mut t = Tracker::default();
        t.unreadable = u32::MAX;
        assert_eq!(t.observe(None).unreadable, u32::MAX);
    }

    #[test]
    fn pace_never_overlaps_and_starts_at_once() {
        let now = Instant::now();
        let mut pace = Pace::starting(now);
        assert_eq!(pace.due_in(now), Duration::ZERO);
        pace.finished(now);
        assert_eq!(pace.due_in(now), REFRESH);
        assert_eq!(
            pace.due_in(now + Duration::from_secs(45)),
            Duration::from_secs(15)
        );
        assert_eq!(pace.due_in(now + REFRESH), Duration::ZERO);
        assert_eq!(pace.due_in(now + REFRESH * 3), Duration::ZERO);
    }

    // Contract with the shared classification, only where it is unambiguous.
    #[test]
    fn readings_follow_the_shared_classification() {
        let failed = report(Phase::PreviewFailed, Clock::Current);
        assert_eq!(Reading::of(&failed).alert, AlertKind::PreviewFailed);
        assert_eq!(
            Reading::of(&report(Phase::Uncertain, Clock::Current)).alert,
            AlertKind::Unconfirmed
        );
        assert_eq!(
            Reading::of(&report(Phase::Ready, Clock::Backwards)).alert,
            AlertKind::Clock
        );
        assert_eq!(
            Reading::of(&report(Phase::Ready, Clock::Current)).alert,
            AlertKind::Clear
        );
        let mut missed = report(Phase::Ready, Clock::Current);
        missed.missed_slots = 2;
        missed.due = true;
        missed.unrecorded_missed_slots = 1;
        let read = Reading::of(&missed);
        assert_eq!(read.missed, 3);
        assert!(read.alert != AlertKind::Clear);
    }

    #[test]
    fn missed_total_saturates() {
        let mut r = report(Phase::Ready, Clock::Current);
        r.missed_slots = u64::MAX;
        r.unrecorded_missed_slots = 1;
        assert_eq!(Reading::of(&r).missed, u64::MAX);
    }
}
