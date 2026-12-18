use super::*;
use crate::drive_history::dispatch;
use crate::mount::{fs_core::FsCore, namespace::Namespace, virtual_drive::fixture};
use std::sync::{atomic::AtomicBool, Arc};

fn selection() -> Vec<(String, String)> {
    vec![
        ("dir/a.txt".into(), "a".repeat(64)),
        ("dir/b.txt".into(), "b".repeat(64)),
    ]
}

#[test]
fn selection_is_bounded_exact_and_sibling_only() {
    let good = selection();
    validate(&good).unwrap();
    assert!(validate(&[]).is_err());
    assert!(validate(&good[..1]).is_err());
    for invalid in [
        "dir/a.txt",
        "dir/0.txt",
        "other/b.txt",
        "dir/b/c",
        "dir/../b.txt",
        "/dir/b.txt",
    ] {
        let mut bad = good.clone();
        bad[1].0 = invalid.into();
        assert!(validate(&bad).is_err());
    }
    let mut bad = good.clone();
    bad[0].1 = "X".repeat(64);
    assert!(validate(&bad).is_err());
    let mut many: Vec<_> = (0..65)
        .map(|i| (format!("n{i:03}"), format!("{i:064x}")))
        .collect();
    assert!(validate(&many).is_err());
    many.pop();
    assert!(validate(&many).is_ok());
}

#[test]
fn only_matching_writable_private_worker_can_reach_the_core() {
    let root = tempfile::tempdir().unwrap();
    let drive = Arc::new(fixture(root.path()));
    let core = Arc::new(FsCore::new(drive.clone()).unwrap());
    let generation = Namespace::load_existing(root.path()).unwrap().generation;
    let op = Op::ExplorerDelete(DeleteRequest {
        session: "a".repeat(64),
        generation,
        files: selection(),
    });
    assert!(dispatch::run("unused", "test", None, &op).is_err());
    let stopped = AtomicBool::new(false);
    for mode in 0..3 {
        let id = request::send(root.path(), "test", &op).unwrap();
        let session = if mode == 1 {
            "b".repeat(64)
        } else {
            "a".repeat(64)
        };
        let native = (core.clone(), session.clone());
        let served = if mode == 0 {
            dispatch::serve_mount_with_copy(&drive, Some(&native), &stopped)
        } else {
            dispatch::serve_app(&drive, &core, root.path(), &session, mode == 2, &stopped)
        };
        assert_eq!(served.unwrap(), 1);
        let request::CopyWait::Answer(a) =
            request::wait_copy(root.path(), &id, Duration::from_secs(1), || (true, true))
        else {
            panic!("missing receipt")
        };
        assert!(
            !a.ok
                && a.error.is_some_and(|error| if mode == 2 {
                    error.contains("writable Explorer")
                } else {
                    error.contains("private Explorer session")
                })
        );
        assert_eq!(
            Namespace::load_existing(root.path()).unwrap().generation,
            generation
        );
    }
}
