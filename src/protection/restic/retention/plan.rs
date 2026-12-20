//! Pure, deterministic retention decision over authenticated listing metadata.
//! No I/O, no clock access and no command: the caller supplies the evaluation
//! time. Nothing here is an instruction to forget anything.
use super::super::{
    report::{object_id, Snapshot},
    Problem,
};
use super::{Protect, Rules};
use chrono::{DateTime, Datelike, Utc};
use std::collections::BTreeSet;

/// Same bound as the authenticated listing decoder.
pub(super) const MAX_SNAPSHOTS: usize = 4096;
/// Verified restore records can outlive snapshots; still bounded.
pub(super) const MAX_DRILLS: usize = 65_536;
/// Seconds per UTC day.
pub(super) const DAY: i64 = 86_400;
/// An evaluation time before this is a broken clock, not evidence (2020-01-01).
const MIN_CLOCK: i64 = 1_577_836_800;
/// A snapshot before this is not credible restic metadata (2000-01-01).
const MIN_SNAPSHOT: i64 = 946_684_800;
/// Tolerated snapshot-vs-evaluation clock difference.
const FUTURE_SKEW: i64 = 300;

/// The newest snapshot (and any snapshot with the identical instant).
pub(super) const NEWEST: u16 = 1 << 0;
/// One of the newest `--keep-last` snapshots.
pub(super) const LAST: u16 = 1 << 1;
/// Younger than `--keep-within-days` at evaluation time.
pub(super) const WITHIN: u16 = 1 << 2;
/// Newest snapshot of one of the most recent populated UTC days.
pub(super) const DAILY: u16 = 1 << 3;
/// Newest snapshot of one of the most recent populated ISO weeks (UTC).
pub(super) const WEEKLY: u16 = 1 << 4;
/// Newest snapshot of one of the most recent populated UTC months.
pub(super) const MONTHLY: u16 = 1 << 5;
/// Newest snapshot of one of the most recent populated UTC years.
pub(super) const YEARLY: u16 = 1 << 6;
/// Protected by authenticated, successful restore evidence.
pub(super) const VERIFIED: u16 = 1 << 7;
/// A time that cannot be bucketed is kept, never classified as removable.
pub(super) const UNCLASSIFIED: u16 = 1 << 8;

/// One snapshot as the decision sees it. The identifier never leaves the
/// process: it only binds physical object sizes in the capacity estimate.
pub(super) struct Row {
    pub(super) id: String,
    /// UTC seconds since the epoch.
    pub(super) secs: i64,
    /// Sub-second part, ordering only.
    pub(super) nanos: u32,
    /// An authenticated successful restore exists for exactly this ID.
    pub(super) verified: bool,
    /// Union of the reasons above; zero means "outside every rule".
    pub(super) kept: u16,
}

/// Result of one evaluation. `rows` are newest first, ties by ascending ID.
pub(super) struct Plan {
    pub(super) rows: Vec<Row>,
    /// Static reason codes. Any entry forbids presenting the plan as actionable.
    pub(super) blockers: Vec<&'static str>,
    /// Restore records that match no snapshot in this listing.
    pub(super) unmatched_drills: u64,
    /// Evaluation time if it passed the plausibility check.
    pub(super) now: Option<i64>,
}

impl Plan {
    /// Snapshots outside every rule and every protection.
    pub(super) fn candidates(&self) -> usize {
        self.rows.iter().filter(|r| r.kept == 0).count()
    }
}

/// Keep the newest snapshot of each of the N most recent populated periods.
struct Bucket {
    left: u32,
    last: Option<(i32, u32)>,
}

impl Bucket {
    fn new(left: u32) -> Self {
        Self { left, last: None }
    }

    /// Rows arrive newest first, so the first row of a period is its newest.
    fn take(&mut self, key: (i32, u32)) -> bool {
        if self.left > 0 && self.last != Some(key) {
            self.left -= 1;
            self.last = Some(key);
            true
        } else {
            false
        }
    }
}

/// Validate inputs and evaluate. Malformed evidence is an error; evidence that
/// is merely missing or implausible becomes a blocker.
pub(super) fn decide(
    entries: &[Snapshot],
    drills: &BTreeSet<String>,
    rules: &Rules,
    now: u64,
) -> Result<Plan, Problem> {
    rules.check()?;
    if entries.len() > MAX_SNAPSHOTS || drills.len() > MAX_DRILLS {
        return Err(Problem::Limit);
    }
    if !drills.iter().all(|d| object_id(d)) {
        return Err(Problem::Output);
    }
    let mut seen = BTreeSet::new();
    let mut rows = Vec::with_capacity(entries.len());
    for entry in entries {
        if !object_id(&entry.id)
            || !seen.insert(entry.id.as_str())
            || entry.time.len() > 48
            || !entry.time.is_ascii()
            || entry.time.bytes().any(|b| b.is_ascii_control())
        {
            return Err(Problem::Output);
        }
        let time = DateTime::parse_from_rfc3339(&entry.time)
            .map_err(|_| Problem::Output)?
            .with_timezone(&Utc);
        rows.push(Row {
            id: entry.id.clone(),
            secs: time.timestamp(),
            nanos: time.timestamp_subsec_nanos(),
            verified: drills.contains(&entry.id),
            kept: 0,
        });
    }
    let unmatched = drills
        .iter()
        .filter(|d| !seen.contains(d.as_str()))
        .count();
    rows.sort_by(|a, b| {
        (b.secs, b.nanos)
            .cmp(&(a.secs, a.nanos))
            .then_with(|| a.id.cmp(&b.id))
    });

    let now = i64::try_from(now).ok().filter(|n| *n >= MIN_CLOCK);
    let mut blockers = Vec::new();
    match now {
        None => blockers.push("clock_implausible"),
        Some(n) => {
            if rows.iter().any(|r| r.secs > n.saturating_add(FUTURE_SKEW)) {
                blockers.push("snapshot_in_future");
            }
        }
    }
    if rows.iter().any(|r| r.secs < MIN_SNAPSHOT) {
        blockers.push("snapshot_time_implausible");
    }
    if !rows.is_empty() && !rows.iter().any(|r| r.verified) {
        blockers.push("no_verified_evidence");
    }
    mark(&mut rows, rules, now);
    Ok(Plan {
        rows,
        blockers,
        unmatched_drills: u64::try_from(unmatched).unwrap_or(u64::MAX),
        now,
    })
}

/// Apply every rule independently; a snapshot is kept if any one keeps it.
fn mark(rows: &mut [Row], rules: &Rules, now: Option<i64>) {
    let newest = rows.first().map(|r| (r.secs, r.nanos));
    let mut last = rules.keep_last;
    let mut daily = Bucket::new(rules.keep_daily);
    let mut weekly = Bucket::new(rules.keep_weekly);
    let mut monthly = Bucket::new(rules.keep_monthly);
    let mut yearly = Bucket::new(rules.keep_yearly);
    let cutoff = match now {
        Some(n) if rules.keep_within_days > 0 => {
            Some(n.saturating_sub(i64::from(rules.keep_within_days).saturating_mul(DAY)))
        }
        _ => None,
    };
    let mut anchor: Option<(i64, u32)> = None;
    for row in rows.iter_mut() {
        let at = (row.secs, row.nanos);
        if Some(at) == newest {
            row.kept |= NEWEST;
        }
        if last > 0 {
            row.kept |= LAST;
            last -= 1;
        }
        if cutoff.is_some_and(|c| row.secs >= c) {
            row.kept |= WITHIN;
        }
        match DateTime::<Utc>::from_timestamp(row.secs, 0) {
            Some(day) => {
                if daily.take((day.year(), day.ordinal())) {
                    row.kept |= DAILY;
                }
                let week = day.iso_week();
                if weekly.take((week.year(), week.week())) {
                    row.kept |= WEEKLY;
                }
                if monthly.take((day.year(), day.month())) {
                    row.kept |= MONTHLY;
                }
                if yearly.take((day.year(), 0)) {
                    row.kept |= YEARLY;
                }
            }
            None => row.kept |= UNCLASSIFIED,
        }
        if row.verified {
            // The newest verified instant is protected in every mode.
            let first = *anchor.get_or_insert(at);
            if rules.protect_verified == Protect::All || at == first {
                row.kept |= VERIFIED;
            }
        }
    }
}
