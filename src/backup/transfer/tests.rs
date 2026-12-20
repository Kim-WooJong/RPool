//! Synthetic approval and tamper checks. No configuration, disk or transport needed.
use super::*;
use crate::backup::model::{self, Blob, Entry, Snapshot};

fn fixture() -> (State, Tree, String, Vec<u8>) {
    let entries = std::collections::BTreeMap::from([
        ("data".to_owned(), Entry::Directory),
        (
            "config".to_owned(),
            Entry::File(Blob {
                size: 3,
                hash: blake3::hash(b"cfg").to_hex().to_string(),
                archive: Some(format!("bkb-v1-{}", "1".repeat(32))),
            }),
        ),
    ]);
    let tree = check::entries_tree(&entries);
    let job = job_for(&tree).unwrap();
    let mut state = State {
        version: 2,
        id: format!("bki-v1-{job}-0000000000000001-{}", "a".repeat(32)),
        source_identity: (12, 34),
        policy: "test policy".into(),
        tree_hash: resume::tree_hash(&tree).unwrap(),
        entries,
        completed: false,
        reused_files: 0,
        transfer: None,
    };
    let payload = resume::index_payload(&job, &state).unwrap();
    let token = ticket::issue("test pool", &"b".repeat(64), &state, &payload).unwrap();
    state.transfer = Some(Delivery {
        ticket: token.clone(),
        dispatched: false,
    });
    (state, tree, token, payload)
}

#[test]
fn portable_canonical_pins_and_non_native_namespace() {
    let (state, mut tree, token, _) = fixture();
    let ticket = Ticket::parse(&token).unwrap();
    assert_eq!(
        describe(&token).unwrap(),
        (state.id.clone(), "b".repeat(64))
    );
    assert!(token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')));
    assert!(model::check_job(ticket.job).is_err());
    assert!(model::check_job(&format!("r3-{}", "a".repeat(29))).is_ok());
    assert!(crate::backup::is_backup_archive_name(&state.id));
    assert!(ticket.check_pool("another pool").is_err());
    assert!(describe_for_pool(&token, "another pool").is_err());
    assert_eq!(describe_for_pool(&token, "test pool").unwrap(), describe(&token).unwrap());
    verify_recovered(&token, &tree).unwrap();
    assert!(describe(&format!("{token}\n")).is_err());
    assert!(describe(&token.replacen("r3v1", "r3v2", 1)).is_err());
    let other = token.replacen(&"b".repeat(64), &"c".repeat(64), 1);
    assert!(describe(&other).is_err());
    tree.insert("extra".into(), None);
    assert!(verify_recovered(&token, &tree).is_err());
    assert_eq!(job_for(&tree).unwrap(), ticket.job);
    assert!(ticket.check_tree(&tree).is_err());
}

#[test]
fn resume_requires_dispatch_and_never_trusts_completion_alone() {
    let (mut state, tree, token, payload) = fixture();
    let mut approval = Approval {
        ticket: Ticket::parse(&token).unwrap(),
        expected: &tree,
        resume: true,
    };
    assert!(approval.authorize(&mut state, &tree, &payload).is_err());
    approval.resume = false;
    approval.authorize(&mut state, &tree, &payload).unwrap();
    assert!(approval.authorize(&mut state, &tree, &payload).is_err());
    approval.resume = true;
    approval.authorize(&mut state, &tree, &payload).unwrap();
    state.completed = true;
    approval.authorize(&mut state, &tree, &payload).unwrap();
    assert!(approval
        .authorize(&mut state, &tree, b"other index")
        .is_err());
    state.source_identity.1 += 1;
    assert!(approval.authorize(&mut state, &tree, &payload).is_err());
    state.source_identity.1 -= 1;
    state.entries.remove("data");
    assert!(approval.authorize(&mut state, &tree, &payload).is_err());
}

#[test]
fn recovery_rejects_changed_archive_even_for_identical_logical_bytes() {
    let (_, tree, token, payload) = fixture();
    let ticket = Ticket::parse(&token).unwrap();
    let mut snapshot: Snapshot = serde_json::from_slice(&payload).unwrap();
    assert_eq!(ticket.check_snapshot(&snapshot).unwrap(), tree);
    let Entry::File(blob) = snapshot.entries.get_mut("config").unwrap() else {
        panic!()
    };
    blob.archive = Some(format!("bkb-v1-{}", "2".repeat(32)));
    assert_eq!(check::expected_tree(&snapshot), tree);
    assert!(ticket.check_snapshot(&snapshot).is_err());
}
