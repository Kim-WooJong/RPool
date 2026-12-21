//! Two independent PCs over two local crypt replicas: following and fixed file
//! links against one published original. Drives are only opened to change or to
//! independently read the original; link calls run with no workspace open.
//! Run alone: cargo test --bin rpool collections::tests::file_links -- --ignored --test-threads=1
use super::*;
use crate::collections::links::{self, Command, Reply};

const MOVED: &str = "Docs/moved-report.txt";
const RENAMED: &str = "Papers/moved-report.txt";
const EDITED: &[u8] = b"edited classified bytes\n";
const WORK_LINK: &str = "Links/Work/report";
const WORK_MOVED: &str = "Links/Archive/work-report";
const FAMILY_LINK: &str = "Links/Family/report";
const FIXED_LINK: &str = "Links/Fixed/report";
const TEMP_LINK: &str = "Links/Temp/report";
const AGAIN_LINK: &str = "Links/Recreated/report";

fn settle() {
    // Event and listing times have one-second resolution.
    std::thread::sleep(std::time::Duration::from_millis(1100));
}

fn load_links(rclone: &str) -> links::View {
    match links::execute(rclone, POOL, Command::Load).unwrap() {
        Reply::View(view) => view,
        other => panic!("unexpected reply {other:?}"),
    }
}

/// One link command bound to the freshly loaded review stamp.
fn change(rclone: &str, make: impl FnOnce(String) -> Command) -> Result<links::View> {
    let stamp = load_links(rclone).stamp;
    match links::execute(rclone, POOL, make(stamp))? {
        Reply::View(view) => Ok(view),
        other => panic!("unexpected reply {other:?}"),
    }
}

fn resolve(rclone: &str, stamp: &str, id: &str) -> Result<(String, String)> {
    let command = Command::Resolve { stamp: stamp.into(), id: id.into() };
    match links::execute(rclone, POOL, command)? {
        Reply::Resolved { original, revision } => Ok((original, revision)),
        other => panic!("unexpected reply {other:?}"),
    }
}

type Shape = (Vec<String>, String, bool, bool, String, String, Option<String>);

/// Everything a reader sees, order independent; two PCs must agree exactly.
fn shape(view: &links::View) -> Vec<Shape> {
    assert_eq!(view.pending, 0);
    let mut rows: Vec<_> = view
        .items
        .iter()
        .map(|i| {
            assert!(!i.conflict, "{i:?}");
            (
                i.paths.clone(),
                i.id.clone(),
                i.follow,
                i.current,
                i.original.clone(),
                i.revision.clone(),
                i.file_id.clone(),
            )
        })
        .collect();
    rows.sort();
    rows
}

/// `who` is (alias, link id, follow). `at` is the resolved (original, revision)
/// of a current link; `None` means it must stay at its creation anchor
/// (ORIGINAL, `anchor_revision`). Returns the link's file_id.
fn check(
    view: &links::View,
    who: (&str, &str, bool),
    at: Option<(&str, &str)>,
    anchor_revision: &str,
) -> Option<String> {
    let (alias, id, follow) = who;
    assert_eq!(view.pending, 0);
    let found = view
        .items
        .iter()
        .find(|i| i.paths.len() == 1 && i.paths[0] == alias)
        .unwrap_or_else(|| panic!("{alias} missing: {view:?}"));
    assert_eq!(found.id, id, "{found:?}");
    assert_eq!(found.follow, follow, "{found:?}");
    assert!(!found.conflict, "{found:?}");
    let seen = (found.original.as_str(), found.revision.as_str());
    match at {
        Some(expected) => {
            assert!(found.current, "{found:?}");
            assert_eq!(seen, expected, "{found:?}");
        }
        None => {
            assert!(!found.current, "{found:?}");
            assert_eq!(seen, (ORIGINAL, anchor_revision), "{found:?}");
        }
    }
    if follow && found.current {
        assert!(found.file_id.is_some(), "{found:?}");
    }
    found.file_id.clone()
}

/// Independent workspace of one PC: the pool's own history shows these bytes
/// at `path` and none of the `absent` paths.
fn verify(pc: &Pc, rclone: &str, ws: &Path, worker: &str, path: &str, expected: (&str, &[u8]), absent: &[&str]) {
    pc.activate();
    let drive = open(rclone, ws, worker);
    assert_eq!(read(&drive, path), (expected.0.to_owned(), expected.1.to_vec()));
    for gone in absent {
        assert!(drive.view().unwrap().get(*gone).is_none(), "{gone} still visible");
    }
}

#[test]
#[ignore = "requires rclone; sets process environment"]
fn two_profiles_follow_moves_and_edits_but_not_recreation() {
    let rclone = rclone();
    let temp = tempfile::tempdir().unwrap();
    let temp = temp.path();
    let (pc_a, pc_b) = setup(temp, &rclone);
    let ws_a = temp.join("pc-a").join("workspace");
    let ws_b = temp.join("pc-b").join("workspace");

    // PC-A: one published original, no links yet.
    pc_a.activate();
    let rev0 = seed(&rclone, &ws_a);
    let published = replica_objects(temp);
    assert!(!published.is_empty());
    assert!(load_links(&rclone).items.is_empty());

    // Links need the exact published path and revision; refusals write nothing.
    let create = |alias: &str, original: &str, revision: &str, follow: bool| {
        change(&rclone, |stamp| Command::Create {
            stamp,
            alias: alias.into(),
            original: original.into(),
            revision: revision.into(),
            follow,
        })
    };
    assert!(create(WORK_LINK, ORIGINAL, &"0".repeat(64), true).is_err());
    assert!(create(WORK_LINK, "Docs/other.txt", &rev0, true).is_err());
    assert_eq!(replica_objects(temp), published, "refused create attempted a write");

    // One source, two following links and one fixed link.
    create(WORK_LINK, ORIGINAL, &rev0, true).unwrap();
    create(FAMILY_LINK, ORIGINAL, &rev0, true).unwrap();
    let view = create(FIXED_LINK, ORIGINAL, &rev0, false).unwrap();
    assert_eq!(view.items.len(), 3, "{view:?}");
    let id_of = |alias: &str| {
        view.items.iter().find(|i| i.paths == [alias]).unwrap_or_else(|| panic!("{alias} missing")).id.clone()
    };
    let (work, family, fixed) = (id_of(WORK_LINK), id_of(FAMILY_LINK), id_of(FIXED_LINK));
    assert_eq!(BTreeSet::from([&work, &family, &fixed]).len(), 3);
    let at0 = Some((ORIGINAL, rev0.as_str()));
    let work_file = check(&view, (WORK_LINK, &work, true), at0, &rev0).unwrap();
    let family_file = check(&view, (FAMILY_LINK, &family, true), at0, &rev0).unwrap();
    check(&view, (FIXED_LINK, &fixed, false), at0, &rev0);
    assert!(create(FAMILY_LINK, ORIGINAL, &rev0, true).is_err(), "duplicate alias");

    // Unlink safety: a temporary link goes away alone, once, and the original,
    // the other links and every stored original object are untouched.
    let temp_view = create(TEMP_LINK, ORIGINAL, &rev0, true).unwrap();
    let temp_id = temp_view.items.iter().find(|i| i.paths == [TEMP_LINK]).unwrap().id.clone();
    let after_unlink = change(&rclone, |stamp| Command::Unlink { stamp, id: temp_id.clone() }).unwrap();
    assert_eq!(after_unlink.items.len(), 3);
    assert!(after_unlink.items.iter().all(|i| i.id != temp_id));
    assert!(change(&rclone, |stamp| Command::Unlink { stamp, id: temp_id.clone() }).is_err());
    assert!(change(&rclone, |stamp| Command::Move { stamp, id: temp_id.clone(), alias: "Links/Gone/report".into() }).is_err());
    assert_objects_kept(temp, &published, "link create and unlink");
    let drive = open(&rclone, &ws_a, "PC-A");
    assert_eq!(read(&drive, ORIGINAL), (rev0.clone(), TEXT.as_bytes().to_vec()));
    assert_eq!(drive.view().unwrap().len(), 1, "links never enter the drive tree");
    drop(drive);
    let shape_a = shape(&load_links(&rclone));

    // PC-B: independent config and workspace sees the same links and bytes.
    pc_b.activate();
    assert_eq!(shape(&load_links(&rclone)), shape_a);
    verify(&pc_b, &rclone, &ws_b, "PC-B", ORIGINAL, (&rev0, TEXT.as_bytes()), &[]);

    // Link move from PC-B; stale review, colliding and nested targets refused.
    let stale = load_links(&rclone).stamp;
    let moved = change(&rclone, |stamp| Command::Move { stamp, id: work.clone(), alias: WORK_MOVED.into() }).unwrap();
    check(&moved, (WORK_MOVED, &work, true), at0, &rev0);
    check(&moved, (FAMILY_LINK, &family, true), at0, &rev0);
    let old_stamp = Command::Move { stamp: stale.clone(), id: family.clone(), alias: "Links/Family/other".into() };
    assert!(error_text(links::execute(&rclone, POOL, old_stamp)).contains("stale"));
    assert!(error_text(resolve(&rclone, &stale, &family)).contains("stale"));
    for target in [WORK_MOVED, "Links/Archive/work-report/inner", "Links/Archive"] {
        assert!(
            change(&rclone, |stamp| Command::Move { stamp, id: family.clone(), alias: target.into() }).is_err(),
            "{target}"
        );
    }
    assert_objects_kept(temp, &published, "link move");

    // PC-A reopens and sees the moved link with the same identity.
    pc_a.activate();
    let view = load_links(&rclone);
    check(&view, (WORK_MOVED, &work, true), at0, &rev0);
    assert_eq!(shape(&view), shape(&{
        pc_b.activate();
        load_links(&rclone)
    }));
    pc_a.activate();

    // Ordinary (untagged) move of the original file: no RPOOL_MOVE_LINEAGE_POOL.
    let before_move = load_links(&rclone).stamp;
    let drive = open(&rclone, &ws_a, "PC-A");
    drive.rename_file(ORIGINAL, MOVED).unwrap();
    drive.sync().unwrap();
    settle();
    let (rev1, bytes) = read(&drive, MOVED);
    assert_eq!(bytes, TEXT.as_bytes());
    assert_ne!(rev1, rev0);
    assert!(drive.view().unwrap().get(ORIGINAL).is_none());
    drop(drive);
    let at1 = Some((MOVED, rev1.as_str()));
    let view = load_links(&rclone);
    assert_eq!(check(&view, (WORK_MOVED, &work, true), at1, &rev0).as_deref(), Some(work_file.as_str()));
    assert_eq!(check(&view, (FAMILY_LINK, &family, true), at1, &rev0).as_deref(), Some(family_file.as_str()));
    check(&view, (FIXED_LINK, &fixed, false), None, &rev0);
    // Resolve is a live check, not bound to the old drive state: the following
    // link resolves to the new path; the fixed one's revision is gone and a
    // reload does not change that.
    assert_eq!(resolve(&rclone, &before_move, &work).unwrap(), (MOVED.to_string(), rev1.clone()));
    let refused = error_text(resolve(&rclone, &before_move, &fixed));
    assert!(!refused.contains("stale"), "{refused}");
    assert!(resolve(&rclone, &load_links(&rclone).stamp, &fixed).is_err());
    let shape_a = shape(&view);
    pc_b.activate();
    verify(&pc_b, &rclone, &ws_b, "PC-B", MOVED, (&rev1, TEXT.as_bytes()), &[ORIGINAL]);
    assert_eq!(shape(&load_links(&rclone)), shape_a);

    // An edit at the moved path: the following links stay with the file.
    pc_a.activate();
    let drive = open(&rclone, &ws_a, "PC-A");
    let rev2 = write(&drive, MOVED, EDITED);
    assert_eq!(read(&drive, MOVED), (rev2.clone(), EDITED.to_vec()));
    drop(drive);
    let at2 = Some((MOVED, rev2.as_str()));
    let view = load_links(&rclone);
    assert_eq!(check(&view, (WORK_MOVED, &work, true), at2, &rev0).as_deref(), Some(work_file.as_str()));
    assert_eq!(check(&view, (FAMILY_LINK, &family, true), at2, &rev0).as_deref(), Some(family_file.as_str()));
    check(&view, (FIXED_LINK, &fixed, false), None, &rev0);
    assert_eq!(resolve(&rclone, &view.stamp, &family).unwrap(), (MOVED.to_string(), rev2.clone()));
    assert!(resolve(&rclone, &view.stamp, &fixed).is_err());
    let shape_a = shape(&view);
    pc_b.activate();
    verify(&pc_b, &rclone, &ws_b, "PC-B", MOVED, (&rev2, EDITED), &[ORIGINAL]);
    assert_eq!(shape(&load_links(&rclone)), shape_a);

    // Renaming the containing directory is another ordinary move.
    pc_a.activate();
    let drive = open(&rclone, &ws_a, "PC-A");
    drive.rename_directory("Docs", "Papers").unwrap();
    drive.sync().unwrap();
    settle();
    let (rev3, bytes) = read(&drive, RENAMED);
    assert_eq!(bytes, EDITED);
    assert!(drive.view().unwrap().get(MOVED).is_none());
    drop(drive);
    let at3 = Some((RENAMED, rev3.as_str()));
    let view = load_links(&rclone);
    assert_eq!(check(&view, (WORK_MOVED, &work, true), at3, &rev0).as_deref(), Some(work_file.as_str()));
    assert_eq!(check(&view, (FAMILY_LINK, &family, true), at3, &rev0).as_deref(), Some(family_file.as_str()));
    check(&view, (FIXED_LINK, &fixed, false), None, &rev0);
    let shape_a = shape(&view);
    pc_b.activate();
    verify(&pc_b, &rclone, &ws_b, "PC-B", RENAMED, (&rev3, EDITED), &[MOVED, ORIGINAL]);
    assert_eq!(shape(&load_links(&rclone)), shape_a);

    // Delete, then recreate matching bytes (at the current path and at the
    // fixed link's exact original path and bytes): a recreation is a new file.
    pc_a.activate();
    let drive = open(&rclone, &ws_a, "PC-A");
    drive.delete(RENAMED).unwrap();
    drive.sync().unwrap();
    settle();
    assert!(drive.view().unwrap().get(RENAMED).is_none());
    drop(drive);
    let view = load_links(&rclone);
    for (alias, id, follow) in [(WORK_MOVED, &work, true), (FAMILY_LINK, &family, true), (FIXED_LINK, &fixed, false)] {
        check(&view, (alias, id, follow), None, &rev0);
        assert!(resolve(&rclone, &view.stamp, id).is_err(), "{alias}");
    }
    let drive = open(&rclone, &ws_a, "PC-A");
    let rev4 = write(&drive, RENAMED, EDITED);
    let rev5 = write(&drive, ORIGINAL, TEXT.as_bytes());
    assert!(![&rev0, &rev2, &rev3].contains(&&rev4) && ![&rev0, &rev2, &rev3].contains(&&rev5));
    assert_eq!(read(&drive, RENAMED), (rev4.clone(), EDITED.to_vec()));
    assert_eq!(read(&drive, ORIGINAL), (rev5.clone(), TEXT.as_bytes().to_vec()));
    drop(drive);
    let shape_a = {
        let view = load_links(&rclone);
        for (alias, id, follow) in [(WORK_MOVED, &work, true), (FAMILY_LINK, &family, true), (FIXED_LINK, &fixed, false)] {
            check(&view, (alias, id, follow), None, &rev0);
            assert!(resolve(&rclone, &view.stamp, id).is_err(), "{alias}");
        }
        shape(&view)
    };
    pc_b.activate();
    verify(&pc_b, &rclone, &ws_b, "PC-B", RENAMED, (&rev4, EDITED), &[MOVED]);
    verify(&pc_b, &rclone, &ws_b, "PC-B", ORIGINAL, (&rev5, TEXT.as_bytes()), &[MOVED]);
    assert_eq!(shape(&load_links(&rclone)), shape_a);

    // Only an explicit new link follows the recreation; the old ones stay put.
    let view = create(AGAIN_LINK, ORIGINAL, &rev5, true).unwrap();
    let again = view.items.iter().find(|i| i.paths == [AGAIN_LINK]).unwrap().id.clone();
    check(&view, (AGAIN_LINK, &again, true), Some((ORIGINAL, rev5.as_str())), &rev5);
    for (alias, id, follow) in [(WORK_MOVED, &work, true), (FAMILY_LINK, &family, true), (FIXED_LINK, &fixed, false)] {
        check(&view, (alias, id, follow), None, &rev0);
    }
    assert_eq!(view.items.len(), 4);
    pc_a.activate();
    assert_eq!(shape(&load_links(&rclone)), shape(&view));
}
