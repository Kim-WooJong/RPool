//! Read-only reports. No live provider details or source names cross the boundary.
use super::{run, Reply, Store};
use crate::backup::audit;
use serde_json::{json, Value};

/// Absence is not completion, and a local completion is not remote verification.
pub(super) fn status(pool: &str, job: &str) -> Reply {
    match run::inspect_current(pool, job) {
        Ok(None) => Reply::ok(status_data(None)),
        Ok(Some(state)) => Reply::ok(status_data(Some(&state))),
        Err(_) => Reply::unknown("journal_unavailable", json!({"snapshot":null})),
    }
}

/// Current pointer only. Do not infer anything from receipts, sidecars or older runs.
pub(super) fn status_data(current: Option<&run::State>) -> Value {
    let state = match current {
        None => "no_evidence",
        Some(s) if s.completed => "completed",
        Some(_) => "unfinished",
    };
    json!({"scope":"local_journal", "state":state, "snapshot":current.map(|s| &s.id),
        "journal_version":current.map(|s| s.version), "remote_verified":false})
}

/// Never convert failed listings into an empty or partial success.
pub(super) fn list(store: &Store<'_>, job: &str) -> Reply {
    match store.catalog(job, true) {
        Ok(catalog) => {
            Reply::ok(json!({"snapshots":catalog.indices.into_keys().rev().collect::<Vec<_>>()}))
        }
        Err(_) => Reply::error("catalog_unavailable", "inspect"),
    }
}

/// Selection and payload checks use the same catalog; latest never falls back.
pub(super) fn verify(
    store: &Store<'_>,
    job: &str,
    requested: &str,
    expected: Option<&str>,
) -> Reply {
    let Ok((catalog, id)) = audit::resolve(store, job, requested, expected) else {
        return Reply::error("snapshot_not_resolved", "inspect");
    };
    match audit::check_payloads(store, job, catalog, &id) {
        Ok(report) => Reply::ok(json!({"snapshot":id, "payloads_readable":true,
            "files":report.files, "directories":report.directories, "logical_bytes":report.bytes,
            "unique_blobs":report.blobs, "inventory_digest":report.digest, "parity_health":"not_assessed"})),
        Err(_) => Reply::unknown("verification_unconfirmed", json!({"snapshot":id})),
    }
}

/// Match the existing audit policy: rank protection wins over both limits.
pub(super) fn retention(
    store: &Store<'_>,
    job: &str,
    keep: usize,
    days: u64,
    budget: Option<u64>,
) -> Reply {
    match audit::retention_view(store, job, keep, days, budget) {
        Ok(view) => Reply::ok(json!({"preview_only":true, "visible_indexes":view.visible,
            "logical_bytes":view.bytes, "newest_protected_bytes":view.protected,
            "protected_over_budget":view.over_budget, "review_count":view.flagged.len(),
            "review_snapshots":view.flagged, "deleted":0, "payloads_verified":false})),
        Err(_) => Reply::error("retention_preview_unavailable", "inspect"),
    }
}
