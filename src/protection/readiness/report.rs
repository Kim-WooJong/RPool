//! A strict local evidence boundary shared by the CLI and its GUI child.
use serde::{Deserialize, Serialize};

const SCHEMA: &str = "rpool.readiness.v1";

/// Wire spellings and order must match the existing scheduler checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Phase {
    Ready,
    Preparing,
    Intent,
    PreviewFailed,
    PolicyChanged,
    ClockBackwards,
    BootChanged,
    ClockUnavailable,
    Uncertain,
    /// Scoped (R9) cap hold awaiting human review. Entered only before intent
    /// or together with a reconciled save; neither a failure nor "no save".
    ScopeHeld,
}

/// Current observation, distinct from a phase recorded by an earlier process.
/// The last three only replace `Current` for a scoped job: each still means a
/// trusted sample, never permission to dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Clock {
    Current,
    Backwards,
    BootChanged,
    Unavailable,
    /// Scoped job, trusted sample inside its daily UTC window, before expiry.
    WindowOpen,
    /// Scoped job, trusted sample outside its daily UTC window, before expiry.
    OutsideWindow,
    /// Scoped job, trusted sample at or after its grant expiry.
    Expired,
}

impl Clock {
    /// Same boot and not behind the journal, scoped or not.
    pub(super) fn trusted(self) -> bool {
        !matches!(self, Self::Backwards | Self::BootChanged | Self::Unavailable)
    }

    /// Only these observations can accompany a due slot.
    pub(super) fn admits_due(self) -> bool {
        matches!(self, Self::Current | Self::WindowOpen)
    }
}

/// Only slot metadata; no policy, root identities, boot ID or credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScheduleReport {
    pub phase: Phase,
    pub clock: Clock,
    pub interval_seconds: u64,
    pub next_due: u64,
    pub last_saved_slot: Option<u64>,
    pub missed_slots: u64,
    pub unrecorded_missed_slots: u64,
    pub due: bool,
}

impl ScheduleReport {
    /// `due` is an observation, never permission to run a job.
    pub(super) fn valid(&self) -> bool {
        (60..=31_536_000).contains(&self.interval_seconds)
            && self.next_due > self.interval_seconds
            && self.last_saved_slot.is_none_or(|s| {
                s > 0 && s < self.next_due && (self.next_due - s) % self.interval_seconds == 0
            })
            && (!self.due || (self.phase == Phase::Ready && self.clock.admits_due()))
            // A scope hold exists only for a scoped job, whose trusted clock is
            // always reported as a scoped observation, never plain `current`.
            && (self.phase != Phase::ScopeHeld || self.clock != Clock::Current)
            && (self.due || self.unrecorded_missed_slots == 0)
            && self
                .missed_slots
                .checked_add(self.unrecorded_missed_slots)
                .is_some()
    }
}

/// A verified result never includes the selection or key, even in Debug output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Report {
    Schedule(ScheduleReport),
    Recovery,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Envelope {
    schema: String,
    remote_verified: bool,
    restore_verified: bool,
    evidence: Evidence,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Evidence {
    Schedule {
        checkpoint: ScheduleReport,
    },
    Recovery {
        authenticated: bool,
        selection_matches: bool,
    },
}

impl Report {
    pub(super) fn envelope(self) -> Envelope {
        Envelope {
            schema: SCHEMA.into(),
            remote_verified: false,
            restore_verified: false,
            evidence: match self {
                Self::Schedule(checkpoint) => Evidence::Schedule { checkpoint },
                Self::Recovery => Evidence::Recovery {
                    authenticated: true,
                    selection_matches: true,
                },
            },
        }
    }

    /// Reject extra fields, ambiguous state, version drift or inflated claims.
    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > 4096 {
            return None;
        }
        let line = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        if line.contains(&b'\n') {
            return None;
        }
        let wire: Envelope = serde_json::from_slice(line).ok()?;
        if wire.schema != SCHEMA || wire.remote_verified || wire.restore_verified {
            return None;
        }
        // Serialize in the fixed field order too: a lost nullable field must not
        // silently become a valid 'never saved' observation.
        if serde_json::to_vec(&wire).ok()? != line {
            return None;
        }
        match wire.evidence {
            Evidence::Schedule { checkpoint } if checkpoint.valid() => {
                Some(Self::Schedule(checkpoint))
            }
            Evidence::Recovery {
                authenticated: true,
                selection_matches: true,
            } => Some(Self::Recovery),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_confuse_local_evidence_with_remote_or_restored_data() {
        let mut result = Report::Recovery.envelope();
        let bytes = serde_json::to_vec(&result).unwrap();
        assert_eq!(Report::parse(&bytes), Some(Report::Recovery));
        assert!(Report::parse(&[bytes.clone(), bytes].concat()).is_none());
        result.restore_verified = true;
        assert!(Report::parse(&serde_json::to_vec(&result).unwrap()).is_none());
        result.restore_verified = false;
        result.remote_verified = true;
        assert!(Report::parse(&serde_json::to_vec(&result).unwrap()).is_none());
    }

    #[test]
    fn a_due_slot_requires_a_ready_phase_and_a_valid_clock() {
        let mut entry = ScheduleReport {
            phase: Phase::Ready,
            clock: Clock::Current,
            interval_seconds: 60,
            next_due: 220,
            last_saved_slot: Some(160),
            missed_slots: 1,
            unrecorded_missed_slots: 2,
            due: true,
        };
        assert!(entry.valid());
        entry.clock = Clock::BootChanged;
        assert!(!entry.valid());
        entry.clock = Clock::Current;
        entry.phase = Phase::Intent;
        assert!(!entry.valid());
        entry.due = false;
        entry.unrecorded_missed_slots = 0;
        assert!(entry.valid());
    }
}
