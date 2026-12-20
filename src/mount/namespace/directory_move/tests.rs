use super::*;
use crate::mount::{crash, history_bridge::testing::v6_drive, namespace::bench_tests};
use std::sync::atomic::{AtomicUsize, Ordering};

fn source(count: usize, stable: usize) -> BTreeMap<String, Event> {
    (0..count + stable)
        .map(|i| {
            let folder = if i < count { "src" } else { "unrelated" };
            let e = bench_tests::event(&format!("{folder}/f{i}.bin"), vec![], &i.to_string());
            (e.id().unwrap(), e)
        })
        .collect()
}

#[test]
fn many_files_use_one_off_lock_projection_and_no_spool() {
    let root = tempfile::tempdir().unwrap();
    let drive = Arc::new(v6_drive(root.path(), source(96, 3)));
    let count = Arc::new(AtomicUsize::new(0));
    let (calls, d) = (count.clone(), drive.clone());
    crash::projection_hook::set(move || {
        let s = d
            .state
            .try_lock()
            .expect("projection cannot block observers");
        assert_eq!(s.events.len(), 99);
        calls.fetch_add(1, Ordering::Relaxed);
    });
    let result = drive.rename_directory("src", "dst");
    crash::projection_hook::clear();
    result.unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert_eq!(fs::read_dir(root.path().join("spool")).unwrap().count(), 0);
    let reloaded = Namespace::load_existing(root.path()).unwrap();
    assert_eq!(reloaded.committed_intents.len(), 192);
    assert_eq!(reloaded.projected().unwrap().len(), 99);
    assert_eq!(
        reloaded
            .projected()
            .unwrap()
            .keys()
            .filter(|k| k.starts_with("dst/"))
            .count(),
        96
    );
}

#[test]
fn concurrent_folder_creation_invalidates_move_and_survives_reopen() {
    let root = tempfile::tempdir().unwrap();
    let drive = Arc::new(v6_drive(root.path(), source(3, 0)));
    let d = drive.clone();
    crash::projection_hook::set(move || {
        let mut s = d.state.try_lock().expect("must not hold the state lock");
        s.add_folder("dst/other").unwrap();
        s.save(&d.root).unwrap();
    });
    let result = drive.rename_directory("src", "dst");
    crash::projection_hook::clear();
    let error = result.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<crate::mount::fs_core::FsError>(),
        Some(crate::mount::fs_core::FsError::Stale)
    ));
    assert!(drive.rename_directory("src", "dst").is_err());
    let visible = Namespace::load_existing(root.path()).unwrap();
    assert!(visible.directories.contains("dst/other"));
    assert!(visible
        .projected()
        .unwrap()
        .keys()
        .all(|k| k.starts_with("src/")));
    assert!(visible.committed_intents.is_empty());
}

#[test]
fn interrupted_move_reopens_all_old_or_all_new_never_a_split() {
    for (point, installed) in [
        ("rename.before_namespace_save", false),
        ("namespace.journal_torn", false),
        ("namespace.after_journal_append", true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let drive = v6_drive(root.path(), source(3, 96));
        {
            let mut state = drive.state.lock().unwrap();
            state.seed_folders().unwrap();
            state.add_folder("src/empty").unwrap();
            state.save(root.path()).unwrap();
        }
        crash::arm(point);
        let result = drive.rename_directory("src", "dst");
        assert!(crash::disarm().is_none(), "hook not hit: {point}");
        assert!(result.is_err());
        if point != "rename.before_namespace_save" {
            assert!(
                drive.state.lock().unwrap().save(root.path()).is_err(),
                "uncertain result must fence writes"
            );
        }
        drop(drive);
        let s = Namespace::load_existing(root.path()).unwrap();
        let files = s.projected().unwrap();
        let (yes, no) = if installed {
            ("dst", "src")
        } else {
            ("src", "dst")
        };
        assert_eq!(files.len(), 99);
        assert_eq!(s.committed_intents.len(), if installed { 6 } else { 0 });
        for i in 0..3 {
            let actual = &files[&format!("{yes}/f{i}.bin")].event.content;
            let original = bench_tests::content(&i.to_string(), 4096);
            assert_eq!(
                serde_json::to_vec(actual).unwrap(),
                serde_json::to_vec(&original).unwrap()
            );
            assert!(!files.contains_key(&format!("{no}/f{i}.bin")));
        }
        assert!(s.directories.contains(&format!("{yes}/empty")));
        assert!(!s.directories.contains(&format!("{no}/empty")));
    }
}

mod partial_arrival;
