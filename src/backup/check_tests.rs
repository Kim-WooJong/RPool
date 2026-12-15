//! Receipt, lock and digest behavior of backup checks. No network or pool access.
use super::check::*;
use super::model::{self, Blob, Entry, Snapshot};
use std::path::Path;

fn totals() -> Totals {
    Totals {
        files: 2,
        directories: 1,
        logical_bytes: 7,
        unique_blobs: 1,
        digest: "0".repeat(64),
    }
}

fn receipt(kind: Kind, snapshot: &str, finished: u64) -> Receipt {
    Receipt::begin(kind, "job", snapshot, finished).passed(
        snapshot,
        READABLE,
        &totals(),
        None,
        finished,
    )
}

fn now() -> u64 {
    crate::utils::now_unix()
}

fn checks(dir: &Path) -> Checks {
    Checks::open_at(dir.to_owned(), "job", true).unwrap()
}

#[test]
fn check_lock_is_exclusive_and_not_queued() {
    let dir = tempfile::tempdir().unwrap();
    let first = checks(dir.path());
    assert!(Checks::open_at(dir.path().to_owned(), "job", true).is_err());
    drop(first);
    drop(checks(dir.path()));
}

#[test]
fn success_receipt_satisfies_only_its_snapshot_kind_and_period() {
    let dir = tempfile::tempdir().unwrap();
    let checks = checks(dir.path());
    let snapshot = model::new_snapshot_id("job").unwrap();
    let other = model::new_snapshot_id("job").unwrap();
    let t = now();
    checks
        .record_success(&receipt(Kind::Verify, &snapshot, t - 10))
        .unwrap();
    assert!(checks
        .find_ok(Kind::Verify, &snapshot, t - 20, t)
        .unwrap()
        .is_some());
    // Boundary is inclusive; a later period is not satisfied by an older success.
    assert!(checks
        .find_ok(Kind::Verify, &snapshot, t - 10, t)
        .unwrap()
        .is_some());
    assert!(checks
        .find_ok(Kind::Verify, &snapshot, t - 5, t)
        .unwrap()
        .is_none());
    assert!(checks
        .find_ok(Kind::Verify, &other, t - 20, t)
        .unwrap()
        .is_none());
    assert!(checks
        .find_ok(Kind::RestoreDrill, &snapshot, t - 20, t)
        .unwrap()
        .is_none());
}

#[test]
fn future_receipts_and_failures_are_never_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let checks = checks(dir.path());
    let snapshot = model::new_snapshot_id("job").unwrap();
    let t = now();
    checks
        .record_success(&receipt(Kind::Verify, &snapshot, t + 1000))
        .unwrap();
    assert!(checks
        .find_ok(Kind::Verify, &snapshot, t - 20, t)
        .unwrap()
        .is_none());
    let failed = Receipt::begin(Kind::Verify, "job", &snapshot, t).failed(Some(&snapshot), "payloads", t);
    assert!(checks.record_success(&failed).is_err());
    assert!(!satisfies(&failed, "job", Kind::Verify, &snapshot, t - 1, t));
}

#[test]
fn unreadable_receipt_is_ignored_not_deleted_or_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let checks = checks(dir.path());
    let t = now();
    let name = format!("r-{:016x}-{}.json", t * 1000 + 500, "0".repeat(32));
    let path = dir.path().join("receipts").join(&name);
    std::fs::write(&path, b"{").unwrap();
    assert!(checks
        .find_ok(Kind::Verify, "anything", t - 5, t)
        .unwrap()
        .is_none());
    assert_eq!(std::fs::read(path).unwrap(), b"{");
}

#[test]
fn last_attempt_is_replaced_and_receipts_are_never() {
    let dir = tempfile::tempdir().unwrap();
    let checks = checks(dir.path());
    let snapshot = model::new_snapshot_id("job").unwrap();
    let t = now();
    let failed = Receipt::begin(Kind::Verify, "job", "latest", t).failed(None, "catalog", t);
    checks.record_attempt(&failed).unwrap();
    assert_eq!(
        checks.last_attempt().unwrap().unwrap().stage.as_deref(),
        Some("catalog")
    );
    let ok = receipt(Kind::Verify, &snapshot, t);
    let first = checks.record_success(&ok).unwrap();
    let second = checks.record_success(&ok).unwrap();
    assert_ne!(first, second);
    checks.record_attempt(&ok).unwrap();
    assert!(checks.last_attempt().unwrap().unwrap().stage.is_none());
    let count = std::fs::read_dir(dir.path().join("receipts")).unwrap().count();
    assert_eq!(count, 2);
}

#[test]
fn receipt_holds_no_paths_and_target_id_is_opaque() {
    let id = target_id(Path::new("/Users/someone/private-restore"));
    assert_eq!(id.len(), 32);
    assert!(!id.contains("someone"));
    assert_eq!(id, target_id(Path::new("/Users/someone/private-restore")));
    assert_ne!(id, target_id(Path::new("/Users/someone/other")));
    let snapshot = model::new_snapshot_id("job").unwrap();
    let json = serde_json::to_string(&receipt(Kind::RestoreDrill, &snapshot, 5)).unwrap();
    assert!(json.contains("\"kind\":\"restore_drill\""));
    assert!(!json.contains('/'));
}

#[test]
fn inventory_digest_ignores_archive_ids_but_not_content_or_paths() {
    let job = "job";
    let id = model::new_snapshot_id(job).unwrap();
    let blob = |archive: &str, size: u64, hash: &str| {
        Entry::File(Blob {
            archive: Some(archive.to_owned()),
            size,
            hash: hash.to_owned(),
        })
    };
    let hash = blake3::hash(b"abc").to_hex().to_string();
    let snapshot = |archive: &str, size: u64, name: &str| Snapshot {
        version: 1,
        job: job.into(),
        id: id.clone(),
        entries: [
            ("d".to_owned(), Entry::Directory),
            (name.to_owned(), blob(archive, size, &hash)),
        ]
        .into(),
    };
    let a = inventory_digest(&snapshot(&model::new_blob_id().unwrap(), 3, "d/f"));
    let b = inventory_digest(&snapshot(&model::new_blob_id().unwrap(), 3, "d/f"));
    assert_eq!(a, b);
    assert!(is_hex64(&a));
    assert_ne!(a, inventory_digest(&snapshot(&model::new_blob_id().unwrap(), 4, "d/f")));
    assert_ne!(a, inventory_digest(&snapshot(&model::new_blob_id().unwrap(), 3, "d/g")));
}
