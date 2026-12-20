//! Small deterministic, non-live lab tests on throwaway temp workspaces:
//! no remote, rclone, network, credential or process-environment mutation.
//! Their v4 groups are staged through the same `Namespace` primitives as the
//! grouped branch of `FsCore::explorer_move`; `harness.rs` runs the real one.
use super::inventory::Inventory;
use super::receipt::Receipt;
use super::receiver::{receive, Hold, Refusal, Verdict};
use super::sender::{Accepted, Ledger, Local, ReceiptRefusal, Remote};
use super::{within, Kind, Object};
use crate::mount::crash;
use crate::mount::metadata_limits::RECORD_BYTES_MAX;
use crate::mount::namespace::{random_id, Namespace};
use crate::mount::shared_model::{Content, Event, MoveTag, MOVE_EVENT_VERSION};
use crate::mount::virtual_drive::VirtualDrive;
use crate::mount::virtual_tests::content;
use crate::prelude::*;
use std::sync::atomic::AtomicBool;

pub(super) const POOL: &str = "test";

pub(super) fn event(path: &str, bytes: &[u8]) -> Event {
    Event {
        version: 1,
        worker: "origin".into(),
        device: "origin-device".into(),
        path: path.into(),
        parents: vec![],
        content: Some(content(bytes)),
        moved: None,
    }
}

/// `stable` unrelated files keep small saves on the journal path, as in the
/// namespace crash tests (tests compact once the journal outgrows the
/// checkpoint).
pub(super) fn files(paths: &[&str], stable: usize) -> BTreeMap<String, Event> {
    let mut events = BTreeMap::new();
    for path in paths {
        let e = event(path, path.as_bytes());
        events.insert(e.id().unwrap(), e);
    }
    for i in 0..stable {
        let e = event(&format!("stable/f{i}"), format!("stable {i}").as_bytes());
        events.insert(e.id().unwrap(), e);
    }
    events
}

/// A synced v6 sender workspace holding `paths` and explicit empty
/// `folders`, all already published by its own publisher.
fn sender(root: &Path, paths: &[&str], folders: &[&str]) -> Namespace {
    let mut state = Namespace::create("sender").unwrap();
    state.version = 6;
    let events = files(paths, 64);
    let ids: Vec<String> = events.keys().cloned().collect();
    state.ingest(events).unwrap();
    state.published.extend(ids);
    state.seed_folders().unwrap();
    for folder in folders {
        state.add_folder(folder).unwrap();
    }
    let records: Vec<String> = state.folder_records.keys().cloned().collect();
    state.folders_published.extend(records);
    state.save(root).unwrap();
    Namespace::load_existing(root).unwrap()
}

/// A receiving PC that already pulled everything in `seen`. Returns its device.
pub(super) fn receiver(root: &Path, worker: &str, seen: &Namespace) -> String {
    let mut state = Namespace::create(worker).unwrap();
    state.version = 6;
    state
        .ingest(
            seen.events
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
        .unwrap();
    state.seed_folders().unwrap();
    state.folder_records.extend(
        seen.folder_records
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    state.save(root).unwrap();
    state.device.clone()
}

/// The grouped branch of `fs_core::explorer_move::MovePlan::apply` through
/// the same staging primitives, without the process-wide rollout flag.
fn stage_grouped(next: &mut Namespace, from: &str, to: &str) {
    let view = next.projected().unwrap();
    let moved: Vec<(String, String, Content)> = view
        .iter()
        .filter(|(path, _)| within(path, from))
        .map(|(path, r)| {
            let content = r.event.content.clone().unwrap();
            (path.clone(), r.event_id.clone(), content)
        })
        .collect();
    let members = moved.len() as u32;
    let operation = (!moved.is_empty()).then(|| random_id().unwrap());
    let prior = next.clone();
    for (path, source, content) in moved {
        let target = format!("{to}{}", &path[from.len()..]);
        let mut destination = VirtualDrive::draft_intent(&target).unwrap();
        destination.parents = prior.heads_at(&target).unwrap();
        let mut departure = VirtualDrive::draft_intent(&path).unwrap();
        departure.parents = vec![source.clone()];
        let tag = operation.clone().map(|operation| MoveTag {
            operation,
            members,
            source,
            from: path.clone(),
            to: target.clone(),
        });
        next.stage_move_event(&departure, None, tag.clone())
            .unwrap();
        next.stage_move_event(&destination, Some(content), tag)
            .unwrap();
    }
    let dirs: BTreeMap<String, String> = next
        .directories
        .iter()
        .filter(|d| within(d, from))
        .map(|d| (d.clone(), format!("{to}{}", &d[from.len()..])))
        .collect();
    next.relocate_folders(&dirs).unwrap();
    crate::mount::virtual_drive::preserve_parent_directories(next, from).unwrap();
}

/// Durable loads before and after one grouped move of the sender.
fn grouped_move(root: &Path, from: &str, to: &str) -> (Namespace, Namespace) {
    let before = Namespace::load_existing(root).unwrap();
    let mut next = before.clone();
    stage_grouped(&mut next, from, to);
    next.save(root).unwrap();
    (before, Namespace::load_existing(root).unwrap())
}

struct Lab {
    _dirs: Vec<tempfile::TempDir>,
    sender: PathBuf,
    before: Namespace,
    after: Namespace,
    receivers: Vec<(PathBuf, String)>,
    inventory: Inventory,
    id: String,
    objects: Vec<Object>,
}

fn lab(paths: &[&str], folders: &[&str], from: &str, to: &str, receivers: usize) -> Lab {
    let sender_dir = tempfile::tempdir().unwrap();
    let seed = sender(sender_dir.path(), paths, folders);
    let mut dirs = Vec::new();
    let mut named = Vec::new();
    for i in 0..receivers {
        let dir = tempfile::tempdir().unwrap();
        let device = receiver(dir.path(), &format!("pc{i}"), &seed);
        named.push((dir.path().to_path_buf(), device));
        dirs.push(dir);
    }
    let (before, after) = grouped_move(sender_dir.path(), from, to);
    let devices: Vec<String> = named.iter().map(|(_, d)| d.clone()).collect();
    let inventory = Inventory::from_saved(&before, &after, POOL, from, to, &devices).unwrap();
    let id = inventory.id().unwrap();
    let objects = inventory.delivery(&after).unwrap();
    let sender = sender_dir.path().to_path_buf();
    dirs.push(sender_dir);
    Lab {
        _dirs: dirs,
        sender,
        before,
        after,
        receivers: named,
        inventory,
        id,
        objects,
    }
}

type Snapshot = (u64, BTreeMap<String, String>, BTreeSet<String>);

/// Generation, visible files and folders of the durable namespace.
pub(super) fn snapshot(root: &Path) -> Snapshot {
    let state = Namespace::load_existing(root).unwrap();
    let files = state
        .projected()
        .unwrap()
        .iter()
        .map(|(p, r)| (p.clone(), r.event_id.clone()))
        .collect();
    (
        state.generation,
        files,
        state.directories.iter().cloned().collect(),
    )
}

pub(super) fn applied(verdict: Verdict) -> Receipt {
    match verdict {
        Verdict::Applied(receipt) => receipt,
        other => panic!("expected Applied, got {other:?}"),
    }
}

/// Asserts a refusal of `want` and an unchanged durable receiver.
fn expect_refused(root: &Path, before: &Snapshot, id: &str, objects: &[Object], want: Refusal) {
    match receive(root, POOL, id, objects).unwrap() {
        Verdict::Refused(kind, why) => assert_eq!(kind, want, "{why}"),
        other => panic!("expected {want:?}, got {other:?}"),
    }
    assert_eq!(&snapshot(root), before);
}

/// Canonical bytes of an edited copy of `receipt`.
fn forge(receipt: &Receipt, edit: impl Fn(&mut Receipt)) -> Vec<u8> {
    let mut forged = receipt.clone();
    edit(&mut forged);
    forged.encode().unwrap().1
}

/// Re-encodes a (possibly tampered) inventory under its new id.
fn with_inventory(objects: &[Object], inventory: &Inventory) -> (String, Vec<Object>) {
    let bytes = serde_json::to_vec(inventory).unwrap();
    let id = blake3::hash(&bytes).to_hex().to_string();
    let mut out = objects.to_vec();
    assert_eq!(out[0].kind, Kind::Inventory);
    out[0] = Object {
        kind: Kind::Inventory,
        id: id.clone(),
        bytes,
    };
    (id, out)
}

#[test]
fn bundle_lab_whole_bundle_is_one_transition_and_receipt_follows_reload() {
    let lab = lab(
        &["src/a.txt", "src/sub/b.txt"],
        &["src/empty", "src/sub/deeper"],
        "src",
        "dst",
        1,
    );
    let (root, device) = &lab.receivers[0];
    assert!(lab.inventory.operation.is_some());
    assert_eq!(lab.inventory.files.len(), 2);
    assert!(lab.inventory.files.iter().all(|f| {
        lab.after.events[&f.arrival].version == MOVE_EVENT_VERSION
            && lab.after.events[&f.departure].version == MOVE_EVENT_VERSION
    }));
    let (generation, _, _) = snapshot(root);
    let receipt = applied(receive(root, POOL, &lab.id, &lab.objects).unwrap());
    let (now, files, dirs) = snapshot(root);
    assert_eq!(now, generation + 1, "exactly one durable save");
    assert_eq!(receipt.receiver_generation, now);
    assert_eq!(&receipt.receiver_device, device);
    assert!(!receipt.file_bodies_verified);
    assert!(files.contains_key("dst/a.txt") && files.contains_key("dst/sub/b.txt"));
    assert!(!files.keys().any(|p| within(p, "src")));
    for d in ["dst", "dst/empty", "dst/sub", "dst/sub/deeper"] {
        assert!(dirs.contains(d), "{d}");
    }
    assert!(!dirs.iter().any(|d| within(d, "src")));
    let state = Namespace::load_existing(root).unwrap();
    let view = state.projected().unwrap();
    for f in &lab.inventory.files {
        assert_eq!(
            serde_json::to_vec(&view[&f.to].event.content).unwrap(),
            serde_json::to_vec(&lab.before.events[&f.source].content).unwrap()
        );
    }
    match receive(root, POOL, &lab.id, &lab.objects).unwrap() {
        Verdict::AlreadyApplied(again) => assert_eq!(again, receipt),
        other => panic!("re-delivery must not transition again: {other:?}"),
    }
    assert_eq!(snapshot(root).0, now);
}

#[test]
fn bundle_lab_incomplete_and_reordered_batches_are_held_until_whole() {
    let lab = lab(&["src/a", "src/b"], &["src/empty"], "src", "dst", 2);
    let (first, _) = &lab.receivers[0];
    let before = snapshot(first);
    assert!(matches!(
        receive(first, POOL, &lab.id, &[]).unwrap(),
        Verdict::Held(Hold::Inventory)
    ));
    for omitted in 0..lab.objects.len() {
        let mut partial = lab.objects.clone();
        let gone = partial.remove(omitted);
        match (gone.kind, receive(first, POOL, &lab.id, &partial).unwrap()) {
            (Kind::Inventory, Verdict::Held(Hold::Inventory))
            | (
                Kind::Event,
                Verdict::Held(Hold::Members {
                    files: 1,
                    folders: 0,
                }),
            )
            | (
                Kind::Folder,
                Verdict::Held(Hold::Members {
                    files: 0,
                    folders: 1,
                }),
            ) => {}
            (kind, other) => panic!("omitting one {kind:?}: {other:?}"),
        }
        assert_eq!(snapshot(first), before, "no transition while incomplete");
    }
    // Opposite orders, every object delivered twice: one identical outcome.
    let mut forward = lab.objects.clone();
    forward.extend(lab.objects.iter().cloned());
    let mut backward = forward.clone();
    backward.reverse();
    let a = applied(receive(first, POOL, &lab.id, &forward).unwrap());
    let (second, _) = &lab.receivers[1];
    let b = applied(receive(second, POOL, &lab.id, &backward).unwrap());
    assert_eq!(a.expectation, b.expectation);
    assert_ne!(a.receiver_device, b.receiver_device);
    assert_eq!(snapshot(first).0, before.0 + 1);
    let (_, files_a, dirs_a) = snapshot(first);
    let (_, files_b, dirs_b) = snapshot(second);
    assert_eq!((files_a, dirs_a), (files_b, dirs_b));
}

#[test]
fn bundle_lab_interrupted_receiver_save_reopens_whole_old_or_whole_new() {
    for (point, installed) in [
        ("namespace.journal_torn", false),
        ("namespace.after_journal_append", true),
    ] {
        let lab = lab(&["src/a", "src/b"], &["src/empty"], "src", "dst", 1);
        let (root, _) = &lab.receivers[0];
        let before = snapshot(root);
        crash::arm(point);
        let result = receive(root, POOL, &lab.id, &lab.objects);
        assert!(
            crash::disarm().is_none(),
            "crash point not reached: {point}"
        );
        assert!(result.is_err(), "{point}: an uncertain save issues nothing");
        let (_, files, dirs) = snapshot(root);
        let (yes, no) = if installed {
            ("dst", "src")
        } else {
            ("src", "dst")
        };
        for name in ["a", "b"] {
            assert!(files.contains_key(&format!("{yes}/{name}")), "{point}");
        }
        assert!(!files.keys().any(|p| within(p, no)), "{point}");
        assert!(dirs.contains(&format!("{yes}/empty")), "{point}");
        assert!(!dirs.contains(&format!("{no}/empty")), "{point}");
        if !installed {
            assert_eq!(snapshot(root), before);
        }
        // Restart: the same immutable delivery is evaluated from disk again.
        let receipt = match (
            installed,
            receive(root, POOL, &lab.id, &lab.objects).unwrap(),
        ) {
            (false, Verdict::Applied(r)) | (true, Verdict::AlreadyApplied(r)) => r,
            (_, other) => panic!("{point}: {other:?}"),
        };
        assert_eq!(receipt.receiver_generation, snapshot(root).0);
    }
}

#[test]
fn bundle_lab_interrupted_sender_save_yields_no_inventory() {
    let dir = tempfile::tempdir().unwrap();
    sender(dir.path(), &["src/a", "src/b"], &["src/empty"]);
    let before = Namespace::load_existing(dir.path()).unwrap();
    let mut next = before.clone();
    stage_grouped(&mut next, "src", "dst");
    crash::arm("namespace.journal_torn");
    assert!(next.save(dir.path()).is_err());
    assert!(crash::disarm().is_none());
    drop(next);
    let reloaded = Namespace::load_existing(dir.path()).unwrap();
    let error = Inventory::from_saved(&before, &reloaded, POOL, "src", "dst", &["e".repeat(64)])
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("nothing to bundle"),
        "{error:#}"
    );
}

#[test]
fn bundle_lab_restart_between_partial_deliveries_and_sender_ledger_reload() {
    let lab = lab(&["src/a", "src/b", "src/c"], &["src/e1"], "src", "dst", 2);
    let ledger_dir = tempfile::tempdir().unwrap();
    drop(Ledger::start(ledger_dir.path(), &lab.inventory).unwrap());
    let (root, device) = &lab.receivers[0];
    let half = lab.objects.len() / 2;
    let mut early: Vec<Object> = lab.objects[1..=half].to_vec();
    assert!(matches!(
        receive(root, POOL, &lab.id, &early).unwrap(),
        Verdict::Held(Hold::Inventory)
    ));
    early.push(lab.objects[0].clone());
    assert!(matches!(
        receive(root, POOL, &lab.id, &early).unwrap(),
        Verdict::Held(Hold::Members { .. })
    ));
    // The receiver persisted nothing about the held batch.
    let reopened = Namespace::load_existing(root).unwrap();
    assert!(!reopened
        .projected()
        .unwrap()
        .keys()
        .any(|p| within(p, "dst")));
    drop(reopened);
    let receipt = applied(receive(root, POOL, &lab.id, &lab.objects).unwrap());
    let mut ledger = Ledger::load(ledger_dir.path()).unwrap();
    let (_, bytes) = receipt.encode().unwrap();
    assert_eq!(ledger.accept(&bytes).unwrap(), Accepted::Recorded);
    drop(ledger);
    let ledger = Ledger::load(ledger_dir.path()).unwrap();
    let status = ledger.status(&lab.after);
    assert_eq!(
        status.receivers[device],
        Remote::Durable {
            generation: receipt.receiver_generation
        }
    );
    assert_eq!(status.receivers[&lab.receivers[1].1], Remote::NotSeen);
}

#[test]
fn bundle_lab_folders_only_move_is_one_transition_without_a_file_group() {
    let lab = lab(&[], &["src/one", "src/two/three"], "src", "dst", 1);
    assert!(lab.inventory.operation.is_none() && lab.inventory.files.is_empty());
    let (root, _) = &lab.receivers[0];
    let before = snapshot(root);
    for omitted in 1..lab.objects.len() {
        let mut partial = lab.objects.clone();
        partial.remove(omitted);
        assert_eq!(
            receive(root, POOL, &lab.id, &partial).unwrap(),
            Verdict::Held(Hold::Members {
                files: 0,
                folders: 1
            })
        );
        assert_eq!(snapshot(root), before);
    }
    applied(receive(root, POOL, &lab.id, &lab.objects).unwrap());
    let (_, _, dirs) = snapshot(root);
    for d in ["dst", "dst/one", "dst/two", "dst/two/three"] {
        assert!(dirs.contains(d), "{d}");
    }
    assert!(!dirs.iter().any(|d| within(d, "src")));
}

#[test]
fn bundle_lab_new_nested_destination_and_emptied_parent_are_kept() {
    let lab = lab(
        &["proj/src/a"],
        &["proj/src/empty"],
        "proj/src",
        "new/deep/dst",
        1,
    );
    assert!(
        lab.inventory
            .folders
            .iter()
            .any(|m| m.present && m.path == "proj"),
        "the emptied source parent is kept explicitly: {:?}",
        lab.inventory.folders
    );
    let (root, _) = &lab.receivers[0];
    let (_, _, dirs) = snapshot(root);
    assert!(!dirs.iter().any(|d| within(d, "new")));
    applied(receive(root, POOL, &lab.id, &lab.objects).unwrap());
    let (_, files, dirs) = snapshot(root);
    assert!(files.contains_key("new/deep/dst/a"));
    for d in [
        "proj",
        "new",
        "new/deep",
        "new/deep/dst",
        "new/deep/dst/empty",
    ] {
        assert!(dirs.contains(d), "{d}");
    }
    assert!(!dirs.iter().any(|d| within(d, "proj/src")));
}

#[test]
fn bundle_lab_corrupt_tampered_duplicate_foreign_and_oversized_batches_change_nothing() {
    let lab = lab(&["src/a", "src/b"], &["src/empty"], "src", "dst", 1);
    let (root, _) = &lab.receivers[0];
    let before = snapshot(root);
    let arrival = lab
        .objects
        .iter()
        .position(|o| o.id == lab.inventory.files[0].arrival)
        .unwrap();

    let mut cut = lab.objects.clone();
    cut[arrival].bytes.pop();
    expect_refused(root, &before, &lab.id, &cut, Refusal::Corrupt);

    let mut conflicting = lab.objects.clone();
    let mut other = conflicting[arrival].clone();
    other.bytes.push(b' ');
    conflicting.push(other);
    expect_refused(root, &before, &lab.id, &conflicting, Refusal::Corrupt);

    let mut pretty = lab.objects.clone();
    let value: serde_json::Value = serde_json::from_slice(&pretty[0].bytes).unwrap();
    pretty[0].bytes = serde_json::to_vec_pretty(&value).unwrap();
    expect_refused(root, &before, &lab.id, &pretty, Refusal::Corrupt);

    let mut value: serde_json::Value = serde_json::from_slice(&lab.objects[0].bytes).unwrap();
    value["extra"] = serde_json::json!(true);
    let bytes = serde_json::to_vec(&value).unwrap();
    let mut unknown = lab.objects.clone();
    let unknown_id = blake3::hash(&bytes).to_hex().to_string();
    unknown[0] = Object {
        kind: Kind::Inventory,
        id: unknown_id.clone(),
        bytes,
    };
    expect_refused(root, &before, &unknown_id, &unknown, Refusal::Corrupt);

    let mut fewer = lab.inventory.clone();
    fewer.files.pop();
    let (id, objects) = with_inventory(&lab.objects, &fewer);
    expect_refused(root, &before, &id, &objects, Refusal::Tampered);

    let mut repeated = lab.inventory.clone();
    let first = repeated.files[0].clone();
    repeated.files.insert(0, first);
    let (id, objects) = with_inventory(&lab.objects, &repeated);
    expect_refused(root, &before, &id, &objects, Refusal::Tampered);

    let mut swapped = lab.inventory.clone();
    let (x, y) = (
        swapped.files[0].arrival.clone(),
        swapped.files[1].arrival.clone(),
    );
    swapped.files[0].arrival = y;
    swapped.files[1].arrival = x;
    let (id, objects) = with_inventory(&lab.objects, &swapped);
    expect_refused(root, &before, &id, &objects, Refusal::Tampered);

    let mut undeclared = lab.inventory.clone();
    undeclared.requires_events.pop();
    let (id, objects) = with_inventory(&lab.objects, &undeclared);
    expect_refused(root, &before, &id, &objects, Refusal::Tampered);

    let mut elsewhere = lab.inventory.clone();
    elsewhere.scope = crate::mount::pool_sync::scope("another-pool").unwrap();
    let (id, objects) = with_inventory(&lab.objects, &elsewhere);
    expect_refused(root, &before, &id, &objects, Refusal::Foreign);

    let mut oversized = lab.objects.clone();
    oversized.push(Object {
        kind: Kind::Folder,
        id: "f".repeat(64),
        bytes: vec![b' '; RECORD_BYTES_MAX + 1],
    });
    expect_refused(root, &before, &lab.id, &oversized, Refusal::Bounds);

    // An unnamed PC and the sender itself never apply it.
    let outsider = tempfile::tempdir().unwrap();
    receiver(outsider.path(), "outsider", &lab.before);
    let untouched = snapshot(outsider.path());
    assert!(matches!(
        receive(outsider.path(), POOL, &lab.id, &lab.objects).unwrap(),
        Verdict::Refused(Refusal::Foreign, _)
    ));
    assert_eq!(snapshot(outsider.path()), untouched);
    let own = snapshot(&lab.sender);
    assert!(matches!(
        receive(&lab.sender, POOL, &lab.id, &lab.objects).unwrap(),
        Verdict::Refused(Refusal::Foreign, _)
    ));
    assert_eq!(snapshot(&lab.sender), own);

    // The genuine batch still applies exactly once afterwards.
    applied(receive(root, POOL, &lab.id, &lab.objects).unwrap());
    assert_eq!(snapshot(root).0, before.0 + 1);
}

#[test]
fn bundle_lab_missing_dependency_is_held_not_guessed() {
    let lab = lab(&["src/a", "src/b"], &["src/empty"], "src", "dst", 1);
    let skipped = lab.inventory.files[0].source.clone();
    let dir = tempfile::tempdir().unwrap();
    let mut late = Namespace::create("late").unwrap();
    late.version = 6;
    late.ingest(
        lab.before
            .events
            .iter()
            .filter(|(id, _)| **id != skipped)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
    .unwrap();
    late.seed_folders().unwrap();
    late.folder_records.extend(
        lab.before
            .folder_records
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    late.save(dir.path()).unwrap();
    let mut inventory = lab.inventory.clone();
    inventory.receivers.push(late.device.clone());
    inventory.receivers.sort();
    let id = inventory.id().unwrap();
    let objects = inventory.delivery(&lab.after).unwrap();
    let before = snapshot(dir.path());
    assert_eq!(
        receive(dir.path(), POOL, &id, &objects).unwrap(),
        Verdict::Held(Hold::Dependencies {
            events: 1,
            folders: 0
        })
    );
    assert_eq!(snapshot(dir.path()), before);
    // The ordinary pull later delivers the dependency: the batch applies whole.
    let mut state = Namespace::load_existing(dir.path()).unwrap();
    state
        .ingest(BTreeMap::from([(
            skipped.clone(),
            lab.before.events[&skipped].clone(),
        )]))
        .unwrap();
    state.save(dir.path()).unwrap();
    applied(receive(dir.path(), POOL, &id, &objects).unwrap());
}

#[test]
fn bundle_lab_receiver_local_changes_block_the_transition_as_conflict() {
    let lab = lab(&["src/a", "src/b"], &[], "src", "dst", 2);
    // A file this PC created at a destination name before the batch arrived.
    let (root, device) = &lab.receivers[0];
    let mut state = Namespace::load_existing(root).unwrap();
    let mut local = event("dst/a", b"receiver-local");
    local.device = device.clone();
    local.worker = "pc0".into();
    state
        .ingest(BTreeMap::from([(local.id().unwrap(), local)]))
        .unwrap();
    state.save(root).unwrap();
    drop(state);
    let before = snapshot(root);
    match receive(root, POOL, &lab.id, &lab.objects).unwrap() {
        Verdict::Conflict(why) => assert!(!why.is_empty()),
        other => panic!("expected Conflict, got {other:?}"),
    }
    assert_eq!(snapshot(root), before);
    // A folder this PC created inside the source concurrently.
    let (root, _) = &lab.receivers[1];
    let mut state = Namespace::load_existing(root).unwrap();
    state.add_folder("src/local").unwrap();
    state.save(root).unwrap();
    drop(state);
    let before = snapshot(root);
    match receive(root, POOL, &lab.id, &lab.objects).unwrap() {
        Verdict::Conflict(why) => assert!(!why.is_empty()),
        other => panic!("expected Conflict, got {other:?}"),
    }
    assert_eq!(snapshot(root), before);
}

#[test]
fn bundle_lab_sender_separates_not_seen_local_publication_and_per_pc_receipts() {
    let lab = lab(&["src/a", "src/b"], &["src/empty"], "src", "dst", 2);
    let ledger_dir = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::start(ledger_dir.path(), &lab.inventory).unwrap();
    let (b_root, b) = &lab.receivers[0];
    let (c_root, c) = &lab.receivers[1];
    let status = ledger.status(&lab.after);
    assert_eq!(
        status.local,
        Local::Unpublished {
            files: 4,
            folders: lab.inventory.folders.len()
        }
    );
    assert!(status.receivers.values().all(|r| *r == Remote::NotSeen));
    // The sender's own publisher acknowledging everything is not receiver evidence.
    let mut published = Namespace::load_existing(&lab.sender).unwrap();
    for f in &lab.inventory.files {
        published.published.insert(f.departure.clone());
        published.published.insert(f.arrival.clone());
    }
    for m in &lab.inventory.folders {
        published.folders_published.insert(m.id.clone());
    }
    published.save(&lab.sender).unwrap();
    let sender_state = Namespace::load_existing(&lab.sender).unwrap();
    let status = ledger.status(&sender_state);
    assert_eq!(status.local, Local::Published);
    assert_eq!(status.receivers[b], Remote::NotSeen);

    let receipt = applied(receive(b_root, POOL, &lab.id, &lab.objects).unwrap());
    let (_, bytes) = receipt.encode().unwrap();
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(
        !text.contains("src") && !text.contains("dst") && !text.contains("\"test\""),
        "a receipt carries ids and digests only: {text}"
    );
    assert_eq!(ledger.accept(&bytes).unwrap(), Accepted::Recorded);
    assert_eq!(ledger.accept(&bytes).unwrap(), Accepted::Unchanged);
    let status = ledger.status(&sender_state);
    assert_eq!(
        status.receivers[b],
        Remote::Durable {
            generation: receipt.receiver_generation
        }
    );
    assert_eq!(status.receivers[c], Remote::NotSeen);

    let unnamed = "e".repeat(64);
    let elsewhere = crate::mount::pool_sync::scope("another-pool").unwrap();
    for (bytes, want) in [
        (
            forge(&receipt, |r| r.receiver_device = unnamed.clone()),
            ReceiptRefusal::Foreign,
        ),
        (
            forge(&receipt, |r| r.scope = elsewhere.clone()),
            ReceiptRefusal::Foreign,
        ),
        (
            forge(&receipt, |r| r.expectation = "0".repeat(64)),
            ReceiptRefusal::Wrong,
        ),
        (
            forge(&receipt, |r| r.inventory = "1".repeat(64)),
            ReceiptRefusal::Wrong,
        ),
        (
            forge(&receipt, |r| r.file_bodies_verified = true),
            ReceiptRefusal::Overclaim,
        ),
        (
            forge(&receipt, |r| r.receiver_generation -= 1),
            ReceiptRefusal::Stale,
        ),
        (
            serde_json::to_vec_pretty(&receipt).unwrap(),
            ReceiptRefusal::Corrupt,
        ),
        (vec![b'x'; RECORD_BYTES_MAX + 1], ReceiptRefusal::Bounds),
    ] {
        assert_eq!(ledger.accept(&bytes).unwrap(), Accepted::Refused(want));
    }
    let c_receipt = applied(receive(c_root, POOL, &lab.id, &lab.objects).unwrap());
    assert_eq!(
        ledger.accept(&c_receipt.encode().unwrap().1).unwrap(),
        Accepted::Recorded
    );

    // A second operation turns the first into history.
    let (before2, after2) = grouped_move(&lab.sender, "dst", "final");
    let second = Inventory::from_saved(
        &before2,
        &after2,
        POOL,
        "dst",
        "final",
        &[b.clone(), c.clone()],
    )
    .unwrap();
    let second_id = second.id().unwrap();
    let mut ledger = Ledger::start(ledger_dir.path(), &second).unwrap();
    assert_eq!(
        ledger.accept(&bytes).unwrap(),
        Accepted::Refused(ReceiptRefusal::Stale)
    );
    assert!(ledger
        .status(&after2)
        .receivers
        .values()
        .all(|r| *r == Remote::NotSeen));
    let objects2 = second.delivery(&after2).unwrap();
    let r2 = applied(receive(b_root, POOL, &second_id, &objects2).unwrap());
    assert_eq!(
        ledger.accept(&r2.encode().unwrap().1).unwrap(),
        Accepted::Recorded
    );
    // A replay of the first operation on B is stale there too.
    let generation = snapshot(b_root).0;
    assert!(matches!(
        receive(b_root, POOL, &lab.id, &lab.objects).unwrap(),
        Verdict::Refused(Refusal::Stale, _)
    ));
    assert_eq!(snapshot(b_root).0, generation);
    assert!(Ledger::start(ledger_dir.path(), &lab.inventory).is_err());
}

/// The real Explorer move writes v4 only when its per-pool rollout flag is
/// set for this process. This test only reads that flag; it never sets it.
#[test]
fn bundle_lab_real_explorer_move_is_bundled_only_as_a_v4_group() {
    let root = tempfile::tempdir().unwrap();
    let drive = Arc::new(crate::mount::history_bridge::testing::v6_drive(
        root.path(),
        files(&["src/a"], 0),
    ));
    let core = crate::mount::fs_core::FsCore::new(drive.clone()).unwrap();
    core.mkdir("src/empty").unwrap();
    let before = Namespace::load_existing(root.path()).unwrap();
    let generation = drive.state.lock().unwrap().generation;
    core.explorer_move(generation, "src", "dst", &AtomicBool::new(false))
        .unwrap();
    let after = Namespace::load_existing(root.path()).unwrap();
    let grouped = std::env::var("RPOOL_MOVE_LINEAGE_POOL").ok().as_deref() == Some(POOL);
    let result = Inventory::from_saved(&before, &after, POOL, "src", "dst", &["e".repeat(64)]);
    assert_eq!(result.is_ok(), grouped, "{:?}", result.as_ref().err());
    if let Err(error) = result {
        assert!(
            format!("{error:#}").contains("legacy untagged"),
            "{error:#}"
        );
    }
}
