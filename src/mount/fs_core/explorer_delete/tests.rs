use super::*;
use crate::mount::{
    crash,
    fs_core::Access,
    history_bridge::testing::{commit_pending_deletions, v6_drive},
    shared_model::{Event, MoveTag, MOVE_EVENT_VERSION},
    virtual_tests::content,
};

type Selection = Vec<(String, String)>;

fn event(path: &str, parents: Vec<String>, bytes: &[u8]) -> Event {
    Event {
        version: 1,
        moved: None,
        device: "peer".into(),
        worker: "peer".into(),
        path: path.into(),
        parents,
        content: Some(content(bytes)),
    }
}

fn fixture(prefix: &str, count: usize) -> (tempfile::TempDir, FsCore, Selection) {
    let root = tempfile::tempdir().unwrap();
    let mut files = Vec::new();
    let mut events = BTreeMap::new();
    for i in 0..count {
        let path = format!("{prefix}file-{i:02}");
        let e = event(&path, vec![], b"");
        let id = e.id().unwrap();
        files.push((path, id.clone()));
        events.insert(id, e);
    }
    let drive = v6_drive(root.path(), events);
    {
        let mut state = drive.state.lock().unwrap();
        state.seed_folders().unwrap();
        state.save(root.path()).unwrap();
    }
    (root, FsCore::new(Arc::new(drive)).unwrap(), files)
}

fn ingest(core: &FsCore, e: Event) -> String {
    let id = e.id().unwrap();
    let mut state = core.drive.state.lock().unwrap();
    state.ingest([(id.clone(), e)].into()).unwrap();
    state.published.insert(id.clone());
    state.save(&core.drive.root).unwrap();
    id
}

fn generation(core: &FsCore) -> u64 {
    core.drive.state.lock().unwrap().generation
}

fn refused(core: &FsCore, files: &[(String, String)]) {
    let snapshot = || serde_json::to_vec(&*core.drive.state.lock().unwrap()).unwrap();
    let before = snapshot();
    let wake = core.drive.upload.generation();
    let stop = AtomicBool::new(false);
    assert!(core
        .explorer_delete_batch(generation(core), files, &stop)
        .is_err());
    assert!(!stop.load(Ordering::Acquire));
    assert_eq!(snapshot(), before);
    assert_eq!(core.drive.upload.generation(), wake);
    assert_eq!(
        Namespace::load_existing(&core.drive.root)
            .unwrap()
            .generation,
        generation(core)
    );
}

#[test]
fn explorer_delete_batch_one_save_keeps_empty_implicit_ancestors_and_exact_parents() {
    let (root, core, files) = fixture("reports/2026/", 2);
    let path = &files[0].0;
    let reader = core.open(path, Access::Read, false, false).unwrap();
    core.read_at(reader, 0, 1).unwrap();
    core.release(reader).unwrap();
    let file = core.ids.lock().unwrap().get(path).unwrap();
    assert!(core.observed.lock().unwrap().contains_key(&file));
    assert!(core.drive.pins.lock().unwrap().contains_key(path));
    let before = generation(&core);
    let wake = core.drive.upload.generation();
    core.explorer_delete_batch(before, &files, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(generation(&core), before + 1);
    assert_eq!(core.drive.upload.generation(), wake + 1);
    assert!(core.ids.lock().unwrap().get(path).is_none());
    assert!(!core.observed.lock().unwrap().contains_key(&file));
    assert!(!core.drive.pins.lock().unwrap().contains_key(path));
    assert!(core.readdir("reports/2026").unwrap().is_empty());
    let saved = Namespace::load_existing(root.path()).unwrap();
    assert_eq!(saved.generation, before + 1);
    assert!(visible_files(&saved).unwrap().is_empty());
    assert!(saved.directories.contains("reports"));
    assert!(saved.directories.contains("reports/2026"));
    assert_eq!(saved.pending.len(), 2);
    assert_eq!(saved.events.len(), 2);
    assert!(saved.committed_intents.is_empty());
    assert_eq!(saved.bases[path], [files[0].1.clone()]);
    for (intent, (name, id)) in saved.pending.iter().zip(&files) {
        assert_eq!(&intent.path, name);
        assert_eq!(&intent.event_path, name);
        assert_eq!(intent.parents.as_slice(), std::slice::from_ref(id));
        assert!(intent.depends_on.is_none() && intent.spool.is_none());
        assert!(saved.events[id].content.is_some() && saved.published.contains(id));
    }
    refused(&core, &files);
}

#[test]
fn explorer_delete_batch_64_preserves_every_survivor_and_rejects_65() {
    let (root, core, files) = fixture("", 65);
    refused(&core, &files);
    core.mkdir("keep/empty").unwrap();
    let before = generation(&core);
    let survivor = &files[64];
    core.explorer_delete_batch(before, &files[..64], &AtomicBool::new(false))
        .unwrap();
    let saved = Namespace::load_existing(root.path()).unwrap();
    assert_eq!(saved.generation, before + 1);
    assert_eq!(saved.pending.len(), 64);
    assert_eq!(saved.events.len(), 65);
    assert_eq!(
        visible_files(&saved).unwrap(),
        BTreeMap::from([survivor.clone()])
    );
    assert!(saved.directories.contains("keep/empty"));
    assert_eq!(core.lookup(&survivor.0).unwrap().tag, survivor.1);
}

#[test]
fn explorer_delete_batch_keeps_nonempty_parent_implicit_and_unrelated_queue_intact() {
    let (root, core, files) = fixture("docs/", 3);
    let other = ingest(&core, event("other", vec![], b""));
    let mut pending = VirtualDrive::draft_intent("other").unwrap();
    pending.parents.push(other);
    core.drive
        .record_deletion("other", pending.clone())
        .unwrap();
    let before = generation(&core);
    core.explorer_delete_batch(before, &files[..2], &AtomicBool::new(false))
        .unwrap();
    let saved = Namespace::load_existing(root.path()).unwrap();
    assert_eq!(saved.generation, before + 1);
    assert_eq!(saved.pending.len(), 3);
    assert_eq!(saved.pending[0], pending);
    assert!(saved.folder_records.is_empty());
    assert!(core.lookup("docs").unwrap().directory);
    assert_eq!(
        visible_files(&saved).unwrap(),
        BTreeMap::from([files[2].clone()])
    );
}

#[test]
fn explorer_delete_batch_invalid_or_unconfirmed_selections_never_save_a_prefix() {
    let (_root, core, files) = fixture("docs/", 2);
    let (a, b) = (&files[0], &files[1]);
    refused(&core, &[]);
    refused(&core, &files[..1]);
    refused(&core, &[b.clone(), a.clone()]);
    refused(&core, &[a.clone(), a.clone()]);
    refused(&core, &[a.clone(), (b.0.clone(), a.1.clone())]);
    for bad in [
        "docs/x/..",
        "docs/x\\bad",
        "docs/x.",
        "docs/NUL",
        "/absolute",
        "docs/file-00",
        "docs/FILE-00",
    ] {
        assert!(check_selection(&[a.clone(), (bad.into(), b.1.clone())]).is_err());
    }
    let long = format!("docs/{}x", "nested/".repeat(600));
    assert!(check_selection(&[a.clone(), (long, b.1.clone())]).is_err());
    for bad in [
        "a".repeat(63),
        "F".repeat(64),
        "z".repeat(64),
        "0".repeat(64),
    ] {
        refused(&core, &[a.clone(), (b.0.clone(), bad)]);
    }
    let elsewhere = ingest(&core, event("elsewhere/x", vec![], b""));
    refused(&core, &[a.clone(), ("elsewhere/x".into(), elsewhere)]);
    core.mkdir("docs/z").unwrap();
    refused(&core, &[a.clone(), ("docs/z".into(), b.1.clone())]);
    let now = generation(&core);
    assert!(core
        .explorer_delete_batch(now - 1, &files, &AtomicBool::new(false))
        .is_err());
    assert!(core
        .explorer_delete_batch(now, &files, &AtomicBool::new(true))
        .is_err());
    assert_eq!(generation(&core), now);
    core.drive.state.lock().unwrap().published.remove(&b.1);
    refused(&core, &files);
    core.drive
        .state
        .lock()
        .unwrap()
        .published
        .insert(b.1.clone());
    core.drive.state.lock().unwrap().version = 3;
    refused(&core, &files);
    let mut drive = Arc::into_inner(core.drive).unwrap();
    drive.state.lock().unwrap().version = 6;
    drive.pool_sync_roots.clear();
    let local = FsCore::new(Arc::new(drive)).unwrap();
    refused(&local, &files);
}

#[test]
fn explorer_delete_batch_rejects_changed_heads_stale_bases_and_reused_identity() {
    let (_root, core, mut files) = fixture("docs/", 2);
    let (path, prior) = files[1].clone();
    let current = ingest(&core, event(&path, vec![prior.clone()], b"later"));
    refused(&core, &files); // Even with an updated generation, the supplied ID is stale.
    files[1].1 = current;
    let file = core.ids.lock().unwrap().id(&path);
    core.observed
        .lock()
        .unwrap()
        .insert(file, Ancestry::Parents(vec![files[0].1.clone()]));
    refused(&core, &files);
    core.observed.lock().unwrap().remove(&file);
    core.drive.observe_read(&path, &prior).unwrap();
    refused(&core, &files);
}

#[test]
fn explorer_delete_batch_rejects_open_unsealed_and_sealed_pending_files() {
    let (_root, core, files) = fixture("", 2);
    let path = &files[1].0;
    let reader = core.open(path, Access::Read, false, false).unwrap();
    refused(&core, &files);
    core.release(reader).unwrap();
    let writer = core
        .open(
            "alias",
            Access::Write {
                truncate: true,
                append: false,
            },
            true,
            true,
        )
        .unwrap();
    let file = core.ids.lock().unwrap().get("alias").unwrap();
    let slot = core.slot(file).unwrap();
    slot.lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .intent
        .event_path
        .clone_from(path);
    refused(&core, &files);
    slot.lock().unwrap().as_mut().unwrap().intent.event_path = "alias".into();
    core.release(writer).unwrap();
    let writer = core
        .open(
            path,
            Access::Write {
                truncate: true,
                append: false,
            },
            false,
            false,
        )
        .unwrap();
    core.write_at(writer, 0, b"pending").unwrap();
    core.release(writer).unwrap();
    assert!(core
        .drive
        .state
        .lock()
        .unwrap()
        .pending
        .iter()
        .any(|i| &i.path == path && i.spool.is_some()));
    refused(&core, &files);
}

#[test]
fn explorer_delete_batch_refuses_conflict_alias_incomplete_move_and_hidden_folder() {
    let (_root, core, files) = fixture("", 2);
    let (path, id) = &files[1];
    ingest(&core, event(path, vec![], b"concurrent"));
    let view = visible_files(&core.drive.state.lock().unwrap()).unwrap();
    let alias = view.iter().find(|(_, value)| *value == id).unwrap().0;
    assert_ne!(alias, path);
    refused(&core, &[files[0].clone(), (alias.clone(), id.clone())]);

    let (_root, core, files) = fixture("", 2);
    let (path, id) = &files[1];
    let mut departure = event(path, vec![id.clone()], b"");
    departure.version = MOVE_EVENT_VERSION;
    departure.content = None;
    departure.moved = Some(MoveTag {
        operation: "c".repeat(64),
        members: 1,
        source: id.clone(),
        from: path.clone(),
        to: "new".into(),
    });
    ingest(&core, departure);
    assert_eq!(core.lookup(path).unwrap().tag, *id);
    refused(&core, &files);

    let (_root, core, files) = fixture("docs/", 2);
    core.drive.create_directory("docs/file-01/hidden").unwrap();
    assert!(core.lookup("docs/file-01/hidden").is_err());
    refused(&core, &files);
}

#[test]
fn explorer_delete_batch_peer_edit_racing_upload_survives_and_conflicts() {
    let (root, core, files) = fixture("docs/", 2);
    core.explorer_delete_batch(generation(&core), &files, &AtomicBool::new(false))
        .unwrap();
    let (path, parent) = &files[0];
    let late = ingest(&core, event(path, vec![parent.clone()], b"late peer edit"));
    assert_eq!(core.lookup(path).unwrap().tag, late);
    commit_pending_deletions(&core.drive);
    let saved = Namespace::load_existing(root.path()).unwrap();
    assert!(saved.pending.is_empty());
    assert!(visible_files(&saved)
        .unwrap()
        .values()
        .any(|id| id == &late));
    let projection = saved.full_projection().unwrap();
    assert_eq!(projection.conflicts.len(), 1);
    assert_eq!(&projection.conflicts[0].path, path);
    for (name, id) in files {
        assert!(saved.events.values().any(|e| e.path == name
            && e.content.is_none()
            && e.parents.as_slice() == std::slice::from_ref(&id)));
    }
}

#[test]
fn explorer_delete_batch_failure_reopens_as_all_or_none_and_fences_uncertain_saves() {
    for (point, persisted, fenced) in [
        ("delete.before_namespace_save", 0, false),
        ("namespace.journal_torn", 0, true),
        ("namespace.after_journal_append", 2, true),
    ] {
        let (root, core, files) = fixture("", 2);
        // A no-op save forces a full checkpoint with room for this delta.
        core.drive.state.lock().unwrap().save(root.path()).unwrap();
        let before = generation(&core);
        let wake = core.drive.upload.generation();
        let stop = AtomicBool::new(false);
        crash::arm(point);
        let result = core.explorer_delete_batch(before, &files, &stop);
        assert!(
            crash::disarm().is_none(),
            "failure point not reached: {point}"
        );
        assert!(result.is_err());
        assert_eq!(stop.load(Ordering::Acquire), fenced);
        assert_eq!(core.drive.upload.generation(), wake);
        assert_eq!(generation(&core), before);
        assert!(core.drive.state.lock().unwrap().pending.is_empty());
        if fenced {
            assert!(core.drive.create_directory("must-not-save").is_err());
        }
        drop(core);
        let saved = Namespace::load_existing(root.path()).unwrap();
        assert_eq!(saved.pending.len(), persisted);
        assert_eq!(saved.generation, before + u64::from(persisted != 0));
        assert_eq!(visible_files(&saved).unwrap().len(), 2 - persisted);
    }
}
