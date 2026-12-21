//! The move outbox: omitted while empty (earlier states load unchanged),
//! journaled as a delta, and kept across reopen and compaction.
use super::bench_tests::synthetic;
use super::*;
use crate::mount::file_moves::{Batch, Edge};

/// One batch naming exact event ids of `state`.
fn batch(state: &Namespace) -> Batch {
    let ids: Vec<String> = state.events.keys().take(3).cloned().collect();
    Batch {
        version: 1,
        edges: vec![Edge {
            source: ids[0].clone(),
            departure: ids[1].clone(),
            arrival: ids[2].clone(),
        }],
    }
}

#[test]
fn empty_outbox_is_not_written_and_earlier_states_load_empty() {
    let state = synthetic(3);
    let value = serde_json::to_value(&state).unwrap();
    assert!(value.get("move_outbox").is_none());
    let earlier: Namespace = serde_json::from_value(value).unwrap();
    assert!(earlier.move_outbox.is_empty());
}

#[test]
fn outbox_only_change_is_a_journal_delta_not_a_noop() {
    let state = synthetic(3);
    let mut next = state.clone();
    next.generation += 1;
    assert!(journal::Delta::between(&state, &next).is_noop(&state));
    next.move_outbox.insert("op".into(), batch(&state));
    assert!(!journal::Delta::between(&state, &next).is_noop(&state));
}

#[test]
fn outbox_insert_and_removal_append_to_the_journal_and_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = synthetic(50);
    state.save(dir.path()).unwrap();
    let checkpoint = fs::read(dir.path().join("namespace.json")).unwrap();

    let mut next = state.clone();
    next.move_outbox.insert("op-1".into(), batch(&state));
    next.save(dir.path()).unwrap();
    // Journaled: the checkpoint itself was not rewritten.
    assert_eq!(
        fs::read(dir.path().join("namespace.json")).unwrap(),
        checkpoint
    );
    let loaded = Namespace::load_existing(dir.path()).unwrap();
    assert_eq!(loaded.move_outbox, next.move_outbox);

    let mut removed = loaded.clone();
    removed.move_outbox.remove("op-1");
    removed.save(dir.path()).unwrap();
    assert_eq!(
        fs::read(dir.path().join("namespace.json")).unwrap(),
        checkpoint
    );
    assert!(Namespace::load_existing(dir.path())
        .unwrap()
        .move_outbox
        .is_empty());
}

#[test]
fn outbox_survives_a_full_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = synthetic(5);
    let pending = batch(&state);
    state.move_outbox.insert("op".into(), pending);
    state.save(dir.path()).unwrap();
    let loaded = Namespace::load_existing(dir.path()).unwrap();
    assert_eq!(loaded.move_outbox, state.move_outbox);
}
