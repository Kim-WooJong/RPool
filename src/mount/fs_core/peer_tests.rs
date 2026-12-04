//! Pool-sync (v6) traces: peers' revisions arrive as namespace events while
//! files are open. Handles never mix revisions, edits descend from the bytes
//! they were built on, and concurrent edits become preserved conflicts.
//! Peer contents are empty so they read without rclone; own revisions stay
//! readable from the spool.
use super::*;
use crate::mount::shared_model::Event;
use crate::mount::virtual_drive::{fixture, Revision, VirtualDrive};
use crate::mount::virtual_tests::content;
use crate::prelude::*;

const W: Access = Access::Write {
    truncate: false,
    append: false,
};
const TRUNC: Access = Access::Write {
    truncate: true,
    append: false,
};

#[test]
fn peer_move_late_writer_keeps_spool_across_structural_pull_and_reopen() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    let handle = core.open("docs", TRUNC, true, true).unwrap();
    core.write_at(handle, 0, b"first").unwrap();
    peer_edit(&core.drive, "docs/nested", vec![], false);
    assert!(core.lookup("docs").unwrap().directory);
    assert!(core
        .readdir("docs")
        .unwrap()
        .iter()
        .any(|(name, _)| name == "nested"));
    core.fsync(handle).unwrap();
    assert_eq!(read(&core, handle), b"first");
    core.write_at(handle, 5, b" second").unwrap();
    core.fsync(handle).unwrap();
    assert_eq!(read(&core, handle), b"first second");
    core.release(handle).unwrap();
    let files = core.drive.view().unwrap();
    assert!(files.contains_key("docs/nested"));
    let (alias, rev) = files
        .iter()
        .find(|(_, r)| matches!(r, Revision::Local { .. }))
        .unwrap();
    assert_ne!(alias, "docs");
    assert_eq!(core.drive.read(rev, 0, 128).unwrap(), b"first second");
    let durable = crate::mount::namespace::Namespace::load_existing(root.path()).unwrap();
    assert!(durable.pending.iter().all(|intent| intent.path == "docs"));
    let view = durable.projected().unwrap();
    assert!(durable.display_pending(&view).unwrap().contains_key(alias));
}

fn peer_core(root: &Path) -> FsCore {
    let mut drive = fixture(root);
    drive.pool_sync_roots = vec!["crypt:pool".into()];
    drive.state.lock().unwrap().version = 6;
    FsCore::new(Arc::new(drive)).unwrap()
}
fn put(core: &FsCore, path: &str, bytes: &[u8]) {
    let handle = core.open(path, TRUNC, true, false).unwrap();
    core.write_at(handle, 0, bytes).unwrap();
    core.release(handle).unwrap();
}
fn read(core: &FsCore, handle: HandleId) -> Vec<u8> {
    core.read_at(handle, 0, 1 << 20).unwrap()
}
/// Commits every pending intent, as `sync` does after uploading.
fn commit_all(drive: &VirtualDrive) -> Vec<String> {
    let pending = drive.state.lock().unwrap().pending.clone();
    let mut events = Vec::new();
    for intent in pending {
        let bytes = intent
            .spool
            .as_ref()
            .map(|_| fs::read(drive.spool_path(&intent)).unwrap());
        drive
            .commit_uploaded(&intent, bytes.as_deref().map(content))
            .unwrap();
        events.push(drive.state.lock().unwrap().committed_intents[&intent.id].clone());
    }
    events
}
/// A peer PC's edit of `path` (empty content) descending from `parents`.
fn peer_edit(drive: &VirtualDrive, path: &str, parents: Vec<String>, deleted: bool) -> String {
    let event = Event {
        moved: None,
        version: 1,
        device: "peer-device".into(),
        worker: "peer".into(),
        path: path.into(),
        parents,
        content: (!deleted).then(|| content(b"")),
    };
    let id = event.id().unwrap();
    drive.state.lock().unwrap().events.insert(id.clone(), event);
    id
}
fn last_pending(drive: &VirtualDrive) -> crate::mount::namespace::Intent {
    drive.state.lock().unwrap().pending.last().unwrap().clone()
}
fn visible(drive: &VirtualDrive, path: &str) -> Option<Revision> {
    drive.view().unwrap().get(path).cloned()
}

#[test]
fn reopening_a_file_this_workspace_wrote_never_trips_a_remount_fence() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    put(&core, "a", b"one");
    put(&core, "a", b"two");
    let reader = core.open("a", Access::Read, false, false).unwrap();
    assert_eq!(read(&core, reader), b"two");
    let writer = core.open("a", W, false, false).unwrap();
    core.write_at(writer, 3, b"!").unwrap();
    core.release(writer).unwrap();
    let again = core.open("a", Access::Read, false, false).unwrap();
    assert_eq!(read(&core, again), b"two!");
    assert_eq!(
        read(&core, reader),
        b"two",
        "the older snapshot is unchanged"
    );
}

#[test]
fn open_handles_keep_their_base_when_a_peer_revision_arrives() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    put(&core, "a", b"mine");
    let attached = core.open("a", W, false, false).unwrap();
    let snapshot = core.open("a", Access::Read, false, false).unwrap();
    let mine = commit_all(&core.drive)[0].clone();
    let peer = peer_edit(&core.drive, "a", vec![mine], false);
    assert_eq!(visible(&core.drive, "a").unwrap().id(), peer);
    assert_eq!(read(&core, attached), b"mine");
    assert_eq!(read(&core, snapshot), b"mine");
    assert_eq!(core.stat(attached).unwrap().size, 4);
    // A second attached open joins the shared base instead of the peer's.
    let joined = core.open("a", W, false, false).unwrap();
    assert_eq!(read(&core, joined), b"mine");
    for handle in [attached, snapshot, joined] {
        core.release(handle).unwrap();
    }
    // With every handle closed, new opens see the peer revision.
    let fresh = core.open("a", Access::Read, false, false).unwrap();
    assert_eq!(read(&core, fresh), b"");
    assert_eq!(core.lookup("a").unwrap().tag, peer);
}

#[test]
fn a_partial_edit_after_a_peer_edit_becomes_a_preserved_conflict() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    put(&core, "doc", b"shared text");
    let writer = core.open("doc", W, false, false).unwrap();
    let base = commit_all(&core.drive)[0].clone();
    let peer = peer_edit(&core.drive, "doc", vec![base.clone()], false);
    core.write_at(writer, 0, b"SHARED").unwrap();
    core.release(writer).unwrap();
    let ours = last_pending(&core.drive);
    assert_eq!(
        ours.parents,
        vec![base],
        "descends from the bytes it edited"
    );
    assert_eq!(ours.depends_on, None);
    commit_all(&core.drive);
    let view = core.drive.view().unwrap();
    // v6 keeps the common original at the path and names both edits.
    let copies: Vec<&String> = view.keys().filter(|p| p.starts_with("doc")).collect();
    assert_eq!(copies.len(), 3, "original plus both edits: {copies:?}");
    assert!(view.values().any(|r| r.id() == peer));
    assert!(
        view.values().any(|r| r.size() == 11),
        "our edit kept its bytes"
    );
}

#[test]
fn a_truncating_save_descends_from_what_was_read_or_else_from_the_visible_revision() {
    // Read, close, peer edit, then an O_TRUNC save: a sibling of the peer.
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    put(&core, "note", b"draft");
    let reader = core.open("note", Access::Read, false, false).unwrap();
    assert_eq!(read(&core, reader), b"draft");
    core.release(reader).unwrap();
    let base = commit_all(&core.drive)[0].clone();
    let peer = peer_edit(&core.drive, "note", vec![base.clone()], false);
    put(&core, "note", b"saved");
    assert_eq!(last_pending(&core.drive).parents, vec![base]);
    // A save without any read in this session follows the visible revision.
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    let origin = peer_edit(&core.drive, "fresh", vec![], false);
    let next = peer_edit(&core.drive, "fresh", vec![origin], false);
    put(&core, "fresh", b"new");
    assert_eq!(last_pending(&core.drive).parents, vec![next]);
    drop(peer);
}

#[test]
fn own_successive_saves_never_conflict_with_each_other() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    put(&core, "a", b"1");
    put(&core, "a", b"2");
    let first = core.drive.state.lock().unwrap().pending[0].id.clone();
    assert_eq!(last_pending(&core.drive).depends_on, Some(first));
    commit_all(&core.drive);
    put(&core, "a", b"3");
    let third = last_pending(&core.drive);
    assert_eq!(third.depends_on, None);
    assert_eq!(third.parents.len(), 1, "continues the committed save");
    commit_all(&core.drive);
    let view = core.drive.view().unwrap();
    assert_eq!(view.keys().collect::<Vec<_>>(), ["a"], "no self-conflict");
    assert_eq!(view["a"].size(), 1);
}

#[test]
fn deleting_after_a_peer_edit_keeps_the_peer_revision() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    put(&core, "a", b"old");
    let reader = core.open("a", Access::Read, false, false).unwrap();
    assert_eq!(read(&core, reader), b"old");
    core.release(reader).unwrap();
    let base = commit_all(&core.drive)[0].clone();
    let peer = peer_edit(&core.drive, "a", vec![base.clone()], false);
    core.delete("a").unwrap();
    assert_eq!(last_pending(&core.drive).parents, vec![base]);
    commit_all(&core.drive);
    let view = core.drive.view().unwrap();
    assert!(
        view.values().any(|r| r.id() == peer),
        "peer edit survives our delete"
    );
}

#[test]
fn a_peer_delete_while_open_does_not_lose_our_later_edit() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    put(&core, "a", b"kept");
    let writer = core.open("a", W, false, false).unwrap();
    let base = commit_all(&core.drive)[0].clone();
    peer_edit(&core.drive, "a", vec![base.clone()], true);
    core.write_at(writer, 4, b"+").unwrap();
    core.release(writer).unwrap();
    assert_eq!(last_pending(&core.drive).parents, vec![base]);
    commit_all(&core.drive);
    let view = core.drive.view().unwrap();
    assert!(
        view.values().any(|r| r.size() == 5),
        "our edit survives the peer delete: {:?}",
        view.keys()
    );
}

#[test]
fn rename_keeps_bytes_and_later_edits_continue_the_moved_file() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    put(&core, "from", b"data");
    let handle = core.open("from", W, false, false).unwrap();
    core.rename("from", "to").unwrap();
    assert_eq!(read(&core, handle), b"data");
    core.write_at(handle, 4, b"!").unwrap();
    core.release(handle).unwrap();
    let edit = last_pending(&core.drive);
    assert_eq!(edit.path, "to");
    assert!(edit.depends_on.is_some(), "continues the moved copy");
    let reader = core.open("to", Access::Read, false, false).unwrap();
    assert_eq!(read(&core, reader), b"data!");
}

#[test]
fn conflict_copies_are_listed_with_their_own_identities() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    let origin = peer_edit(&core.drive, "x", vec![], false);
    peer_edit(&core.drive, "x", vec![origin.clone()], false);
    let mut other = Event {
        moved: None,
        version: 1,
        device: "third".into(),
        worker: "third".into(),
        path: "x".into(),
        parents: vec![origin],
        content: Some(content(b"")),
    };
    other.worker = "third".into();
    let id = other.id().unwrap();
    core.drive.state.lock().unwrap().events.insert(id, other);
    let names: Vec<String> = core.readdir("").unwrap().into_iter().map(|e| e.0).collect();
    assert!(names.len() >= 2, "{names:?}");
    let ids: std::collections::BTreeSet<_> = names
        .iter()
        .map(|n| {
            let h = core.open(n, Access::Read, false, false).unwrap();
            let id = core.stat(h).unwrap().id;
            core.release(h).unwrap();
            id
        })
        .collect();
    assert_eq!(ids.len(), names.len());
}

#[test]
fn peer_move_reused_alias_opens_a_new_identity_without_capturing_the_old_writer() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    // The peer fixture has no backend. Start from a readable empty event
    // and put distinguishable bytes in the real, still-open spool.
    let old = peer_edit(&core.drive, "doc", vec![], false);
    peer_edit(&core.drive, "Doc", vec![], false);
    let (alias, _) = core
        .drive
        .view()
        .unwrap()
        .into_iter()
        .find(|(p, rev)| p != "doc" && rev.id() == old)
        .unwrap();
    let writer = core.open(&alias, W, false, false).unwrap();
    let old_id = core.stat(writer).unwrap().id;
    core.write_at(writer, 0, b"OLD").unwrap();
    let new = peer_edit(&core.drive, &alias, vec![], false);
    assert_eq!(core.lookup(&alias).unwrap().tag, new);
    let fresh = core.open(&alias, W, false, false).unwrap();
    assert_ne!(core.stat(fresh).unwrap().id, old_id);
    assert_eq!(read(&core, fresh), b"");
    assert_eq!(read(&core, writer), b"OLD");
    core.release(fresh).unwrap();
    core.release(writer).unwrap();
    let state = core.drive.state.lock().unwrap();
    assert!(state
        .pending
        .iter()
        .any(|i| i.event_path == "doc" && i.parents == [old.clone()]));
    drop(state);
    assert_eq!(core.drive.view().unwrap()[&alias].id(), new);
}

fn reused_alias_fixture(core: &FsCore) -> (String, String) {
    let old = peer_edit(&core.drive, "doc", vec![], false);
    peer_edit(&core.drive, "Doc", vec![], false);
    let alias = core
        .drive
        .view()
        .unwrap()
        .into_iter()
        .find(|(path, revision)| path != "doc" && revision.id() == old)
        .unwrap()
        .0;
    (alias, old)
}

fn reopen_peer_core(root: &Path) -> FsCore {
    let mut drive = crate::mount::virtual_drive::fixture_reopen(root);
    drive.pool_sync_roots = vec!["crypt:pool".into()];
    FsCore::new(Arc::new(drive)).unwrap()
}

#[test]
fn peer_move_rebound_alias_persists_only_its_current_readers_base() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    let (alias, _) = reused_alias_fixture(&core);
    let old = core.open(&alias, Access::Read, false, false).unwrap();
    let old_file = core.stat(old).unwrap().id;
    let new = peer_edit(&core.drive, &alias, vec![], false);
    let fresh = core.open(&alias, Access::Read, false, false).unwrap();
    assert_ne!(core.stat(fresh).unwrap().id, old_file);
    assert_eq!(read(&core, fresh), b"");
    assert_eq!(
        core.drive.state.lock().unwrap().bases[&alias],
        [new.clone()]
    );
    assert_eq!(read(&core, old), b"");
    assert_eq!(
        core.drive.state.lock().unwrap().bases[&alias],
        [new.clone()]
    );
    core.release(old).unwrap();
    core.release(fresh).unwrap();
    peer_edit(&core.drive, &alias, vec![new.clone()], false);
    core.drive.state.lock().unwrap().save(root.path()).unwrap();
    drop(core);
    let core = reopen_peer_core(root.path());
    put(&core, &alias, b"edited from the read revision");
    assert_eq!(last_pending(&core.drive).parents, [new]);
}

#[test]
fn peer_move_remount_truncating_a_reused_alias_targets_its_new_file() {
    let root = tempfile::tempdir().unwrap();
    let old_core = peer_core(root.path());
    let (alias, old) = reused_alias_fixture(&old_core);
    let reader = old_core.open(&alias, Access::Read, false, false).unwrap();
    assert_eq!(read(&old_core, reader), b"");
    old_core.release(reader).unwrap();
    let new = peer_edit(&old_core.drive, &alias, vec![], false);
    old_core
        .drive
        .state
        .lock()
        .unwrap()
        .save(root.path())
        .unwrap();
    drop(old_core);

    let core = reopen_peer_core(root.path());
    assert_eq!(core.lookup(&alias).unwrap().tag, new);
    assert_eq!(
        core.drive.state.lock().unwrap().bases[&alias],
        [old.clone()]
    );
    put(&core, &alias, b"new bytes");
    let write = last_pending(&core.drive);
    assert_eq!(write.event_path, alias);
    assert_eq!(write.parents, [new]);
    assert!(core
        .drive
        .view()
        .unwrap()
        .values()
        .any(|rev| rev.id() == old));
    assert_eq!(
        core.drive
            .read(&core.drive.view().unwrap()[&alias], 0, 64)
            .unwrap(),
        b"new bytes"
    );
}

#[test]
fn peer_move_remount_deleting_reused_alias_leaves_acknowledged_old_spool() {
    let root = tempfile::tempdir().unwrap();
    let old_core = peer_core(root.path());
    let (alias, _) = reused_alias_fixture(&old_core);
    put(&old_core, &alias, b"acknowledged old bytes");
    let old = last_pending(&old_core.drive);
    assert_eq!(old.event_path, "doc");
    let new = peer_edit(&old_core.drive, &alias, vec![], false);
    old_core
        .drive
        .state
        .lock()
        .unwrap()
        .save(root.path())
        .unwrap();
    drop(old_core);

    let core = reopen_peer_core(root.path());
    let reader = core.open(&alias, Access::Read, false, false).unwrap();
    core.release(reader).unwrap();
    core.delete(&alias).unwrap();
    let deletion = last_pending(&core.drive);
    assert!(deletion.spool.is_none());
    assert_eq!(deletion.event_path, alias);
    assert_eq!(deletion.parents, [new]);
    assert_eq!(deletion.depends_on, None);
    let view = core.drive.view().unwrap();
    assert!(!view.contains_key(&alias));
    let old_image = view.values().find(|rev| rev.id() == old.id).unwrap();
    assert_eq!(
        core.drive.read(old_image, 0, 64).unwrap(),
        b"acknowledged old bytes"
    );
}

#[test]
fn peer_move_rename_can_recreate_an_idle_retired_path() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    let old = peer_edit(&core.drive, "gone", vec![], false);
    let reader = core.open("gone", Access::Read, false, false).unwrap();
    assert_eq!(read(&core, reader), b"");
    core.release(reader).unwrap();
    let gone = peer_edit(&core.drive, "gone", vec![old], true);
    put(&core, "draft", b"replacement");
    core.rename("draft", "gone").unwrap();
    let current = core.drive.view().unwrap();
    assert_eq!(
        core.drive.read(&current["gone"], 0, 64).unwrap(),
        b"replacement"
    );
    assert_eq!(last_pending(&core.drive).path, "draft");
    assert!(core
        .drive
        .state
        .lock()
        .unwrap()
        .pending
        .iter()
        .any(|i| i.event_path == "gone" && i.parents == [gone.clone()]));
}

#[test]
fn peer_move_rename_seals_a_still_visible_open_writer_after_peer_unlink() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    let old = peer_edit(&core.drive, "a", vec![], false);
    let writer = core.open("a", W, false, false).unwrap();
    core.write_at(writer, 0, b"not yet sealed").unwrap();
    peer_edit(&core.drive, "a", vec![old], true);
    assert_eq!(core.lookup("a").unwrap().size, 14);
    core.rename("a", "renamed").unwrap();
    assert_eq!(read(&core, writer), b"not yet sealed");
    core.release(writer).unwrap();
    let new = core.open("renamed", Access::Read, false, false).unwrap();
    assert_eq!(read(&core, new), b"not yet sealed");
    assert!(matches!(core.lookup("a"), Err(FsError::NotFound)));
}

#[test]
fn peer_move_refuses_to_rename_a_peer_recreation_instead_of_the_sealed_writer() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    let old = peer_edit(&core.drive, "a", vec![], false);
    let writer = core.open("a", W, false, false).unwrap();
    core.write_at(writer, 0, b"original writer").unwrap();
    let deletion = peer_edit(&core.drive, "a", vec![old.clone()], true);
    let newest = peer_edit(&core.drive, "a", vec![deletion], false);
    assert!(matches!(core.rename("a", "wrong"), Err(FsError::Stale)));
    assert_eq!(core.lookup("a").unwrap().tag, newest);
    assert!(matches!(core.lookup("wrong"), Err(FsError::NotFound)));
    assert_eq!(read(&core, writer), b"original writer");
    core.release(writer).unwrap();
    let saved = last_pending(&core.drive);
    assert_eq!(saved.parents, [old]);
    assert!(core
        .drive
        .view()
        .unwrap()
        .values()
        .any(|rev| rev.id() == saved.id));
}

#[test]
fn peer_move_directory_settles_the_projected_tombstone_not_the_old_display_key() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    peer_edit(&core.drive, "src/leaf", vec![], false);
    let target = peer_edit(&core.drive, "dst/leaf", vec![], false);
    let revision = visible(&core.drive, "dst/leaf").unwrap();
    let deletion = core.drive.deletion_for("former-alias", &revision).unwrap();
    assert_eq!(deletion.parents, [target]);
    {
        let mut state = core.drive.state.lock().unwrap();
        state.pending.push(deletion.clone());
        state.save(root.path()).unwrap();
    }
    assert!(visible(&core.drive, "dst/leaf").is_none());
    core.rename("src", "dst").unwrap();
    let view = core.drive.view().unwrap();
    assert!(view.contains_key("dst/leaf"));
    assert!(!view.contains_key("src/leaf"));
    let state = core.drive.state.lock().unwrap();
    let settled = &state.committed_intents[&deletion.id];
    assert_eq!(
        state.events[view["dst/leaf"].id()].parents,
        [settled.clone()]
    );
}

#[test]
fn peer_move_directory_can_queue_behind_an_acknowledged_destination_write_and_delete() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    peer_edit(&core.drive, "src/leaf", vec![], false);
    put(&core, "dst/leaf", b"acknowledged before replacement");
    let old = last_pending(&core.drive);
    core.delete("dst/leaf").unwrap();
    let deletion = last_pending(&core.drive);
    assert_eq!(deletion.depends_on.as_deref(), Some(old.id.as_str()));
    core.rename("src", "dst").unwrap();
    let view = core.drive.view().unwrap();
    assert!(!view.contains_key("src/leaf"));
    let replacement = &view["dst/leaf"];
    assert!(matches!(replacement, Revision::Local { .. }));
    assert_eq!(replacement.size(), 0);
    {
        let state = core.drive.state.lock().unwrap();
        let new = state
            .pending
            .iter()
            .find(|i| i.id == replacement.id())
            .unwrap();
        assert_eq!(new.depends_on.as_deref(), Some(deletion.id.as_str()));
        assert_eq!(
            fs::read(core.drive.spool_path(&old)).unwrap(),
            b"acknowledged before replacement"
        );
    }
    commit_all(&core.drive);
    let view = core.drive.view().unwrap();
    assert!(!view.contains_key("src/leaf"));
    assert_eq!(view["dst/leaf"].size(), 0);
}

#[test]
fn peer_move_dav_fences_reused_bases_but_keeps_compatible_read_ancestry() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    let (alias, old) = reused_alias_fixture(&core);
    core.drive.observe_read(&alias, &old).unwrap();
    let new = peer_edit(&core.drive, &alias, vec![], false);
    let current = visible(&core.drive, &alias).unwrap();
    assert!(core.drive.begin_dav(&alias, Some(&current)).is_err());
    core.drive.observe_read(&alias, &new).unwrap();
    let new_head = peer_edit(&core.drive, &alias, vec![new.clone()], false);
    let current = visible(&core.drive, &alias).unwrap();
    assert_eq!(current.id(), new_head);
    let intent = core.drive.begin_dav(&alias, Some(&current)).unwrap();
    assert_eq!(intent.event_path, alias);
    assert_eq!(intent.parents, [new]);
    assert_eq!(intent.depends_on, None);
}

#[test]
fn peer_move_dav_accepts_a_local_snapshot_that_committed_before_put() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    let base = peer_edit(&core.drive, "doc", vec![], false);
    core.drive.observe_read("doc", &base).unwrap();
    put(&core, "doc", b"saved");
    let selected = visible(&core.drive, "doc").unwrap();
    assert!(matches!(selected, Revision::Local { .. }));
    let unread = core.drive.begin_dav("doc", Some(&selected)).unwrap();
    assert_eq!(unread.parents, [base.clone()]);
    assert_eq!(unread.depends_on, None);
    commit_all(&core.drive);
    let intent = core.drive.begin_dav("doc", Some(&selected)).unwrap();
    assert_eq!(intent.parents, [base]);
    assert_eq!(intent.depends_on, None);
}

#[test]
fn peer_move_deleting_a_pending_alias_keeps_the_logical_tombstone_valid() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    put(&core, "docs", b"held");
    peer_edit(&core.drive, "docs/nested", vec![], false);
    let (alias, old) = core
        .drive
        .view()
        .unwrap()
        .into_iter()
        .find(|(path, rev)| path != "docs" && matches!(rev, Revision::Local { .. }))
        .unwrap();
    core.delete(&alias).unwrap();
    assert!(!core.drive.view().unwrap().contains_key(&alias));
    assert_eq!(last_pending(&core.drive).event_path, "docs");
    assert_eq!(
        last_pending(&core.drive).depends_on.as_deref(),
        Some(old.id())
    );
    commit_all(&core.drive);
    assert!(core.drive.view().unwrap().contains_key("docs/nested"));
    assert!(core.drive.state.lock().unwrap().pending.is_empty());
}

#[test]
fn peer_move_pending_unlink_frees_the_old_implicit_directory_slot() {
    let root = tempfile::tempdir().unwrap();
    let core = peer_core(root.path());
    put(&core, "dir/leaf", b"old");
    commit_all(&core.drive);
    core.delete("dir/leaf").unwrap();
    core.rmdir("dir").unwrap();
    put(&core, "dir", b"new");
    let current = core.drive.view().unwrap();
    assert_eq!(core.drive.read(&current["dir"], 0, 64).unwrap(), b"new");
}
