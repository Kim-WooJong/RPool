//! Read-only retention and capacity preview for an authenticated restic listing.
//!
//! This module never forgets, prunes, unlocks or runs a command, and it takes no
//! snapshot IDs from the caller: protection comes only from the authenticated
//! restore records the caller passes in. It does not hold the exclusive guard or
//! revalidate the repository generation; the caller does both around the call.
//! The result is a counts-only JSON value: no path, ID, key material or private
//! error text. A blocked or unknown input never produces a candidate count or
//! reclaim figure, and unknown is reported as `null`, never as zero.
#[cfg(test)]
mod anchors;
mod footprint;
mod plan;
mod reclaim;
#[cfg(test)]
mod tests;

use super::{checkpoint, inventory, report::Snapshot, session::Session, Problem};
use plan::Plan;
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Upper bound for every `--keep-*` count.
const MAX_COUNT: u32 = 10_000;
/// Upper bound for `--keep-within-days` (one hundred years).
const MAX_DAYS: u32 = 36_500;

/// Which successfully restored snapshots are shielded from the rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(super) enum Protect {
    /// Every snapshot with an authenticated successful restore.
    All,
    /// Newest verified snapshot and last successful rehearsal, including ties.
    Latest,
}

impl Protect {
    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Latest => "latest",
        }
    }
}

/// Calendar retention in UTC. Contains no path, secret or snapshot ID.
#[derive(Clone, Debug, PartialEq, Eq, clap::Args)]
pub(super) struct Rules {
    /// Keep the newest N snapshots (the newest is kept even with 0).
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(0..=i64::from(MAX_COUNT)))]
    pub(super) keep_last: u32,
    /// Keep the newest snapshot of each of the latest N UTC days that have one.
    #[arg(long, default_value_t = 7, value_parser = clap::value_parser!(u32).range(0..=i64::from(MAX_COUNT)))]
    pub(super) keep_daily: u32,
    /// Keep the newest snapshot of each of the latest N ISO (Monday) UTC weeks that have one.
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u32).range(0..=i64::from(MAX_COUNT)))]
    pub(super) keep_weekly: u32,
    /// Keep the newest snapshot of each of the latest N UTC months that have one.
    #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(u32).range(0..=i64::from(MAX_COUNT)))]
    pub(super) keep_monthly: u32,
    /// Keep the newest snapshot of each of the latest N UTC years that have one.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..=i64::from(MAX_COUNT)))]
    pub(super) keep_yearly: u32,
    /// Keep every snapshot younger than N days at evaluation time (0 disables).
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..=i64::from(MAX_DAYS)))]
    pub(super) keep_within_days: u32,
    /// Protect all verified snapshots (default) or the latest backup and drill anchors.
    #[arg(long, value_enum, default_value_t = Protect::All)]
    pub(super) protect_verified: Protect,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            keep_last: 3,
            keep_daily: 7,
            keep_weekly: 4,
            keep_monthly: 12,
            keep_yearly: 0,
            keep_within_days: 0,
            protect_verified: Protect::All,
        }
    }
}

impl Rules {
    /// Values built without the command line are bounded as well.
    fn check(&self) -> Result<(), Problem> {
        let counts = [
            self.keep_last,
            self.keep_daily,
            self.keep_weekly,
            self.keep_monthly,
            self.keep_yearly,
        ];
        if counts.iter().any(|n| *n > MAX_COUNT) || self.keep_within_days > MAX_DAYS {
            return Err(Problem::Limit);
        }
        Ok(())
    }
}

/// Preview what the rules would leave outside protection and roughly how much
/// space that could matter. `entries` must be a fresh, authenticated, complete
/// listing; `drills` the full IDs of every authenticated successful restore of
/// this repository, already checked by the caller.
pub(super) fn preview(
    s: &Session<'_>,
    entries: &[Snapshot],
    drills: &BTreeSet<String>,
    last_drills: &BTreeSet<String>,
    rules: &Rules,
    now: u64,
) -> Result<Value, Problem> {
    checkpoint(s.cancel)?;
    let mut plan = plan::decide(entries, drills, rules, now)?;
    protect_last_drill(&mut plan, drills, last_drills)?;
    let repo = s.selection.repository();
    // Independent of the caller: the listing must be every physical snapshot.
    inventory::require_listing(repo, entries, s.cancel)?;
    checkpoint(s.cancel)?;
    let reclaim = if !plan.blockers.is_empty() {
        Value::Null
    } else if plan.candidates() == 0 {
        reclaim::none()
    } else {
        let fp = footprint::scan(repo, s.cancel)?;
        checkpoint(s.cancel)?;
        reclaim::estimate(&plan, fp.as_ref())
    };
    checkpoint(s.cancel)?;
    Ok(render(&plan, rules, now, reclaim))
}

/// The point most recently tested may be much older than every calendar
/// bucket. Never turn that successful rehearsal into a cleanup candidate.
fn protect_last_drill(
    plan: &mut Plan,
    drills: &BTreeSet<String>,
    last: &BTreeSet<String>,
) -> Result<(), Problem> {
    if last.is_empty() != drills.is_empty() || !last.is_subset(drills) {
        return Err(Problem::Changed);
    }
    let mut found = 0;
    for row in &mut plan.rows {
        if last.contains(&row.id) {
            if !row.verified {
                return Err(Problem::Changed);
            }
            row.kept |= plan::VERIFIED;
            found += 1;
        }
    }
    if found != last.len() {
        return Err(Problem::Changed);
    }
    Ok(())
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Rows kept for the given reason; a row can have several.
fn by(plan: &Plan, flag: u16) -> u64 {
    count(plan.rows.iter().filter(|r| r.kept & flag != 0).count())
}

/// Whole days between two instants, never negative.
fn days(newer: i64, older: i64) -> u64 {
    u64::try_from(newer.saturating_sub(older) / plan::DAY).unwrap_or(0)
}

/// What the rules leave behind. Only called when nothing blocks it.
fn outcome(plan: &Plan) -> Value {
    let rows = &plan.rows;
    let kept: Vec<_> = rows.iter().filter(|r| r.kept != 0).collect();
    let gone: Vec<_> = rows.iter().filter(|r| r.kept == 0).collect();
    fn span(set: &[&plan::Row]) -> Option<u64> {
        match (set.first(), set.last()) {
            (Some(new), Some(old)) => Some(days(new.secs, old.secs)),
            _ => None,
        }
    }
    let all: Vec<&plan::Row> = rows.iter().collect();
    json!({
        "keep": count(kept.len()),
        "forget_candidates": count(gone.len()),
        "restore_points_after": count(kept.len()),
        "kept_by": {
            "newest": by(plan, plan::NEWEST),
            "last": by(plan, plan::LAST),
            "within": by(plan, plan::WITHIN),
            "daily": by(plan, plan::DAILY),
            "weekly": by(plan, plan::WEEKLY),
            "monthly": by(plan, plan::MONTHLY),
            "yearly": by(plan, plan::YEARLY),
            "verified": by(plan, plan::VERIFIED),
            "unclassified": by(plan, plan::UNCLASSIFIED),
        },
        "verified_kept": count(kept.iter().filter(|r| r.verified).count()),
        "verified_candidates": count(gone.iter().filter(|r| r.verified).count()),
        "unverified_kept": count(kept.iter().filter(|r| !r.verified).count()),
        "history_days_before": span(&all),
        "history_days_after": span(&kept),
        "oldest_kept_time": kept.last().map(|r| r.secs),
        "oldest_candidate_time": gone.last().map(|r| r.secs),
        "newest_candidate_time": gone.first().map(|r| r.secs),
    })
}

/// Assemble the public value. Candidate counts and reclaim exist only when the
/// evidence allows an actionable plan, or proves there is nothing to forget.
fn render(plan: &Plan, rules: &Rules, now: u64, reclaim: Value) -> Value {
    let total = plan.rows.len();
    let blocked = !plan.blockers.is_empty();
    let candidates = plan.candidates();
    let status = if blocked {
        "blocked"
    } else if candidates == 0 {
        "nothing_to_forget"
    } else {
        "candidates_available"
    };
    let verified = plan.rows.iter().position(|r| r.verified);
    let newest_verified_age = match (plan.now, verified) {
        (Some(n), Some(i)) => Some(days(n, plan.rows[i].secs)),
        _ => None,
    };
    let actionable = status == "candidates_available";
    let outcome = if blocked { Value::Null } else { outcome(plan) };
    json!({
        "schema": "rpool.restic.retention-preview.v1",
        "read_only": true,
        "deletion_authorized": false,
        "physical_savings_guaranteed": false,
        "status": status,
        "actionable": actionable,
        "blockers": plan.blockers,
        "evaluated_at": now,
        "rules": {
            "keep_last": rules.keep_last,
            "keep_daily": rules.keep_daily,
            "keep_weekly": rules.keep_weekly,
            "keep_monthly": rules.keep_monthly,
            "keep_yearly": rules.keep_yearly,
            "keep_within_days": rules.keep_within_days,
            "protect_verified": rules.protect_verified.as_str(),
            "always_keep_newest": true,
            "always_keep_newest_verified": true,
            "always_keep_last_rehearsal": true,
            "calendar": "utc",
            "weeks": "iso-monday",
            "periods": "newest-snapshot-of-each-populated-period",
            "within_basis": "evaluation-time",
        },
        "snapshots": {
            "total": count(total),
            "verified": count(plan.rows.iter().filter(|r| r.verified).count()),
            "verified_records_unmatched": plan.unmatched_drills,
            "newest_time": plan.rows.first().map(|r| r.secs),
            "oldest_time": plan.rows.last().map(|r| r.secs),
            "newest_verified_age_days": newest_verified_age,
            "newer_than_last_verified": verified.map(count),
        },
        "plan": outcome,
        "reclaim": reclaim,
    })
}
