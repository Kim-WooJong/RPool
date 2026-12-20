//! Reclaim range from file inventory. Deduplicated blobs are shared between
//! snapshots and the pack contents are encrypted, so physical savings cannot be
//! computed here. Only three numbers are offered, none of them exact:
//! * `min_bytes`: lengths of the candidate snapshot objects themselves.
//! * `likely_max_bytes`: that, plus packs written while a candidate was the most
//!   recent backup start. Data first written there but still referenced by a
//!   kept snapshot stays, so this is an upper estimate, and it also misses
//!   orphan data and rewritten packs. Omitted when pack times are uninformative.
//! * `ceiling_bytes`: every pack and index byte plus the candidate objects.
use super::footprint::Footprint;
use super::plan::{Plan, DAY};
use serde_json::{json, Value};

/// Packs newer than the newest snapshot by more than this were not written by
/// a listed backup (a later prune, copy or recovery rewrote them).
const LATE: i64 = 2 * DAY;

/// Fixed, language-neutral caveats.
const NOTES: [&str; 5] = [
    "not_exact_physical_savings",
    "forget_removes_snapshot_objects_only",
    "prune_required_for_pack_reclaim",
    "shared_deduplicated_data_is_retained",
    "prune_may_need_temporary_extra_space",
];

/// A plan that forgets nothing frees nothing. Known, not estimated.
pub(super) fn none() -> Value {
    json!({
        "status": "none",
        "guarantee": "estimate-only",
        "min_bytes": 0,
        "likely_max_bytes": 0,
        "ceiling_bytes": 0,
        "notes": ["plan_forgets_nothing"],
    })
}

/// Candidate bytes by owner: candidate-owned, kept-owned, unattributed.
/// `None` when most pack bytes cannot be placed on a listed backup.
fn attribute(plan: &Plan, fp: &Footprint) -> Option<(u64, u64, u64)> {
    let mut times: Vec<(i64, bool)> = plan.rows.iter().map(|r| (r.secs, r.kept == 0)).collect();
    // At an identical instant the candidate sorts last, so it owns the pack:
    // the upper estimate never silently credits a tie to a kept snapshot.
    times.sort_unstable();
    let late = times.last()?.0.saturating_add(LATE);
    let (mut candidate, mut kept, mut unplaced) = (0u64, 0u64, 0u64);
    for (modified, len) in &fp.packs {
        let owner = match modified.and_then(|m| i64::try_from(m).ok()) {
            Some(m) if m <= late => times.partition_point(|t| t.0 <= m).checked_sub(1),
            _ => None,
        };
        let slot = match owner {
            Some(i) if times[i].1 => &mut candidate,
            Some(_) => &mut kept,
            None => &mut unplaced,
        };
        *slot = slot.checked_add(*len)?;
    }
    (unplaced.checked_mul(2)? <= fp.pack_bytes).then_some((candidate, kept, unplaced))
}

/// Range for the candidates of an unblocked plan with at least one candidate.
pub(super) fn estimate(plan: &Plan, fp: Option<&Footprint>) -> Value {
    let Some(fp) = fp else {
        return json!({
            "status": "unknown",
            "guarantee": "estimate-only",
            "min_bytes": null,
            "likely_max_bytes": null,
            "ceiling_bytes": null,
            "notes": NOTES,
        });
    };
    let snapshot_bytes = plan
        .rows
        .iter()
        .filter(|r| r.kept == 0)
        .map(|r| fp.snapshots.get(&r.id).copied())
        .try_fold(0u64, |sum, size| sum.checked_add(size?));
    let ceiling = fp
        .pack_bytes
        .checked_add(fp.index_bytes)
        .and_then(|v| v.checked_add(snapshot_bytes.unwrap_or(fp.snapshot_bytes)));
    let placed = attribute(plan, fp);
    let likely = placed.and_then(|(candidate, _, _)| snapshot_bytes?.checked_add(candidate));
    json!({
        "status": "estimated",
        "guarantee": "estimate-only",
        "min_bytes": snapshot_bytes,
        "likely_max_bytes": likely,
        "likely_basis": likely.map(|_| "pack-time-windows"),
        "ceiling_bytes": ceiling,
        "inventory": {
            "pack_files": fp.pack_files,
            "pack_bytes": fp.pack_bytes,
            "index_files": fp.index_files,
            "index_bytes": fp.index_bytes,
            "snapshot_files": fp.snapshot_files,
            "snapshot_bytes": fp.snapshot_bytes,
            "key_files": fp.key_files,
        },
        "pack_attribution": placed.map(|(candidate, kept, unplaced)| json!({
            "candidate_window_bytes": candidate,
            "kept_window_bytes": kept,
            "unplaced_bytes": unplaced,
        })),
        "notes": NOTES,
    })
}
