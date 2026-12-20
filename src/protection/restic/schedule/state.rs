//! Slot arithmetic is independent of process lifetime and polling frequency.
//! Every non-ready state is a barrier on restart, including pre-save intent.
#![cfg(any(test, target_os = "linux", target_os = "macos"))]
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

/// Canonical serialization prevents ambiguous field boundaries.
pub(super) fn checksum(key: blake3::Hash, time: &Timeline, generation: &str) -> Result<String> {
    let mut h = blake3::Hasher::new();
    h.update(key.as_bytes());
    h.update(&serde_json::to_vec(&(time, generation))?);
    Ok(h.finalize().to_hex().to_string())
}

/// Only `Ready` may claim a slot; the remaining phases are active or held.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Phase {
    /// No dispatch outstanding.
    Ready,
    /// Slot claimed but no authorization to mutate yet.
    Preparing,
    /// Save may have started; never resend on restart.
    Intent,
    /// Preparation failed or the previous owner stopped during preview.
    PreviewFailed,
    /// Cannot establish the original inputs and generation.
    PolicyChanged,
    /// A sample precedes the durable high-water mark.
    ClockBackwards,
    /// Standing consent does not cross kernel sessions.
    BootChanged,
    /// The kernel session could not be established.
    ClockUnavailable,
    /// Dispatch was authorized but completion cannot be proven.
    Uncertain,
    /// A scoped job's byte cap was exceeded before intent or by a reconciled
    /// save. Only explicit human review clears it; never a new grant.
    ScopeHeld,
}

/// Public status fields only. The journal also holds private policy and
/// generation commitments which must not be serialized into CLI output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Timeline {
    /// Current state, including persistent failure alerts.
    pub phase: Phase,
    /// Anchor for interval boundaries, in Unix seconds.
    pub enrolled_at: u64,
    /// Last accepted clock sample.
    pub observed_at: u64,
    /// First slot not yet claimed or skipped.
    pub next_due: u64,
    /// Scheduled time of the most recent claim.
    pub last_attempt_slot: Option<u64>,
    /// Scheduled time of the most recent reconciled save.
    pub last_saved_slot: Option<u64>,
    /// Cumulative skipped slots, never cleared by a successful save.
    pub missed_slots: u64,
    /// Latest expired slot not attempted.
    pub last_missed_slot: Option<u64>,
    /// Only present after an explicit post-reboot renewal. Never printed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewed_boot: Option<String>,
}

impl Timeline {
    /// Grant starts after one full interval; enrolment never saves.
    pub fn new(now: u64, interval: u64) -> Result<Self> {
        ensure!(
            now > 0 && (60..=31_536_000).contains(&interval),
            "clock or interval"
        );
        Ok(Self {
            phase: Phase::Ready,
            enrolled_at: now,
            observed_at: now,
            next_due: now.checked_add(interval).context("time overflow")?,
            last_attempt_slot: None,
            last_saved_slot: None,
            missed_slots: 0,
            last_missed_slot: None,
            renewed_boot: None,
        })
    }

    /// A stopped owner cannot leave behind a reusable dispatch authorization.
    pub fn recover(&mut self) {
        self.phase = match self.phase {
            Phase::Preparing => Phase::PreviewFailed,
            Phase::Intent => Phase::Uncertain,
            other => other,
        };
    }

    /// Sample before choosing a slot, just before intent, and after dispatch.
    /// An invalid post-dispatch clock cannot prove that no save occurred.
    pub fn observe(&mut self, now: u64, same_boot: Option<bool>) -> bool {
        let issue = match same_boot {
            None => Phase::ClockUnavailable,
            Some(false) => Phase::BootChanged,
            Some(true) if now < self.observed_at => Phase::ClockBackwards,
            Some(true) => {
                self.observed_at = now;
                return true;
            }
        };
        self.phase = if self.phase == Phase::Intent {
            Phase::Uncertain
        } else {
            issue
        };
        false
    }

    /// Count every elapsed slot once. At wake only the newest is actionable;
    /// while busy even the newest elapsed slot is missed, never a queued retry.
    fn advance(&mut self, interval: u64, claim: bool) -> Result<()> {
        let Some(delay) = self.observed_at.checked_sub(self.next_due) else {
            return Ok(());
        };
        let latest = self.observed_at - delay % interval;
        let missed = delay / interval + u64::from(!claim);
        let next = latest.checked_add(interval).context("time overflow")?;
        if missed != 0 {
            self.missed_slots = self
                .missed_slots
                .checked_add(missed)
                .context("missed overflow")?;
            self.last_missed_slot = Some(if claim { latest - interval } else { latest });
        }
        if claim {
            self.last_attempt_slot = Some(latest);
            self.phase = Phase::Preparing;
        }
        self.next_due = next;
        Ok(())
    }

    /// Claim at most one due slot from a ready checkpoint.
    pub fn start(&mut self, interval: u64) -> Result<()> {
        ensure!(self.phase == Phase::Ready, "held job");
        self.advance(interval, true)
    }

    /// A new boot never clears an uncertain, failed or in-flight operation.
    /// Reauthorization itself cannot dispatch; past slots are all recorded missed.
    pub fn renew(
        &mut self,
        original: &str,
        current: String,
        now: u64,
        interval: u64,
    ) -> Result<()> {
        ensure!(
            matches!(self.phase, Phase::Ready | Phase::BootChanged)
                && self.last_attempt_slot == self.last_saved_slot
                && now >= self.observed_at
                && self.renewed_boot.as_deref().unwrap_or(original) != current
                && !current.is_empty()
                && (60..=31_536_000).contains(&interval),
            "not a clean boot transition"
        );
        self.observed_at = now;
        self.advance(interval, false)?;
        self.renewed_boot = Some(current);
        self.phase = Phase::Ready;
        Ok(())
    }

    /// Enter the pre-dispatch barrier; caller must persist it first.
    pub fn intent(&mut self, interval: u64) -> Result<()> {
        ensure!(self.phase == Phase::Preparing, "not preparing");
        self.advance(interval, false)?;
        self.phase = Phase::Intent;
        Ok(())
    }

    /// Close a claim refused before intent because local room was proven short.
    /// The claimed slot and any slots elapsed while preparing are each missed
    /// once; `last_attempt_slot` returns to `last_saved_slot` so `Ready`
    /// keeps its invariant. Only the next regular slot is claimable: no retry,
    /// no rescheduling, and any other hold is left untouched. All or nothing.
    pub fn refused(&mut self, interval: u64) -> Result<()> {
        ensure!(self.phase == Phase::Preparing, "not preparing");
        let slot = self.last_attempt_slot.context("missing slot")?;
        let mut next = self.clone();
        next.missed_slots = next
            .missed_slots
            .checked_add(1)
            .context("missed overflow")?;
        next.last_missed_slot = Some(slot);
        next.advance(interval, false)?;
        next.last_attempt_slot = next.last_saved_slot;
        next.phase = Phase::Ready;
        *self = next;
        Ok(())
    }

    /// Release a scope cap hold after human review. `ScopeHeld` is only ever
    /// entered strictly before intent or after a reconciled save, so this never
    /// clears intent, uncertainty, or a clock, boot or policy hold. A claimed,
    /// unsaved slot is recorded missed once, exactly like a refusal. A changed
    /// boot ends in `BootChanged`, which still needs its own renewal.
    pub fn reviewed(&mut self, interval: u64, now: u64, same_boot: Option<bool>) -> Result<()> {
        ensure!(
            self.phase == Phase::ScopeHeld
                && same_boot.is_some()
                && now >= self.observed_at
                && (60..=31_536_000).contains(&interval),
            "not a reviewable scope hold"
        );
        let mut next = self.clone();
        if next.last_attempt_slot == next.last_saved_slot {
            next.phase = Phase::Ready;
        } else {
            next.phase = Phase::Preparing;
            next.refused(interval)?;
        }
        next.observe(now, same_boot);
        *self = next;
        Ok(())
    }

    /// Complete only an independently reconciled save.
    pub fn saved(&mut self, interval: u64) -> Result<()> {
        ensure!(self.phase == Phase::Intent, "no dispatch");
        self.advance(interval, false)?;
        self.last_saved_slot = self.last_attempt_slot;
        self.phase = Phase::Ready;
        Ok(())
    }
}

#[cfg(test)]
mod review_tests;

#[cfg(test)]
mod refusal_tests {
    use super::{Phase, Timeline};

    fn claimed(now: u64) -> Timeline {
        let mut time = Timeline::new(100, 60).unwrap();
        assert!(time.observe(now, Some(true)));
        time.start(60).unwrap();
        assert_eq!(time.phase, Phase::Preparing);
        time
    }

    #[test]
    fn refusal_misses_claim_once_and_keeps_only_the_next_regular_slot() {
        let mut time = claimed(160);
        time.refused(60).unwrap();
        assert_eq!(time.phase, Phase::Ready);
        assert_eq!(time.missed_slots, 1);
        assert_eq!(time.last_missed_slot, Some(160));
        assert_eq!(time.last_attempt_slot, None);
        assert_eq!(time.last_saved_slot, None);
        assert_eq!(time.next_due, 220);
        // No retry of the refused slot before the next boundary.
        assert!(time.observe(219, Some(true)));
        time.start(60).unwrap();
        assert_eq!(time.phase, Phase::Ready);
        assert_eq!(time.missed_slots, 1);
        assert!(time.observe(220, Some(true)));
        time.start(60).unwrap();
        assert_eq!(time.phase, Phase::Preparing);
        assert_eq!(time.last_attempt_slot, Some(220));
    }

    #[test]
    fn refusal_counts_busy_slots_once_and_restores_the_saved_slot() {
        let mut time = claimed(160);
        time.intent(60).unwrap();
        time.saved(60).unwrap();
        assert!(time.observe(220, Some(true)));
        time.start(60).unwrap();
        assert!(time.observe(300, Some(true)));
        time.refused(60).unwrap();
        // 220 refused, then 280 elapsed while busy, newest included.
        assert_eq!(time.missed_slots, 2);
        assert_eq!(time.last_missed_slot, Some(280));
        assert_eq!(time.next_due, 340);
        assert_eq!(time.last_attempt_slot, Some(160));
        assert_eq!(time.last_saved_slot, Some(160));
        assert_eq!(time.phase, Phase::Ready);
        // Same invariant as a clean boot renewal requires.
        let mut renewed = time.clone();
        renewed.phase = Phase::BootChanged;
        renewed.renew("a", "b".into(), 300, 60).unwrap();
        assert_eq!(renewed.missed_slots, 2);
    }

    #[test]
    fn refusal_never_clears_holds_or_intent_and_is_atomic() {
        for phase in [
            Phase::Ready,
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
            assert!(time.refused(60).is_err());
            assert!(time == before, "{phase:?}");
        }
        let mut time = claimed(160);
        time.missed_slots = u64::MAX;
        let before = time.clone();
        assert!(time.refused(60).is_err());
        assert!(time == before);
    }

    #[test]
    fn refused_checkpoint_keeps_the_v1_field_set() {
        let mut time = claimed(160);
        time.refused(60).unwrap();
        let value = serde_json::to_value(&time).unwrap();
        let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "enrolled_at",
                "last_attempt_slot",
                "last_missed_slot",
                "last_saved_slot",
                "missed_slots",
                "next_due",
                "observed_at",
                "phase",
            ]
        );
        let back: Timeline = serde_json::from_value(value).unwrap();
        assert!(back == time);
    }
}
