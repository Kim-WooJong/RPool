use super::*;
use report::Snapshot;

fn row(letter: char, time: &str) -> Snapshot {
    Snapshot {
        id: letter.to_string().repeat(64),
        time: time.to_owned(),
    }
}
fn at(snapshot: &Snapshot, at: u64, kind: Kind) -> Entry {
    Entry {
        snapshot: snapshot.id.clone(),
        at,
        kind,
    }
}

#[test]
fn latest_save_is_not_a_remote_receipt_or_a_rehearsal() {
    let rows = [
        row('a', "1970-01-01T00:00:10Z"),
        row('b', "1970-01-01T01:00:20+01:00"),
        row('c', "1970-01-01T00:00:30Z"),
    ];
    let proof = [
        at(&rows[0], 15, Kind::Rehearsed),
        at(
            &rows[1],
            25,
            Kind::Remote {
                archive: "opaque".into(),
            },
        ),
    ];
    let facts = health::Facts::from_inventory(&rows, &proof, 32).unwrap();
    assert_eq!(facts.status["newest_local_snapshot_at"], 30);
    assert_eq!(facts.status["last_remote_verified_at"], 25);
    assert_eq!(facts.status["last_rehearsed_at"], 15);
    assert_eq!(facts.status["remote_matches_newest"], false);
    assert_eq!(facts.status["rehearsal_matches_newest"], false);
    assert!(facts.protected.contains(&rows[0].id));
    assert!(!facts.protected.contains(&rows[1].id));
    let rendered = facts.status.to_string();
    assert!(!rendered.contains("opaque") && rows.iter().all(|r| !rendered.contains(&r.id)));
    let fresh =
        health::Facts::from_inventory(&rows, &[at(&rows[2], 31, Kind::Rehearsed)], 32).unwrap();
    assert_eq!(fresh.status["rehearsal_matches_newest"], true);
    assert!(fresh.status["last_remote_verified_at"].is_null());
}

#[test]
fn ties_never_pick_a_winner_and_changed_or_future_evidence_is_not_clean() {
    let rows = [
        row('a', "1970-01-01T00:00:10Z"),
        row('b', "1970-01-01T00:00:10Z"),
    ];
    let proof = [at(&rows[0], 11, Kind::Rehearsed)];
    let facts = health::Facts::from_inventory(&rows, &proof, 12).unwrap();
    assert_eq!(facts.status["rehearsal_matches_newest"], false);
    assert!(health::Facts::from_inventory(&rows[1..], &proof, 12).is_err());
    assert!(health::Facts::from_inventory(&rows, &proof, 10).is_err());
    assert!(health::Facts::from_inventory(&rows, &[], 9).is_err());
    assert!(health::Facts::from_inventory(&rows, &[at(&rows[0], 8, Kind::Rehearsed)], 12).is_err());
    assert!(!health::same(&proof, &[at(&rows[1], 11, Kind::Rehearsed)]));
    assert!(!health::same(&proof, &[]));
    let empty = health::Facts::from_inventory(&[], &[], 12).unwrap();
    assert!(empty.status["newest_local_snapshot_at"].is_null());
    assert!(empty.status["last_rehearsed_at"].is_null());
}

#[test]
fn consent_and_exact_id_precede_any_file_access() {
    let mut o = Options {
        inputs: Inputs {
            executable: "/absent/tool".into(),
            sha256: "a".repeat(64),
            repository: "/absent/repository".into(),
            password_file: "/absent/password".into(),
        },
        pool: "lab".into(),
        evidence_dir: "/absent/evidence".into(),
        evidence_key_file: "/absent/key".into(),
        confirm_idle: false,
        command: Command::Status,
    };
    assert_eq!(o.check(), Err(Problem::Consent));
    o.confirm_idle = true;
    o.command = Command::Rehearse {
        confirm_restore: "latest".into(),
        to: "/absent/path".into(),
    };
    assert_eq!(o.check(), Err(Problem::Consent));
    assert!(!format!("{o:?}").contains("absent"));
}
