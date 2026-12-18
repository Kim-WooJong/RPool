//! Compare foreground decisions to the original general placement, not just
//! to names inferred from intent.path. All events and intents are synthetic.
use super::*;
use crate::mount::namespace::bench_tests::{event, intent, synthetic};
use crate::mount::namespace::FolderEvidence;

fn compare(ns: &Namespace) -> bool {
    let base = ns.projected().unwrap();
    let general = crate::mount::path_projection::pending(ns, &base).unwrap();
    let observed = ns.overlay(&base).unwrap();
    assert_eq!(observed.displayed, general);
    let live = ns.paths_with(&base, &general);
    let names = live.iter().map(String::as_str).collect();
    assert_eq!(
        ns.validate_display(&base, &observed).is_ok(),
        validation::check_paths(&names, &ns.directories).is_ok()
    );
    if observed.direct {
        assert_eq!(
            *ns.directories,
            crate::mount::folders::projected(&ns.folder_records, &live)
        );
    }
    observed.direct
}

#[test]
fn multiple_creates_and_exact_delete_reuse_only_unchanged_keys() {
    let mut ns = synthetic(12);
    ns.folders_version = 1;
    ns.add_folder("docs").unwrap();
    let mut remove = intent("d0/file-0.bin", "erase", false);
    remove.parents = ns.heads_at(&remove.path).unwrap();
    ns.pending.push(remove);
    ns.pending.push(intent("docs/new.txt", "write", true));
    ns.pending.push(intent("d0/다음.txt", "write2", true));
    assert!(compare(&ns));
    assert!(ns.validate().is_ok());
    assert!(ns.empty_parents("d0/file-0.bin").unwrap().is_empty());
    let evidence = FolderEvidence::observe(&ns, "docs").unwrap();
    assert!(ns
        .simple_copy_target(&evidence, "docs", "docs/next.txt")
        .unwrap());
    assert!(!ns
        .simple_copy_target(&FolderEvidence::Root, "", "DOCS")
        .unwrap());
    let mut changed = ns.clone();
    changed.folders_published.insert("0".repeat(64));
    assert!(changed.validate().is_err());
    let mut changed = ns.clone();
    changed.folder_records.values_mut().next().unwrap().path = "renamed".into();
    assert!(changed.validate().is_err());
    ns.validate().unwrap();
}

#[test]
fn last_child_and_replaced_revision_follow_exact_observation() {
    let mut ns = synthetic(1);
    let name = "d0/file-0.bin";
    let mut remove = intent(name, "remove", false);
    remove.parents = ns.heads_at(name).unwrap();
    ns.pending.push(remove.clone());
    assert!(compare(&ns));
    assert_eq!(ns.empty_parents(name).unwrap(), vec!["d0"]);
    let peer = event(name, remove.parents, "new-peer");
    let id = peer.id().unwrap();
    ns.events.insert(id.clone(), peer);
    assert_eq!(ns.heads_at(name).unwrap(), vec![id]);
    assert!(!compare(&ns));
    assert!(ns.visible_file_paths().unwrap().contains(name));
    assert!(ns.empty_parents(name).unwrap().is_empty());
}

#[test]
fn aliases_and_hidden_folders_use_general_placement() {
    let mut ns = synthetic(1);
    ns.pending.push(intent("D0/new", "fold", true));
    assert!(!compare(&ns));
    let mut ns = synthetic(0);
    let first = intent("p/x", "first", true);
    let mut deleted = intent("p/x", "later", false);
    deleted.depends_on = Some(first.id.clone());
    ns.pending.extend([first, deleted]);
    assert!(compare(&ns)); // exact create -> local delete, no peer or alias
    assert_eq!(ns.empty_parents("p/x").unwrap(), vec!["p"]);
    let mut ns = synthetic(1);
    ns.folders_version = 1;
    ns.add_folder("d0/file-0.bin").unwrap();
    let mut remove = intent("d0/file-0.bin", "reveal", false);
    remove.parents = ns.heads_at(&remove.path).unwrap();
    ns.pending.push(remove);
    assert!(!compare(&ns));
    ns.refresh_directories().unwrap();
    assert!(ns.directories.contains("d0/file-0.bin"));
    assert!(!compare(&ns));
    ns.validate().unwrap();
}

#[test]
fn fresh_deletions_match_the_general_overlay_until_a_peer_claims_the_name() {
    let mut ns = synthetic(3);
    ns.folders_version = 1;
    ns.add_folder("docs").unwrap();
    for i in 0..5 {
        let path = format!("docs/{i}");
        let create = intent(&path, &format!("new-{i}"), true);
        ns.pending.push(create);
    }
    for i in [3, 0, 2, 4, 1] {
        let mut del = intent(&format!("docs/{i}"), &format!("del-{i}"), false);
        del.depends_on = Some(ns.pending[i].id.clone());
        ns.pending.push(del);
        assert!(compare(&ns));
        ns.validate().unwrap();
    }
    assert_eq!(ns.visible_file_paths().unwrap().len(), 3);
    let before = ns.clone();
    for peer_path in ["docs/0", "docs/1", "DOCS/0", "docs/0/nested"] {
        let mut peer = before.clone();
        let revision = event(peer_path, vec![], "external");
        peer.events.insert(revision.id().unwrap(), revision);
        assert!(!compare(&peer));
        let visible = peer.visible_file_paths().unwrap();
        assert!(visible.contains(peer_path));
        assert_eq!(visible.len(), 4);
    }
}

#[test]
fn ambiguous_or_changed_dependencies_cannot_consume_a_fresh_slot() {
    let mut ns = synthetic(0);
    let create = intent("x", "new", true);
    let mut delete = intent("x", "del", false);
    delete.depends_on = Some(create.id.clone());
    ns.pending.extend([create.clone(), delete.clone()]);
    assert!(compare(&ns));
    for i in 0..10 {
        let mut changed = ns.clone();
        match i {
            0 => changed.pending[1].depends_on = None,
            1 => changed.pending[1].path = "other".into(),
            2 => changed.pending[1].parents.push("0".repeat(64)),
            3 => changed.pending[1].spool = Some(delete.id.clone()),
            4 => changed.pending[1].depends_on = Some("0".repeat(64)),
            5 => changed.pending.push(intent("x", "newer", true)),
            6 => changed.pending.push(delete.clone()),
            7 => changed.pending.push(intent("X/nested", "collision", true)),
            8 => {
                changed
                    .committed_intents
                    .insert(create.id.clone(), "0".repeat(64));
            }
            _ => {
                let mut again = intent("x", "again", false);
                again.depends_on = Some(create.id.clone());
                changed.pending.push(again);
            }
        }
        assert!(
            changed
                .direct_slots(&changed.projected().unwrap())
                .is_none(),
            "case {i}"
        );
    }
}

#[test]
fn unicode_collisions_and_same_name_recreation_keep_tombstones() {
    let mut ns = synthetic(0);
    ns.pending.push(intent("İmage", "one", true));
    ns.pending.push(intent("i\u{307}mage", "two", true));
    assert!(!compare(&ns));
    let mut ns = synthetic(1);
    let path = "d0/file-0.bin";
    let mut tombstone = event(path, ns.heads_at(path).unwrap(), "tombstone");
    tombstone.content = None;
    let id = tombstone.id().unwrap();
    ns.events.insert(id.clone(), tombstone);
    assert_eq!(ns.heads_at(path).unwrap(), vec![id.clone()]);
    let mut recreate = intent(path, "again", true);
    recreate.parents.push(id);
    ns.pending.push(recreate);
    assert!(!compare(&ns));
    ns.validate().unwrap();
}
