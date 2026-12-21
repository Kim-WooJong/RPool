//! Local operator-only JSON. This surface cannot produce a redeemable plan or
//! accept a selection. Construct each response from a positive field list.
//! Version candidates only add aggregate counts by default; row numbers, reasons
//! and missing evidence appear under details, and never a digest or file body.
use super::{insights::MISSING_EVIDENCE, preview, By, Problem, Query};
use serde_json::{json, Value};

pub(super) fn report(rclone: &str, query: &Query, details: bool) -> Result<Value, Problem> {
    if query.by == By::Content || query.move_to.is_some() {
        return Err(Problem::Input);
    }
    let (plan, insights) = preview(rclone, query)?;
    // Names that may be unrelated to hidden, held or beyond-page items stay unknown.
    let limited = plan.held.saturating_add(plan.already).saturating_add(plan.more) > 0;
    let versions = json!({
        "status": if plan.rows.is_empty() {
            "no-rows-reviewed"
        } else if insights.versions.is_empty() {
            "none-among-displayed-rows"
        } else {
            "candidates-among-displayed-rows"
        },
        "groups": insights.versions.len(),
        "rows": insights.versions.iter().map(|g| g.rows.len()).sum::<usize>(),
        "evidence": "file-name-and-stored-digest-only",
        "scope_limited": limited,
        "actionable": false,
    });
    let mut out = json!({
        "schema": "rpool.organize.review.v1",
        "candidates": plan.rows.len(),
        "held": plan.held,
        "already": plan.already,
        "more": plan.more,
        "with_type": insights.notes.iter().filter(|n| n.file_type.is_some()).count(),
        "with_project": insights.notes.iter().filter(|n| n.project.is_some()).count(),
        "with_year": insights.notes.iter().filter(|n| n.year.is_some()).count(),
        "duplicate_candidates": plan.rows.iter().filter(|r| r.duplicate).count(),
        "visible_duplicate_groups": insights.groups.len(),
        "grouped_rows": insights.groups.iter().map(|g| g.rows.len()).sum::<usize>(),
        "read_only": true,
        "file_bodies_verified": false,
        "versions": versions,
    });
    if details {
        let mut rows = Vec::with_capacity(plan.rows.len());
        for (row, note) in plan.rows.iter().zip(&insights.notes) {
            let label = row.label.as_deref().ok_or(Problem::Stale)?;
            let after = note.current_labels.checked_add(1).ok_or(Problem::Blocked)?;
            rows.push(json!({
                "number": row.number,
                "path": row.path,
                "size": row.size,
                "file_type": note.file_type,
                "project": note.project,
                "year": note.year,
                "proposed_label": label,
                "labels_before": note.current_labels,
                "labels_if_added": after,
                "possible_duplicate": row.duplicate,
                "group": note.group,
                "version_group": note.version,
            }));
        }
        out["rows"] = Value::Array(rows);
        out["groups"] = serde_json::to_value(&insights.groups).map_err(|_| Problem::Blocked)?;
        // Row numbers only, with fixed-vocabulary reasons. Candidates, not proof.
        out["versions"]["candidates"] =
            serde_json::to_value(&insights.versions).map_err(|_| Problem::Blocked)?;
        out["versions"]["missing_evidence"] = json!(MISSING_EVIDENCE);
    }
    Ok(out)
}
