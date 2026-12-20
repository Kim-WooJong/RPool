//! Optional, immutable bounds for one separately enrolled dedicated job (R9).
//! A scope only narrows the standing grant for the already pinned profile,
//! source and repository; it never adds a target or widens anything. Scoped
//! policies are persisted as format 2 with an extra field, so readers without
//! scope support (older binaries, the v1 readiness reader) refuse them instead
//! of treating them as unrestricted.
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fmt;

/// Seconds per UTC day; Unix time counts no leap seconds.
const DAY: u64 = 86_400;
/// Minutes per day; window bounds are minutes after UTC midnight.
const MINUTES: u16 = 1_440;
/// Longest accepted lifetime between enrolment and expiry.
pub(super) const MAX_LIFETIME: u64 = 366 * DAY;

/// Strict UTC `HH:MM`, returned as minutes after midnight.
fn minute(text: &str) -> Result<u16, String> {
    let bad = || "use UTC HH:MM, 00:00 through 23:59".to_owned();
    let (h, m) = text.split_once(':').ok_or_else(bad)?;
    if h.len() != 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let (h, m): (u16, u16) = (h.parse().map_err(|_| bad())?, m.parse().map_err(|_| bad())?);
    if h > 23 || m > 59 {
        return Err(bad());
    }
    Ok(h * 60 + m)
}

/// `HH:MM` for status output only.
fn clock(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// Persisted once at enrolment inside the immutable policy; never edited.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    /// Daily dispatch window start, UTC HH:MM (inclusive).
    #[arg(long = "window-start-utc", value_parser = minute)]
    pub window_start: u16,
    /// Daily window end, UTC HH:MM (exclusive); before the start wraps midnight.
    #[arg(long = "window-end-utc", value_parser = minute)]
    pub window_end: u16,
    /// Grant expiry in Unix seconds (UTC); no save starts at or after it.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub expires_at: u64,
    /// Maximum logical source bytes processed by one save.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub max_source_bytes: u64,
    /// Optional maximum estimated and actual packed repository growth per save.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub max_growth_bytes: Option<u64>,
}

/// Sizes of one save, bound to the approved tree by the R2 approval.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Measure {
    /// Logical source bytes restic processes.
    logical: u64,
    /// Repository growth: the larger restic estimate, or the actual packed bytes.
    growth: u64,
}

impl Measure {
    /// A dry-run summary can never lower the independently measured source size.
    pub fn with_scan(mut self, bytes: u64) -> Self {
        self.logical = self.logical.max(bytes);
        self
    }

    /// From the authenticated preview that issued the approval.
    pub fn previewed(total: u64, added: u64, packed: u64) -> Self {
        Self {
            logical: total,
            growth: added.max(packed),
        }
    }

    /// From the independently reconciled receipt.
    pub fn saved(bytes: u64, packed: u64) -> Self {
        Self {
            logical: bytes,
            growth: packed,
        }
    }
}

/// Fixed, redacted reasons: no path, byte count, ID, time or approval.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Stop {
    /// The grant expired (or is unusable); nothing further is ever started.
    Expired,
    /// Outside the daily UTC window; a later window may proceed.
    Outside,
    /// The logical source size exceeds the cap; human review required.
    Source,
    /// Estimated or actual growth exceeds the bound; human review required.
    Growth,
}

impl Stop {
    /// Cap violations hold the job; expiry and window only withhold dispatch.
    pub fn review(self) -> bool {
        matches!(self, Self::Source | Self::Growth)
    }
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Expired => "Scoped schedule expired or unusable. No save started; enrol a new dedicated job to continue.",
            Self::Outside => "Outside the allowed UTC window. No save started.",
            Self::Source => "Scoped schedule held: source size exceeds the approved cap. No further save; review, then run scope-review --confirm-reviewed.",
            Self::Growth => "Scoped schedule held: repository growth exceeds the approved bound. No further save; review, then run scope-review --confirm-reviewed.",
        })
    }
}

impl std::error::Error for Stop {}

/// Enrolment-only refusal; nothing was created or held.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Rejected;

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Scoped enrolment refused: expiry must fall after the first slot and within 366 days, and the current source must already fit the byte caps. Nothing was enrolled.")
    }
}

impl std::error::Error for Rejected {}

impl Scope {
    /// Pin the end of this particular open window. A long checkpoint must
    /// not cross into a closed period or another day's authorization.
    pub fn closes_at(&self, now: u64) -> Option<u64> {
        self.check(now, None).ok()?;
        let end = u64::from(self.window_end) * 60;
        let pos = now % DAY;
        let delta = if end > pos {
            end - pos
        } else {
            DAY - pos + end
        };
        Some(now.checked_add(delta)?.min(self.expires_at))
    }

    /// Shape only; clock-relative bounds are checked at enrolment.
    pub fn valid(&self) -> bool {
        self.window_start < MINUTES
            && self.window_end < MINUTES
            && self.window_start != self.window_end
            && self.expires_at > 0
            && self.max_source_bytes > 0
            && self.max_growth_bytes != Some(0)
    }

    /// Half-open daily window `[start, end)`; wraps midnight when end < start.
    pub fn open(&self, now: u64) -> bool {
        let minute = (now % DAY / 60) as u16;
        if self.window_start < self.window_end {
            (self.window_start..self.window_end).contains(&minute)
        } else {
            minute >= self.window_start || minute < self.window_end
        }
    }

    /// Byte caps only, for a preview estimate or a reconciled receipt.
    pub fn caps(&self, measure: Measure) -> Result<(), Stop> {
        if measure.logical > self.max_source_bytes {
            return Err(Stop::Source);
        }
        if self
            .max_growth_bytes
            .is_some_and(|max| measure.growth > max)
        {
            return Err(Stop::Growth);
        }
        Ok(())
    }

    /// Full check against a trusted clock sample: expiry, window, then caps.
    pub fn check(&self, now: u64, measure: Option<Measure>) -> Result<(), Stop> {
        if !self.valid() || now >= self.expires_at {
            return Err(Stop::Expired);
        }
        if !self.open(now) {
            return Err(Stop::Outside);
        }
        measure.map_or(Ok(()), |m| self.caps(m))
    }

    /// The grant must outlive its first slot, stay bounded, and the enrolment
    /// preview (the first save of an empty repository) must already fit.
    pub fn enrolment(&self, now: u64, interval: u64, measure: Measure) -> Result<()> {
        let first = now.checked_add(interval);
        let last = now.checked_add(MAX_LIFETIME);
        ensure!(
            self.valid()
                && first.is_some_and(|f| self.expires_at > f)
                && last.is_some_and(|l| self.expires_at <= l)
                && self.caps(measure).is_ok(),
            Rejected
        );
        Ok(())
    }

    /// Operator-chosen bounds for status; `now` only from a trusted sample.
    pub fn public(&self, now: Option<u64>, held: bool) -> serde_json::Value {
        json!({
            "window_start_utc": clock(self.window_start),
            "window_end_utc": clock(self.window_end),
            "expires_at": self.expires_at,
            "max_source_bytes": self.max_source_bytes,
            "max_growth_bytes": self.max_growth_bytes,
            "window_open": now.map(|n| self.open(n)),
            "expired": now.map(|n| n >= self.expires_at),
            "review_required": held,
        })
    }
}

#[cfg(test)]
mod boundaries;
#[cfg(test)]
mod tests;
