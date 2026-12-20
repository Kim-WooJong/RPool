//! Same tree shape as the previous local benchmark. Only metadata moves;
//! use small, distinct fake payload references and no real accounts or mounts.
use super::inventory::Inventory;
use super::receiver::{receive, Verdict};
use super::sender::{Accepted, Ledger, Remote};
use super::tests::{applied, event, receiver, snapshot, POOL};
use crate::mount::fs_core::FsCore;
use crate::mount::history_bridge::testing::v6_drive;
use crate::mount::namespace::Namespace;
use crate::prelude::*;
use std::sync::atomic::AtomicBool;

#[test]
#[ignore = "large isolated same-pool receipt trial, explicit process-local v4 rollout"]
fn large_tree_missing_empty_folder_and_independent_receipts() {
    assert_eq!(
        std::env::var("RPOOL_MOVE_LINEAGE_POOL").ok().as_deref(),
        Some(POOL)
    );
    const FILES: usize = 5184;
    const DIRS: usize = 2404;
    const FILLED: usize = 1803;
    let root = tempfile::tempdir().unwrap();
    let events = (0..FILES)
        .map(|i| {
            let e = event(
                &format!("src/d{:04}/f{i:05}", i % FILLED),
                &(i as u32).to_le_bytes(),
            );
            (e.id().unwrap(), e)
        })
        .collect();
    let drive = Arc::new(v6_drive(root.path(), events));
    {
        let mut s = drive.state.lock().unwrap();
        s.directories.extend(["parent".into(), "src".into()]);
        s.directories
            .extend((0..DIRS).map(|d| format!("src/d{d:04}")));
        s.seed_folders().unwrap();
        let ids: Vec<_> = s.folder_records.keys().cloned().collect();
        s.folders_published.extend(ids);
        s.save(root.path()).unwrap();
    }
    let before = Namespace::load_existing(root.path()).unwrap();
    let pcs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let devices = [
        receiver(pcs[0].path(), "one", &before),
        receiver(pcs[1].path(), "two", &before),
    ];
    let core = FsCore::new(drive.clone()).unwrap();
    core.explorer_move(
        before.generation,
        "src",
        "parent/dst",
        &AtomicBool::new(false),
    )
    .unwrap();
    let after = Namespace::load_existing(root.path()).unwrap();
    let bundle =
        Inventory::from_saved(&before, &after, POOL, "src", "parent/dst", &devices).unwrap();
    assert_eq!(
        (bundle.files.len(), bundle.folders.len()),
        (FILES, (DIRS + 1) * 2)
    );
    let inventory = bundle.id().unwrap();
    let mut objects = bundle.delivery(&after).unwrap();
    let last = &bundle
        .folders
        .iter()
        .find(|f| f.path == "parent/dst/d2403" && f.present)
        .unwrap()
        .id;
    let index = objects.iter().position(|o| &o.id == last).unwrap();
    let end = objects.len() - 1;
    objects.swap(index, end);
    let ledger_root = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::start(ledger_root.path(), &bundle).unwrap();
    let expected = snapshot(root.path());
    for (i, dir) in pcs.iter().enumerate() {
        let old = snapshot(dir.path());
        assert_eq!(old.1.len(), FILES);
        assert!(old.2.contains("src/d2403"));
        assert_eq!(
            ledger.status(&after).receivers[&devices[i]],
            Remote::NotSeen
        );
        if i == 0 {
            for cut in [137, 1 + 2 * FILES, end] {
                assert!(matches!(
                    receive(dir.path(), POOL, &inventory, &objects[..cut]).unwrap(),
                    Verdict::Held(_)
                ));
                assert_eq!(snapshot(dir.path()), old);
                assert_eq!(
                    ledger.status(&after).receivers[&devices[i]],
                    Remote::NotSeen
                );
            }
        } else {
            objects.reverse();
        }
        let receipt = applied(receive(dir.path(), POOL, &inventory, &objects).unwrap());
        assert!(!receipt.file_bodies_verified);
        let now = snapshot(dir.path());
        assert_eq!(now.0, old.0 + 1);
        assert_eq!((&now.1, &now.2), (&expected.1, &expected.2));
        assert!(now.2.contains("parent/dst/d2403"));
        assert!(!now.2.contains("src"));
        let bytes = receipt.encode().unwrap().1;
        assert_eq!(ledger.accept(&bytes).unwrap(), Accepted::Recorded);
        assert_eq!(ledger.accept(&bytes).unwrap(), Accepted::Unchanged);
        assert!(matches!(
            ledger.status(&after).receivers[&devices[i]],
            Remote::Durable { .. }
        ));
        assert!(matches!(
            receive(dir.path(), POOL, &inventory, &objects).unwrap(),
            Verdict::AlreadyApplied(_)
        ));
        assert_eq!(snapshot(dir.path()), now);
    }
    eprintln!("BUNDLE_SCALE files={FILES} child_dirs={DIRS} empty={} members={} partial_cuts=3 receiver_count=2 generation_delta=1 duplicate_changes=0 payloads_verified=false",DIRS-FILLED,end);
}
