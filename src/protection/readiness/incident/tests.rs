use super::*;
use crate::protection::readiness::Clock;

const CANONICAL: &str = concat!(
    r#"{"schema":"rpool.readiness.incident.v1","#,
    r#""checkpoint":{"phase":"uncertain","clock":"current","interval_seconds":60,"#,
    r#""next_due":220,"last_saved_slot":100,"missed_slots":0,"#,
    r#""unrecorded_missed_slots":0,"due":false},"#,
    r#""last_attempt_slot":160,"locks":"none_observed","count_requested":true,"#,
    r#""snapshot_objects":2,"owner":"unknown","automatic_retry":false,"#,
    r#""remote_verified":false,"restore_verified":false}"#
);

fn sample() -> IncidentReport {
    IncidentReport {
        checkpoint: ScheduleReport {
            phase: Phase::Uncertain,
            clock: Clock::Current,
            interval_seconds: 60,
            next_due: 220,
            last_saved_slot: Some(100),
            missed_slots: 0,
            unrecorded_missed_slots: 0,
            due: false,
        },
        last_attempt_slot: Some(160),
        locks: LockState::NoneObserved,
        count_requested: true,
        snapshot_objects: Some(2),
    }
}

/// Replace exactly one occurrence, keeping every other byte canonical.
fn tamper(from: &str, to: &str) -> Vec<u8> {
    assert_eq!(CANONICAL.matches(from).count(), 1, "{from}");
    CANONICAL.replacen(from, to, 1).into_bytes()
}

/// Serialize without the encoder's own consistency gate.
fn raw(report: &IncidentReport) -> Vec<u8> {
    serde_json::to_vec(&report.wire()).unwrap()
}

#[test]
fn canonical_bytes_are_exact_compact_and_round_trip() {
    let bytes = sample().encode().unwrap();
    assert_eq!(bytes, CANONICAL.as_bytes());
    assert!(!bytes.contains(&b'\n'));
    assert_eq!(IncidentReport::parse(&bytes), Some(sample()));
    let line = [bytes.as_slice(), &b"\n"[..]].concat();
    assert_eq!(IncidentReport::parse(&line), Some(sample()));
    for bad in [
        [bytes.as_slice(), &b"\n\n"[..]].concat(),
        [bytes.as_slice(), &b"\r\n"[..]].concat(),
        [&b" "[..], bytes.as_slice()].concat(),
        [bytes.as_slice(), &b" "[..]].concat(),
        serde_json::to_vec_pretty(&sample().wire()).unwrap(),
        [bytes.as_slice(), &b"\n"[..], bytes.as_slice()].concat(),
        vec![b' '; LIMIT + 1],
        Vec::new(),
    ] {
        assert!(IncidentReport::parse(&bad).is_none());
    }
}

#[test]
fn version_and_unsafe_claims_are_refused() {
    for (from, to) in [
        ("incident.v1", "incident.v2"),
        (r#""owner":"unknown""#, r#""owner":"scheduler""#),
        (r#""automatic_retry":false"#, r#""automatic_retry":true"#),
        (r#""remote_verified":false"#, r#""remote_verified":true"#),
        (r#""restore_verified":false"#, r#""restore_verified":true"#),
    ] {
        assert!(IncidentReport::parse(&tamper(from, to)).is_none(), "{to}");
    }
}

#[test]
fn extra_missing_duplicate_and_reordered_fields_are_refused() {
    for (from, to) in [
        (
            r#""restore_verified":false}"#,
            r#""restore_verified":false,"x":1}"#,
        ),
        (r#""due":false}"#, r#""due":false,"x":1}"#),
        (r#""snapshot_objects":2,"#, ""),
        (r#""last_attempt_slot":160,"#, ""),
        (r#""last_saved_slot":100,"#, ""),
        (r#","owner":"unknown""#, ""),
        (
            r#""locks":"none_observed","#,
            r#""locks":"none_observed","locks":"none_observed","#,
        ),
        (
            r#""locks":"none_observed","count_requested":true,"#,
            r#""count_requested":true,"locks":"none_observed","#,
        ),
        (r#""snapshot_objects":2,"#, r#""snapshot_objects":"2","#),
        (r#""snapshot_objects":2,"#, r#""snapshot_objects":-1,"#),
        (
            r#""snapshot_objects":2,"#,
            r#""snapshot_objects":4294967296,"#,
        ),
    ] {
        assert!(IncidentReport::parse(&tamper(from, to)).is_none(), "{to}");
    }
}

#[test]
fn lock_spellings_are_strict_and_counts_need_no_observed_lock() {
    for spelling in [
        "none",
        "NoneObserved",
        "none-observed",
        "absent",
        "\"Present\"",
    ] {
        let to = format!(r#""locks":"{spelling}","#);
        assert!(IncidentReport::parse(&tamper(r#""locks":"none_observed","#, &to)).is_none());
    }
    // A count beside a present or unknown lock is an inconsistent claim.
    for state in ["present", "unknown"] {
        let to = format!(r#""locks":"{state}","#);
        assert!(IncidentReport::parse(&tamper(r#""locks":"none_observed","#, &to)).is_none());
    }
    for state in [
        LockState::Present,
        LockState::Unknown,
        LockState::NoneObserved,
    ] {
        let mut report = sample();
        report.locks = state;
        report.snapshot_objects = None;
        let bytes = report.encode().unwrap();
        assert_eq!(IncidentReport::parse(&bytes), Some(report));
    }
    let names: Vec<_> = [
        LockState::Present,
        LockState::NoneObserved,
        LockState::Unknown,
    ]
    .iter()
    .map(|s| serde_json::to_string(s).unwrap())
    .collect();
    assert_eq!(
        names,
        [r#""present""#, r#""none_observed""#, r#""unknown""#]
    );
}

#[test]
fn inconsistent_reports_are_neither_encoded_nor_parsed() {
    let cases: Vec<fn(&mut IncidentReport)> = vec![
        |r| r.count_requested = false,
        |r| r.locks = LockState::Present,
        |r| r.locks = LockState::Unknown,
        |r| r.snapshot_objects = Some(ENTRIES as u32 + 1),
        |r| r.last_attempt_slot = Some(170),
        |r| r.last_attempt_slot = Some(220),
        |r| r.last_attempt_slot = Some(0),
        |r| r.last_attempt_slot = None,
        |r| r.last_attempt_slot = Some(40),
        |r| r.checkpoint.phase = Phase::Ready,
        |r| r.checkpoint.due = true,
        |r| r.checkpoint.interval_seconds = 59,
        |r| {
            r.checkpoint.unrecorded_missed_slots = 1;
        },
    ];
    for (i, change) in cases.into_iter().enumerate() {
        let mut report = sample();
        change(&mut report);
        assert!(report.encode().is_err(), "case {i}");
        assert!(IncidentReport::parse(&raw(&report)).is_none(), "case {i}");
    }
    // Reconciled ready checkpoint, and the largest accepted count.
    let mut report = sample();
    report.checkpoint.phase = Phase::Ready;
    report.last_attempt_slot = Some(100);
    report.snapshot_objects = Some(ENTRIES as u32);
    let bytes = report.encode().unwrap();
    assert_eq!(IncidentReport::parse(&bytes), Some(report));
    // Never attempted and never saved.
    let mut report = sample();
    report.checkpoint.last_saved_slot = None;
    report.last_attempt_slot = None;
    report.count_requested = false;
    report.snapshot_objects = None;
    let bytes = report.encode().unwrap();
    assert_eq!(IncidentReport::parse(&bytes), Some(report));
}

#[test]
fn any_visible_lock_wins_and_none_needs_agreement() {
    use LockState::*;
    for (a, b, expected) in [
        (Present, Present, Present),
        (Present, NoneObserved, Present),
        (NoneObserved, Present, Present),
        (Unknown, Present, Present),
        (NoneObserved, NoneObserved, NoneObserved),
        (NoneObserved, Unknown, Unknown),
        (Unknown, NoneObserved, Unknown),
        (Unknown, Unknown, Unknown),
    ] {
        assert_eq!(combine(a, b), expected);
    }
}

#[test]
fn inspection_errors_are_generic() {
    for repo in [
        "/rpool-incident-test-missing/parent/repo",
        "relative/repo",
        "/rpool-incident-test-missing/../repo",
    ] {
        let error = inspect(Path::new(repo), true).unwrap_err().to_string();
        assert!(!error.contains("rpool-incident-test") && !error.contains("relative"));
        assert!(error.contains("nothing was changed"));
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod listing_tests {
    use super::super::listing::object_name;
    use super::super::{locks, probe, snapshots, LockState, ENTRIES};
    use std::fs::{self, File};
    use std::os::unix::fs::symlink;

    const A: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    const B: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("snapshots")).unwrap();
        fs::write(dir.path().join("snapshots").join(A), b"x").unwrap();
        fs::write(dir.path().join("snapshots").join(B), b"y").unwrap();
        dir
    }

    fn root(dir: &tempfile::TempDir) -> File {
        File::open(dir.path()).unwrap()
    }

    #[test]
    fn object_names_are_exact_lowercase_ids() {
        assert!(object_name(A.as_bytes()) && object_name(B.as_bytes()));
        assert!(!object_name(B.to_uppercase().as_bytes()));
        assert!(!object_name(&A.as_bytes()[1..]));
        assert!(!object_name(format!("{A}0").as_bytes()));
        assert!(!object_name(b".DS_Store") && !object_name(b""));
    }

    #[test]
    fn absent_or_empty_locks_are_none_and_counts_are_kept() {
        let dir = repo();
        assert_eq!(locks(&root(&dir)), LockState::NoneObserved);
        assert_eq!(probe(&root(&dir), true), (LockState::NoneObserved, Some(2)));
        assert_eq!(probe(&root(&dir), false), (LockState::NoneObserved, None));
        fs::create_dir(dir.path().join("locks")).unwrap();
        assert_eq!(probe(&root(&dir), true), (LockState::NoneObserved, Some(2)));
    }

    #[test]
    fn a_lock_suppresses_the_count_and_odd_entries_are_unknown() {
        let dir = repo();
        fs::create_dir(dir.path().join("locks")).unwrap();
        fs::write(dir.path().join("locks").join(".DS_Store"), b"").unwrap();
        assert_eq!(probe(&root(&dir), true), (LockState::Unknown, None));
        fs::write(dir.path().join("locks").join(A), b"secret pid").unwrap();
        assert_eq!(probe(&root(&dir), true), (LockState::Present, None));
        // Lock contents are never read: an unreadable lock is still present.
        fs::write(dir.path().join("locks").join(B), b"").unwrap();
        assert_eq!(locks(&root(&dir)), LockState::Present);
    }

    #[test]
    fn linked_or_non_directory_locks_are_unknown() {
        let dir = repo();
        let other = tempfile::tempdir().unwrap();
        symlink(other.path(), dir.path().join("locks")).unwrap();
        assert_eq!(probe(&root(&dir), true), (LockState::Unknown, None));
        fs::remove_file(dir.path().join("locks")).unwrap();
        symlink(dir.path().join("missing"), dir.path().join("locks")).unwrap();
        assert_eq!(locks(&root(&dir)), LockState::Unknown);
        fs::remove_file(dir.path().join("locks")).unwrap();
        fs::write(dir.path().join("locks"), b"").unwrap();
        assert_eq!(locks(&root(&dir)), LockState::Unknown);
    }

    #[test]
    fn snapshot_counts_are_strict_and_never_partial() {
        let dir = repo();
        assert_eq!(snapshots(&root(&dir)), Some(2));
        let snaps = dir.path().join("snapshots");
        let upper = snaps.join(B.to_uppercase());
        fs::write(&upper, b"").unwrap();
        assert_eq!(snapshots(&root(&dir)), None);
        fs::remove_file(&upper).unwrap();
        let link = snaps.join(A.replace('0', "1"));
        symlink(snaps.join(A), &link).unwrap();
        assert_eq!(snapshots(&root(&dir)), None);
        fs::remove_file(&link).unwrap();
        fs::create_dir(&link).unwrap();
        assert_eq!(snapshots(&root(&dir)), None);
        fs::remove_dir(&link).unwrap();
        fs::write(snaps.join(".DS_Store"), b"").unwrap();
        assert_eq!(snapshots(&root(&dir)), None);
        fs::remove_file(snaps.join(".DS_Store")).unwrap();
        assert_eq!(snapshots(&root(&dir)), Some(2));
    }

    #[test]
    fn missing_linked_or_empty_snapshot_directories() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(snapshots(&root(&dir)), None);
        assert_eq!(probe(&root(&dir), true), (LockState::NoneObserved, None));
        let other = repo();
        symlink(other.path().join("snapshots"), dir.path().join("snapshots")).unwrap();
        assert_eq!(snapshots(&root(&dir)), None);
        fs::remove_file(dir.path().join("snapshots")).unwrap();
        fs::create_dir(dir.path().join("snapshots")).unwrap();
        assert_eq!(snapshots(&root(&dir)), Some(0));
    }

    #[test]
    fn snapshot_count_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let snaps = dir.path().join("snapshots");
        fs::create_dir(&snaps).unwrap();
        for i in 0..ENTRIES {
            fs::write(snaps.join(format!("{i:064x}")), b"").unwrap();
        }
        assert_eq!(snapshots(&root(&dir)), Some(ENTRIES as u32));
        fs::write(snaps.join(format!("{:064x}", ENTRIES)), b"").unwrap();
        assert_eq!(snapshots(&root(&dir)), None);
    }
}
