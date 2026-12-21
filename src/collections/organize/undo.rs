//! Human-only compensating membership changes for one direct shared-label
//! batch, never original file deletion, restore or move. Apply records the
//! exact content address of every Add before sending it. Undo is a fresh,
//! consent-bound preview of only those Adds that are still the sole reason
//! their membership is visible, followed by a one-use explicit selection.
//! No assistant or delegated path reaches this module.
mod ledger;
mod receipt;

use super::{approval, consent, planner, rules, Outcome, Problem, Query, Row, MAX_ROWS};
use crate::pool::browse_local::{self, MountedRead, MountedStamp};
use ledger::{Found, Write};
use receipt::{Mark, Marker, Receipt};
use std::collections::BTreeMap;

/// One consent-bound undo review. Row numbers are the original batch numbers.
#[derive(serde::Serialize)]
pub(crate) struct Preview {
    /// Ten-minute single-use binding, not permission without confirmation.
    pub id: String,
    /// Only rows whose exact add can be retracted without affecting other work.
    pub rows: Vec<Row>,
}

/// Same review, validation and claim as the direct apply. The reference is
/// returned only when at least one Add was verified and recorded as ours.
pub(crate) fn apply(
    rclone: &str,
    q: &Query,
    confirm: &str,
    selected: &[usize],
) -> Result<(Outcome, Option<String>), Problem> {
    approval::labels_only(q)?;
    let q = rules::checked(q)?;
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Blocked)?;
    let (current, plan, numbers) = super::reviewed(rclone, &q, confirm, selected)?;
    if numbers.iter().any(|n| {
        let row = &plan.rows[n - 1];
        row.label.is_none() || row.destination.is_some()
    }) {
        return Err(Problem::Input);
    }
    // Before the claim, so a local storage failure does not consume the plan.
    let (reference, receipt) = receipt::create(&q.pool, &current.scope, &numbers)?;
    let mut owned = 0usize;
    let outcome = super::dispatch(
        &numbers,
        false,
        || consent::claim(confirm),
        |n| {
            let row = &plan.rows[n - 1];
            let label = row.label.as_deref()?;
            if !planner::still_current(&q.pool, current.stamp.as_ref(), row) {
                return None;
            }
            let bind = receipt::binding(&current.scope, label, &row.revision, &row.path);
            let marker = |id: &str| Marker {
                id: id.to_owned(),
                bind: bind.clone(),
            };
            match ledger::add(
                rclone,
                &q.pool,
                &current.scope,
                label,
                &row.path,
                &row.revision,
                |id| receipt.mark(Mark::Add, n, &marker(id)),
            ) {
                Write::Refused => None,
                // Visible through someone else's add: confirmed, never ours to undo.
                Write::Present => Some(true),
                Write::Uncertain => Some(false),
                Write::Verified(id) => {
                    // The add is verified either way. Without this marker the
                    // row stays held (intent only) and is never offered for undo.
                    if receipt.mark(Mark::Own, n, &marker(&id)).is_ok() {
                        owned += 1;
                    }
                    Some(true)
                }
            }
        },
    )?;
    Ok((outcome, (owned > 0).then_some(reference)))
}

/// Re-read the receipt and matching cloud records. Read-only.
pub(crate) fn preview(rclone: &str, pool: &str, reference: &str) -> Result<Preview, Problem> {
    crate::pool::validate_pool_name(pool).map_err(|_| Problem::Input)?;
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Blocked)?;
    Ok(observe(rclone, pool, reference, None)?.0)
}

/// Recompute the preview, require the same binding, consume it once and
/// retract only the explicitly selected shown rows, stopping on any doubt.
pub(crate) fn revert(
    rclone: &str,
    pool: &str,
    reference: &str,
    confirm: &str,
    selected: &[usize],
) -> Result<Outcome, Problem> {
    crate::pool::validate_pool_name(pool).map_err(|_| Problem::Input)?;
    consent::validate(confirm)?;
    let numbers = super::selection(MAX_ROWS, selected, false)?;
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Blocked)?;
    let (_, shown) = observe(rclone, pool, reference, Some(confirm))?;
    if numbers.iter().any(|n| !shown.items.contains_key(n)) {
        return Err(Problem::Selection);
    }
    super::dispatch(
        &numbers,
        false,
        || consent::claim(confirm),
        |n| {
            let (row, found) = &shown.items[&n];
            if !planner::still_current(pool, shown.stamp.as_ref(), row) {
                return None;
            }
            let marker = |id: &str| Marker {
                id: id.to_owned(),
                bind: found.add.clone(),
            };
            match ledger::remove(rclone, pool, shown.receipt.scope(), found, |id| {
                shown.receipt.mark(Mark::Revert, n, &marker(id))
            }) {
                Write::Refused | Write::Present => None,
                Write::Uncertain => Some(false),
                Write::Verified(id) => {
                    // Bookkeeping only: `rev-n` already fences the row forever.
                    let _ = shown.receipt.mark(Mark::Done, n, &marker(&id));
                    Some(true)
                }
            }
        },
    )
}

/// Everything a revert needs from the exact observation it was bound to.
struct Shown {
    receipt: Receipt,
    stamp: Option<MountedStamp>,
    items: BTreeMap<usize, (Row, Found)>,
}

/// Same rule as the planner: never fall back to cloud-only on a registered
/// but unreadable or ambiguous workspace.
fn workspace(pool: &str) -> Result<Option<MountedStamp>, Problem> {
    match browse_local::refresh_mounted(pool, None).map_err(|_| Problem::Workspace)? {
        MountedRead::Changed(_, stamp) => Ok(Some(stamp)),
        MountedRead::Absent
            if !crate::drive_history::app_session::owners(pool)
                .map_err(|_| Problem::Workspace)?
                .iter()
                .any(|m| m.pool == pool) =>
        {
            Ok(None)
        }
        _ => Err(Problem::Workspace),
    }
}

fn observe(
    rclone: &str,
    pool: &str,
    reference: &str,
    expected: Option<&str>,
) -> Result<(Preview, Shown), Problem> {
    let receipt = receipt::open(pool, reference)?;
    let mut owned = Vec::new();
    let mut binds = BTreeMap::new();
    let mut reverted = 0usize;
    for &n in receipt.numbers() {
        let read = |mark| receipt.read(mark, n).map_err(|_| Problem::Stale);
        // Intent without verified ownership stays uncertain: never offered.
        let (Some(add), Some(own)) = (read(Mark::Add)?, read(Mark::Own)?) else {
            continue;
        };
        if add != own {
            return Err(Problem::Stale);
        }
        // Any revert intent, confirmed or not, is final. No replay.
        if read(Mark::Revert)?.is_some() || read(Mark::Done)?.is_some() {
            reverted += 1;
            continue;
        }
        binds.insert(n, own.bind);
        owned.push((n, own.id));
    }
    if owned.is_empty() {
        return Err(if reverted > 0 {
            Problem::Consumed
        } else {
            Problem::Stale
        });
    }
    let stamp = workspace(pool)?;
    let found = ledger::inspect(rclone, pool, receipt.scope(), &owned)?;
    let mut items = BTreeMap::new();
    for (n, found) in found {
        let member = &found.member;
        // The exact original at apply time: same scope, label, revision and path.
        if receipt::binding(receipt.scope(), &member.collection, &member.revision, &found.path)
            != binds[&n]
            || !rules::safe_path(&found.path)
        {
            continue;
        }
        let row = Row {
            number: n,
            path: found.path.clone(),
            revision: member.revision.clone(),
            size: found.size,
            label: Some(member.collection.clone()),
            destination: None,
            duplicate: false,
        };
        if !planner::still_current(pool, stamp.as_ref(), &row) {
            continue;
        }
        items.insert(n, (row, found));
    }
    if items.is_empty() {
        return Err(Problem::Stale);
    }
    let rows: Vec<Row> = items.values().map(|(row, _)| row.clone()).collect();
    let states: Vec<(&str, &str)> = items
        .values()
        .map(|(_, f)| (f.add.as_str(), f.state.as_str()))
        .collect();
    let id = consent::bind(
        &(
            "rpool-organize-undo-preview-v1",
            rclone,
            receipt.locator(),
            receipt.scope(),
            stamp.as_ref().map(MountedStamp::organizer_key),
            &rows,
            &states,
        ),
        expected,
    )?;
    Ok((
        Preview { id, rows },
        Shown {
            receipt,
            stamp,
            items,
        },
    ))
}
