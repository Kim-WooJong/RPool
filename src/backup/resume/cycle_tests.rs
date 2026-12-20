use super::*;

const JOB: &str = "pc-1-photos";
const NOW: u64 = 123_456;

fn saved(ms: u64, completed: bool) -> State {
    let tree = Tree::from([
        ("dir".into(), None),
        ("dir/file".into(), Some((4, "a".repeat(64)))),
    ]);
    State {
        version: 2,
        id: format!("bki-v1-{JOB}-{ms:016x}-{}", "b".repeat(32)),
        source_identity: (1, 2),
        policy: "strict".into(),
        tree_hash: blake3::hash(&serde_json::to_vec(&tree).unwrap())
            .to_hex()
            .to_string(),
        entries: BTreeMap::from([
            ("dir".into(), Entry::Directory),
            (
                "dir/file".into(),
                Entry::File(Blob {
                    archive: Some(format!("bkb-v1-{}", "c".repeat(32))),
                    size: 4,
                    hash: "a".repeat(64),
                }),
            ),
        ]),
        completed,
        reused_files: 0,
        transfer: None,
    }
}

#[test]
fn transiently_missing_payload_blocks_index_but_shared_payload_counts_once() {
    let mut state = saved(NOW, false);
    let file = state.entries["dir/file"].clone();
    state.entries.insert("dir/duplicate".into(), file);
    let mut accepted = BTreeSet::new();
    assert!(require_payload_coverage(&state, &accepted).is_err());
    accepted.insert(format!("bkb-v1-{}", "c".repeat(32)));
    require_payload_coverage(&state, &accepted).unwrap();
    accepted.insert(format!("bkb-v1-{}", "f".repeat(32)));
    assert!(require_payload_coverage(&state, &accepted).is_err());
}

#[test]
fn bound_is_positive_checked_utc_seconds_and_inclusive_to_the_millisecond() {
    for invalid in [0, 124, u64::MAX / 1000 + 1, u64::MAX] {
        assert!(Cycle::new(invalid, NOW).is_err());
    }
    assert!(Cycle::new(123, 123_000).is_ok());
    let cycle = Cycle::new(123, NOW).unwrap();
    for ms in [122_999, 123_000, 123_001, NOW] {
        let mut run = saved(ms, false);
        // Even an older interruption must be reconciled alone. Only the
        // next invocation sees its completion and can start a successor.
        assert!(!cycle.needs_successor(JOB, &run, NOW).unwrap());
        run.completed = true;
        assert_eq!(cycle.needs_successor(JOB, &run, NOW).unwrap(), ms < 123_000);
    }
}

#[test]
fn rejects_wrong_job_noncanonical_or_implausible_ids_and_clock_regression() {
    let cycle = Cycle::new(123, NOW).unwrap();
    for completed in [true, false] {
        for ms in [0, NOW + 1, u64::MAX] {
            assert!(cycle
                .needs_successor(JOB, &saved(ms, completed), NOW)
                .is_err());
        }
        let mut run = saved(122_999, completed);
        assert!(cycle.needs_successor("pc-1", &run, NOW).is_err());
        assert!(cycle.needs_successor(JOB, &run, 122_999).is_err());
        assert!(run.id.pop().is_some());
        assert!(cycle.needs_successor(JOB, &run, NOW).is_err());
    }
}

#[test]
fn strict_binding_must_match_even_when_a_completed_run_is_old() {
    for completed in [true, false] {
        let mut run = saved(122_999, completed);
        check_binding(&run, JOB, (1, 2), 2, |id| {
            assert_eq!(id, run.id.as_str());
            Ok(run.policy.clone())
        })
        .unwrap();
        assert!(check_binding(&run, JOB, (1, 2), 2, |_| Ok("changed".into())).is_err());
        assert!(check_binding(&run, JOB, (1, 3), 2, |_| unreachable!()).is_err());
        run.version = 1;
        assert!(check_binding(&run, JOB, (1, 2), 2, |_| unreachable!()).is_err());
    }
}

#[test]
fn damaged_completed_record_is_neither_success_nor_permission_to_advance() {
    let cycle = Cycle::new(123, NOW).unwrap();
    for ms in [122_999, 123_000] {
        let mut run = saved(ms, true);
        run.tree_hash.clear();
        assert!(cycle.needs_successor(JOB, &run, NOW).is_err());
        let mut run = saved(ms, true);
        let Entry::File(blob) = run.entries.get_mut("dir/file").unwrap() else {
            unreachable!()
        };
        blob.archive = None;
        assert!(cycle.needs_successor(JOB, &run, NOW).is_err());
    }
}
