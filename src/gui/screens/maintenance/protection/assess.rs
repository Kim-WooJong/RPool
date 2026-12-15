//! Pure interpretation of the three reports: which files are insufficiently
//! protected, which are merely unconfirmed, how long free space is likely to
//! last and what the recorded checks actually prove. No UI and no I/O.

use super::report::{FileGap, Outage, Readability, Receipt, ReceiptKind, ReceiptOutcome, Row, TrendReport};
use crate::gui::i18n::tr;
use crate::gui::widgets::StatusTone;

// ---- Policy thresholds. They only color and word the screen; the raw ages
// ---- are always shown next to them. Adjust here if the team's cadence differs.

/// A files report older than this may no longer describe the published state.
pub(super) const FILES_AGING_SECS: u64 = 60 * 60;
/// Older than this, the report is called stale and is not summarized as current.
pub(super) const FILES_STALE_SECS: u64 = 24 * 60 * 60;
/// A capacity observation older than this stops being a current reading.
pub(super) const OBSERVATION_STALE_SECS: u64 = 2 * 24 * 60 * 60;
/// Read verification cadence: weekly plus slack, then monthly.
pub(super) const VERIFY_FRESH_SECS: u64 = 8 * 24 * 60 * 60;
pub(super) const VERIFY_AGING_SECS: u64 = 35 * 24 * 60 * 60;
/// Restore drill cadence: quarterly plus slack, then about half a year.
pub(super) const DRILL_FRESH_SECS: u64 = 100 * 24 * 60 * 60;
pub(super) const DRILL_AGING_SECS: u64 = 200 * 24 * 60 * 60;
/// Receipts finishing further in the future than this are not trusted.
pub(super) const CLOCK_SKEW_SECS: u64 = 300;
/// Free-quota ratio under which a single account is flagged.
pub(super) const LOW_ACCOUNT_FREE: f64 = 0.10;
/// Estimated days to zero free quota that count as urgent / soon.
pub(super) const ETA_URGENT_DAYS: u64 = 14;
pub(super) const ETA_SOON_DAYS: u64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Age {
    Fresh,
    Aging,
    Stale,
}

pub(super) fn grade(age: u64, fresh: u64, aging: u64) -> Age {
    if age <= fresh {
        Age::Fresh
    } else if age <= aging {
        Age::Aging
    } else {
        Age::Stale
    }
}

// ---------------------------------------------------------------- files ----

/// Most severe first. Everything except Unconfirmed is established by
/// observed evidence; Unconfirmed means evidence is missing or inconclusive,
/// which is not the same as safe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Class {
    /// Current evidence says the file cannot be read.
    Unrecoverable,
    /// Missing, wrong-size or corrupt shards were observed.
    Damaged,
    /// Readable now, but one account or failure domain loss would break it.
    OutageRisk,
    /// Readable with no spare shard, or two slots share one object address.
    Thin,
    /// Not enough evidence to call it either way.
    Unconfirmed,
}

impl Class {
    pub(super) const ALL: [Class; 5] = [
        Class::Unrecoverable,
        Class::Damaged,
        Class::OutageRisk,
        Class::Thin,
        Class::Unconfirmed,
    ];

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Unrecoverable => tr("Unreadable"),
            Self::Damaged => tr("Damaged"),
            Self::OutageRisk => tr("Outage risk"),
            Self::Thin => tr("No spare"),
            Self::Unconfirmed => tr("Unconfirmed"),
        }
    }

    pub(super) fn tone(self) -> StatusTone {
        match self {
            Self::Unrecoverable | Self::Damaged => StatusTone::Error,
            Self::OutageRisk | Self::Thin | Self::Unconfirmed => StatusTone::Warning,
        }
    }

    /// True for the classes that rest on observed evidence of insufficiency.
    pub(super) fn confirmed(self) -> bool {
        self != Self::Unconfirmed
    }
}

fn damage(gap: &super::report::Gap) -> usize {
    gap.missing + gap.bad_size + gap.corrupt
}

fn any_gap(file: &FileGap, test: impl Fn(&super::report::Gap) -> bool) -> bool {
    file.gaps.iter().any(|gap| test(gap))
}

pub(super) fn classify(file: &FileGap) -> Class {
    if file.readability == Readability::Unrecoverable
        || any_gap(file, |g| g.readability == Readability::Unrecoverable)
    {
        Class::Unrecoverable
    } else if any_gap(file, |g| damage(g) > 0) {
        Class::Damaged
    } else if file.one_outage == Outage::FailsOne
        || any_gap(file, |g| g.one_outage == Outage::FailsOne)
    {
        Class::OutageRisk
    } else if any_gap(file, |g| g.barely || g.duplicate_object_slots) {
        Class::Thin
    } else {
        Class::Unconfirmed
    }
}

/// Per-file counts for the one-line reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Reasons {
    pub missing: usize,
    pub bad_size: usize,
    pub corrupt: usize,
    pub unchecked: usize,
    pub no_spare_groups: usize,
    pub duplicate_groups: usize,
    pub unknown_identity_groups: usize,
    pub outage_groups: usize,
}

pub(super) fn reasons(file: &FileGap) -> Reasons {
    let mut r = Reasons::default();
    for g in &file.gaps {
        r.missing += g.missing;
        r.bad_size += g.bad_size;
        r.corrupt += g.corrupt;
        r.unchecked += g.unchecked;
        r.no_spare_groups += g.barely as usize;
        r.duplicate_groups += g.duplicate_object_slots as usize;
        r.unknown_identity_groups += g.unknown_failure_identity as usize;
        r.outage_groups += (g.one_outage == Outage::FailsOne) as usize;
    }
    r
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Tally {
    pub checked: usize,
    pub with_gaps: usize,
    pub counts: [usize; 5],
}

impl Tally {
    pub(super) fn count(&self, class: Class) -> usize {
        self.counts[class as usize]
    }

    /// Files whose insufficiency rests on observed evidence.
    pub(super) fn confirmed(&self) -> usize {
        Class::ALL.iter().filter(|c| c.confirmed()).map(|c| self.count(*c)).sum()
    }
}

pub(super) fn tally(checked: usize, rows: &[Row]) -> Tally {
    let mut t = Tally { checked, with_gaps: rows.len(), counts: [0; 5] };
    for row in rows {
        t.counts[row.class as usize] += 1;
    }
    t
}

// ------------------------------------------------------------- capacity ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Projection {
    Linear,
    ZeroFree,
    NotGrowing,
    Insufficient,
    Stale,
    Incomplete,
    NoObservation,
    OutOfRange,
    Unknown,
}

impl Projection {
    pub(super) fn parse(status: &str) -> Self {
        match status {
            "linear-extrapolation" => Self::Linear,
            "observed-zero-free" => Self::ZeroFree,
            "not-growing" => Self::NotGrowing,
            "insufficient-comparable-coverage" => Self::Insufficient,
            "latest-quota-stale" => Self::Stale,
            "latest-quota-incomplete" => Self::Incomplete,
            "no-observation-in-window" => Self::NoObservation,
            "estimate-out-of-range" => Self::OutOfRange,
            _ => Self::Unknown,
        }
    }

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Linear => tr("Linear estimate"),
            Self::ZeroFree => tr("No free quota observed"),
            Self::NotGrowing => tr("Not growing"),
            Self::Insufficient => tr("Too few comparable days"),
            Self::Stale => tr("Latest reading is not from today"),
            Self::Incomplete => tr("Latest quota is incomplete"),
            Self::NoObservation => tr("No observation in this window"),
            Self::OutOfRange => tr("Estimate out of range"),
            Self::Unknown => tr("Unrecognized status"),
        }
    }

    /// Whether the status carries an estimated time to zero free quota.
    pub(super) fn has_eta(self) -> bool {
        matches!(self, Self::Linear | Self::ZeroFree)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Capacity {
    pub observed_age: Option<u64>,
    pub stale: bool,
    pub free_ratio: Option<f64>,
    /// Smallest estimated days to zero free quota across the windows.
    pub soonest_days: Option<u64>,
    pub low_accounts: usize,
    pub tone: StatusTone,
}

pub(super) fn capacity(report: &TrendReport, now: u64) -> Capacity {
    let observed_age = report.latest_observation_unix.map(|t| now.saturating_sub(t));
    let stale = observed_age.is_none_or(|age| age > OBSERVATION_STALE_SECS);
    let free_ratio = match (report.latest_free_bytes, report.latest_total_bytes) {
        (Some(free), Some(total)) if total > 0 => Some(free as f64 / total as f64),
        _ => None,
    };
    let statuses: Vec<Projection> = report
        .windows
        .iter()
        .map(|w| Projection::parse(&w.projection_status))
        .collect();
    let soonest_days = report
        .windows
        .iter()
        .zip(&statuses)
        .filter(|(_, p)| p.has_eta())
        .filter_map(|(w, _)| w.estimated_days_to_zero_free)
        .min();
    let low_accounts = report
        .accounts
        .iter()
        .filter(|a| a.total_bytes > 0 && (a.free_bytes as f64 / a.total_bytes as f64) < LOW_ACCOUNT_FREE)
        .count();
    let forecastable = statuses.iter().any(|p| matches!(p, Projection::Linear | Projection::ZeroFree | Projection::NotGrowing));
    let tone = if report.latest_observation_unix.is_none() {
        StatusTone::Neutral
    } else if soonest_days.is_some_and(|d| d <= ETA_URGENT_DAYS) {
        StatusTone::Error
    } else if soonest_days.is_some_and(|d| d <= ETA_SOON_DAYS)
        || stale
        || low_accounts > 0
        || free_ratio.is_some_and(|r| r < LOW_ACCOUNT_FREE)
    {
        StatusTone::Warning
    } else if forecastable {
        StatusTone::Success
    } else {
        StatusTone::Neutral
    };
    Capacity { observed_age, stale, free_ratio, soonest_days, low_accounts, tone }
}

// ------------------------------------------------------------- evidence ----

#[derive(Clone, Copy)]
pub(super) struct Proof<'a> {
    pub receipt: &'a Receipt,
    pub age: u64,
}

/// The newest trustworthy proof of each kind. A read verification proves that
/// payloads could be read; only a restore drill proves a real restore whose
/// result was compared with the index.
pub(super) struct Evidence<'a> {
    pub verify: Option<Proof<'a>>,
    pub drill: Option<Proof<'a>>,
    /// Receipts discarded as untrustworthy (dated in the future, or inverted times).
    pub untrusted: usize,
}

fn trusted(r: &Receipt, now: u64) -> bool {
    r.version == 1
        && r.finished_unix >= r.started_unix
        && r.finished_unix <= now.saturating_add(CLOCK_SKEW_SECS)
}

pub(super) fn evidence(list: &[Receipt], now: u64) -> Evidence<'_> {
    let untrusted = list.iter().filter(|r| !trusted(r, now)).count();
    let newest = |accept: &dyn Fn(&Receipt) -> bool| {
        list.iter()
            .filter(|r| trusted(r, now) && r.outcome == ReceiptOutcome::Ok && accept(r))
            .max_by_key(|r| r.finished_unix)
            .map(|receipt| Proof { receipt, age: now.saturating_sub(receipt.finished_unix) })
    };
    Evidence {
        verify: newest(&|r| {
            r.kind == ReceiptKind::Verify
                && r.integrity.as_deref() == Some("payloads_readable")
                && r.snapshot.is_some()
        }),
        drill: newest(&|r| {
            r.kind == ReceiptKind::RestoreDrill
                && r.integrity.as_deref() == Some("restored_tree_matches_index")
                && r.snapshot.is_some()
                && r.inventory_digest.is_some()
        }),
        untrusted,
    }
}

/// True when the last recorded attempt failed and is newer than the newest
/// proof of the same kind, so the proof shown may be out of step with reality.
pub(super) fn attempt_blocks(attempt: &Receipt, evidence: &Evidence<'_>) -> bool {
    if attempt.outcome != ReceiptOutcome::Failed {
        return false;
    }
    let proof = match attempt.kind {
        ReceiptKind::Verify => &evidence.verify,
        ReceiptKind::RestoreDrill => &evidence.drill,
        ReceiptKind::Unknown => return false,
    };
    proof.is_none_or(|p| attempt.finished_unix > p.receipt.finished_unix)
}
