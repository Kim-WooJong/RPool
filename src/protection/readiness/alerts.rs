//! Local projections only. No sink, persistent subscription, or implicit dispatch.
use super::{Clock, Phase, ScheduleReport};
use serde::Serialize;
use serde_json::{json, Value};

/// A single lead message; counters and the original phase remain available too.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AlertKind {
    /// Preview was rejected before dispatch.
    PreviewFailed,
    /// A save might be in flight or committed. Never infer that it failed.
    Unconfirmed,
    /// The saved input policy could not be matched.
    PolicyChanged,
    /// Boot identity or time continuity requires human attention.
    Clock,
    /// At least one past slot was skipped.
    Missed,
    /// The next slot is actionable by its existing owner, not a failure.
    Due,
    /// Claimed pre-dispatch work is not a failed backup.
    Preparing,
    /// A scoped job's byte cap stopped it for human review. Not a failed
    /// backup and not proof that nothing was saved: a reconciled save may
    /// have been recorded in the same commit.
    ScopeHeld,
    /// A scoped grant has expired; no further save is ever started under it.
    Expired,
    /// A scoped job is outside its daily UTC window. Not a failure; nothing
    /// is due in this observation.
    OutsideWindow,
    /// No alert in this observation. Not evidence of a working restore.
    Clear,
}

impl ScheduleReport {
    /// A possible write always takes precedence over clock or cadence issues.
    /// Recorded holds (including a scope hold) come before the current clock;
    /// an untrusted clock comes before any scoped window or expiry reading,
    /// which are only ever taken from a trusted sample. Expiry outranks the
    /// cumulative missed counters, which never clear; a closed window does not.
    pub(crate) fn alert(&self) -> AlertKind {
        match self.phase {
            Phase::Intent | Phase::Uncertain => AlertKind::Unconfirmed,
            Phase::PreviewFailed => AlertKind::PreviewFailed,
            Phase::PolicyChanged => AlertKind::PolicyChanged,
            Phase::ClockBackwards | Phase::ClockUnavailable | Phase::BootChanged => {
                AlertKind::Clock
            }
            Phase::ScopeHeld => AlertKind::ScopeHeld,
            _ if !self.clock.trusted() => AlertKind::Clock,
            Phase::Preparing => AlertKind::Preparing,
            Phase::Ready if self.clock == Clock::Expired => AlertKind::Expired,
            Phase::Ready if self.missed_slots != 0 || self.unrecorded_missed_slots != 0 => {
                AlertKind::Missed
            }
            Phase::Ready if self.clock == Clock::OutsideWindow => AlertKind::OutsideWindow,
            Phase::Ready if self.due => AlertKind::Due,
            Phase::Ready => AlertKind::Clear,
        }
    }

    /// Only explicitly permitted non-identifying fields. Operators can deduplicate
    /// on kind, phase, clock, last saved slot and the cumulative gap counters.
    pub(super) fn alert_data(&self) -> Value {
        let kind = self.alert();
        let (severity, action) = match kind {
            AlertKind::PreviewFailed => ("error", "inspect_source_and_preview"),
            AlertKind::Unconfirmed => ("attention", "check_owner_and_reconcile_without_retry"),
            AlertKind::PolicyChanged => ("error", "verify_original_inputs"),
            AlertKind::Clock => ("attention", "review_clock_and_boot"),
            AlertKind::Missed => ("warning", "review_missed_slots"),
            AlertKind::Due => ("info", "check_schedule_owner"),
            AlertKind::Preparing => ("info", "observe_current_owner"),
            AlertKind::ScopeHeld => ("attention", "review_scope_hold_without_retry"),
            AlertKind::Expired => ("warning", "review_expired_grant"),
            AlertKind::OutsideWindow => ("info", "none_until_window"),
            AlertKind::Clear => ("none", "none"),
        };
        json!({"schema":"rpool.schedule.alerts.v1", "kind":kind, "severity":severity,
            "action":action, "phase":self.phase, "clock":self.clock,
            "last_saved_slot":self.last_saved_slot, "next_due":self.next_due, "due":self.due,
            "missed_slots":self.missed_slots, "unrecorded_missed_slots":self.unrecorded_missed_slots,
            "automatic_retry":false, "remote_verified":false, "restore_verified":false})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ready() -> ScheduleReport {
        ScheduleReport {
            phase: Phase::Ready,
            clock: Clock::Current,
            interval_seconds: 60,
            next_due: 160,
            last_saved_slot: None,
            missed_slots: 0,
            unrecorded_missed_slots: 0,
            due: false,
        }
    }
    #[test]
    fn ambiguous_write_never_becomes_a_retry_or_a_missed_run() {
        let mut s = ready();
        s.missed_slots = 2;
        s.clock = Clock::BootChanged;
        for phase in [Phase::Intent, Phase::Uncertain] {
            s.phase = phase;
            let data = s.alert_data();
            assert_eq!(data["kind"], "unconfirmed");
            assert_eq!(data["automatic_retry"], false);
            assert_eq!(data["remote_verified"], false);
            assert_eq!(data["restore_verified"], false);
        }
    }
    #[test]
    fn due_is_not_a_failure_and_misses_are_not_cleared_by_a_save() {
        let mut s = ready();
        assert_eq!(s.alert(), AlertKind::Clear);
        s.due = true;
        assert_eq!(s.alert_data()["severity"], "info");
        s.unrecorded_missed_slots = 1;
        assert_eq!(s.alert(), AlertKind::Missed);
        s.due = false;
        s.unrecorded_missed_slots = 0;
        s.missed_slots = 1;
        s.last_saved_slot = Some(100);
        assert_eq!(s.alert(), AlertKind::Missed);
        s.clock = Clock::Unavailable;
        assert_eq!(s.alert(), AlertKind::Clock);
        s.phase = Phase::PreviewFailed;
        assert_eq!(s.alert(), AlertKind::PreviewFailed);
    }
}
