//! Ignored end-to-end run over the REAL `FsCore::explorer_move`. Its files
//! form a v4 group only when the per-pool rollout flag is set for this one
//! test process from the command line (`docs/MOVE_BUNDLE_LAB.md`). The test
//! reads that flag and never sets or clears any process environment.
use super::inventory::Inventory;
use super::receiver::{receive, Hold, Refusal, Verdict};
use super::sender::{Accepted, Ledger, Local, Remote};
use super::tests::{applied, files, receiver, snapshot, POOL};
use crate::mount::fs_core::FsCore;
use crate::mount::history_bridge::testing::v6_drive;
use crate::mount::namespace::Namespace;
use crate::mount::shared_model::MOVE_EVENT_VERSION;
use crate::prelude::*;
use std::sync::atomic::AtomicBool;

#[test]
#[ignore = "explicit: RPOOL_MOVE_LINEAGE_POOL=test, see docs/MOVE_BUNDLE_LAB.md"]
fn explorer_move_v4_group_bundle_end_to_end() {
    assert_eq!(
        std::env::var("RPOOL_MOVE_LINEAGE_POOL").ok().as_deref(),
        Some(POOL),
        "set RPOOL_MOVE_LINEAGE_POOL=test for this cargo test process only"
    );
    let workspace = tempfile::tempdir().unwrap();
    let drive = Arc::new(v6_drive(
        workspace.path(),
        files(&["proj/src/a.txt", "proj/src/sub/b.txt"], 64),
    ));
    {
        let mut state = drive.state.lock().unwrap();
        state.seed_folders().unwrap();
        state.save(workspace.path()).unwrap();
    }
    let core = FsCore::new(drive.clone()).unwrap();
    core.mkdir("proj/src/empty").unwrap();
    core.mkdir("new").unwrap();
    let before = Namespace::load_existing(workspace.path()).unwrap();
    let pcs: Vec<tempfile::TempDir> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let devices: Vec<String> = pcs
        .iter()
        .enumerate()
        .map(|(i, pc)| receiver(pc.path(), &format!("pc{i}"), &before))
        .collect();

    let generation = drive.state.lock().unwrap().generation;
    core.explorer_move(generation, "proj/src", "new/dst", &AtomicBool::new(false))
        .unwrap();
    let after = Namespace::load_existing(workspace.path()).unwrap();
    let inventory =
        Inventory::from_saved(&before, &after, POOL, "proj/src", "new/dst", &devices[..2]).unwrap();
    assert!(inventory.files.iter().all(|f| {
        after.events[&f.departure].version == MOVE_EVENT_VERSION
            && after.events[&f.arrival].version == MOVE_EVENT_VERSION
    }));
    let id = inventory.id().unwrap();
    let objects = inventory.delivery(&after).unwrap();

    // PC 0: every incomplete prefix is held without a transition.
    let first = pcs[0].path();
    let untouched = snapshot(first);
    for end in 0..objects.len() {
        match receive(first, POOL, &id, &objects[..end]).unwrap() {
            Verdict::Held(Hold::Inventory | Hold::Members { .. }) => {}
            other => panic!("prefix {end}: {other:?}"),
        }
        assert_eq!(snapshot(first), untouched);
    }
    let r0 = applied(receive(first, POOL, &id, &objects).unwrap());
    // PC 1: the reverse order converges on the same outcome.
    let mut reversed = objects.clone();
    reversed.reverse();
    let r1 = applied(receive(pcs[1].path(), POOL, &id, &reversed).unwrap());
    let (_, files0, dirs0) = snapshot(first);
    let (_, files1, dirs1) = snapshot(pcs[1].path());
    assert_eq!((&files0, &dirs0), (&files1, &dirs1));
    assert!(files0.contains_key("new/dst/a.txt") && files0.contains_key("new/dst/sub/b.txt"));
    assert!(dirs0.contains("new/dst/empty") && dirs0.contains("proj"));
    assert!(!dirs0.iter().any(|d| super::within(d, "proj/src")));
    // PC 2 is not named.
    assert!(matches!(
        receive(pcs[2].path(), POOL, &id, &objects).unwrap(),
        Verdict::Refused(Refusal::Foreign, _)
    ));

    let ledger_dir = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::start(ledger_dir.path(), &inventory).unwrap();
    assert!(matches!(
        ledger.status(&after).local,
        Local::Unpublished { .. }
    ));
    assert_eq!(
        ledger.accept(&r0.encode().unwrap().1).unwrap(),
        Accepted::Recorded
    );
    let status = ledger.status(&after);
    assert_eq!(
        status.receivers[&devices[0]],
        Remote::Durable {
            generation: r0.receiver_generation
        }
    );
    assert_eq!(status.receivers[&devices[1]], Remote::NotSeen);
    assert_eq!(
        ledger.accept(&r1.encode().unwrap().1).unwrap(),
        Accepted::Recorded
    );
    eprintln!(
        "MOVE_BUNDLE_LAB real_explorer_move=true files={} folders={} objects={} named=2 applied=2 unnamed=refused bodies_verified=false",
        inventory.files.len(),
        inventory.folders.len(),
        objects.len()
    );
}
