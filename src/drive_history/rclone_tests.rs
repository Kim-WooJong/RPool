//! End to end with the installed rclone over local crypt remotes (no cloud,
//! no OS mount): two PCs (workspaces), workspace-less cloud listing and
//! restore, a workspace rollback, a request answered by a "mounted" drive,
//! purge marks.
//! Run alone: `cargo test --bin rpool drive_history::rclone_tests -- --ignored --test-threads=1`.
use super::dispatch::run;
use super::model::{RollbackPlan, TrashEntry, VersionEntry};
use super::ops::{Op, PurgeReport, RestoreReport};
use crate::mount::history_bridge::{Revision, VirtualDrive};
use crate::prelude::*;

fn rclone() -> String {
    std::env::var("RPOOL_TEST_RCLONE").unwrap_or_else(|_| {
        if cfg!(target_os = "macos") {
            "/opt/homebrew/bin/rclone"
        } else {
            "rclone"
        }
        .into()
    })
}

fn setup(temp: &Path, rclone: &str, pools: &[&str]) {
    let config_dir = temp.join("config");
    fs::create_dir_all(&config_dir).unwrap();
    let conf = temp.join("rclone.conf");
    let mut text = String::new();
    for i in 1..=2 {
        let data = temp.join(format!("data{i}"));
        fs::create_dir_all(&data).unwrap();
        let out = std::process::Command::new(rclone)
            .args(["obscure", &format!("pw{i}")])
            .output()
            .unwrap();
        text.push_str(&format!(
            "[b{i}]\ntype = local\n\n[c{i}]\ntype = crypt\nremote = b{i}:{}\npassword = {}\n\n",
            data.display(),
            String::from_utf8(out.stdout).unwrap().trim()
        ));
    }
    fs::write(&conf, text).unwrap();
    // Ignored test, run single-threaded: nothing else reads these.
    std::env::set_var("RCLONE_CONFIG", &conf);
    std::env::set_var("RPOOL_CONFIG_DIR", &config_dir);
    crate::storage::admin::domains::update(
        &["b1=a1".into(), "b2=a2".into()],
        &["b1=g1".into(), "b2=g2".into()],
    )
    .unwrap();
    let mut store = crate::pool::load_pool_store().unwrap();
    for pool in pools {
        store.pools.insert(
            pool.to_string(),
            PoolDefinition {
                remotes: vec!["c1:".into(), "c2:".into()],
                shard_size: crate::models::shard_size::ShardSize::from_mib(1).unwrap(),
                data_shards: 1,
                parity_shards: 1,
                ..PoolDefinition::default()
            },
        );
    }
    crate::pool::save_pool_store(&store).unwrap();
}

fn open(rclone: &str, pool: &str, root: &Path, worker: &str) -> VirtualDrive {
    let drive = VirtualDrive::open(rclone, pool, root, worker, 64 << 20).unwrap();
    fs::write(root.join("pool-worker.json"), format!("\"{worker}\"")).unwrap();
    drive
}

fn write(drive: &VirtualDrive, path: &str, bytes: &[u8]) {
    // A new editor session reads the current version first.
    drive.peer_read_pins.lock().unwrap().clear();
    let visible = drive.view().unwrap().get(path).cloned();
    if let Some(revision) = &visible {
        drive.pin_read(path, revision).unwrap();
    }
    let intent = drive.begin_observed(path, visible.as_ref()).unwrap();
    fs::write(drive.spool_path(&intent), bytes).unwrap();
    drive.seal(intent).unwrap();
    drive.sync().unwrap();
    // Distinct record times (listing ModTimes have one-second resolution here).
    std::thread::sleep(std::time::Duration::from_millis(1100));
}

fn read(drive: &VirtualDrive, path: &str) -> Vec<u8> {
    drive.pull().unwrap();
    let view = drive.view().unwrap();
    let revision = view
        .get(path)
        .unwrap_or_else(|| panic!("{path} missing: {view:?}"));
    assert!(matches!(revision, Revision::Cloud { .. }));
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < revision.size() {
        let chunk = drive.read(revision, bytes.len() as u64, 1 << 20).unwrap();
        assert!(!chunk.is_empty());
        bytes.extend(chunk);
    }
    bytes
}

fn op<T: serde::de::DeserializeOwned>(
    rclone: &str,
    pool: &str,
    workspace: Option<&Path>,
    op: Op,
) -> T {
    let (value, notes) = run(rclone, pool, workspace, &op).unwrap();
    for note in notes {
        eprintln!("note: {note}");
    }
    serde_json::from_value(value).unwrap()
}

#[test]
#[ignore = "requires rclone; sets process environment"]
fn live_explorer_exports_an_exact_peer_revision_while_the_old_file_is_open() {
    use crate::monitor::{model::MountEntry, registry};
    use crate::mount::fs_core::{Access, FsCore};
    use crate::pool::browse_local::{refresh_mounted, MountedRead};

    let rclone = rclone();
    let temp = tempfile::tempdir().unwrap();
    let pool = "live-versions";
    setup(temp.path(), &rclone, &[pool]);
    let a = open(&rclone, pool, &temp.path().join("a"), "PC-A");
    let ws = temp.path().join("b");
    let b = Arc::new(open(&rclone, pool, &ws, "PC-B"));
    let core = FsCore::new(b.clone()).unwrap();
    write(&a, "doc.txt", b"older");
    b.pull().unwrap();
    let old = core.open("doc.txt", Access::Read, false, false).unwrap();
    let writer = core
        .open(
            "doc.txt",
            Access::Write {
                truncate: false,
                append: false,
            },
            false,
            false,
        )
        .unwrap();
    let fake_mount = temp.path().join("mount-anchor");
    fs::create_dir(&fake_mount).unwrap();
    let registry_path = registry::registry_dir().unwrap();
    registry::register(
        &registry_path,
        &MountEntry {
            id: registry::new_id(),
            pool: pool.into(),
            workspace: ws.display().to_string(),
            mountpoint: fake_mount.display().to_string(),
            frontend: "fixture".into(),
            pid: std::process::id(),
            started_unix: crate::utils::now_unix(),
            process_identity: None,
        },
    )
    .unwrap();
    let MountedRead::Changed(first, key) = refresh_mounted(pool, None).unwrap() else {
        panic!("missing local listing")
    };
    assert!(matches!(
        refresh_mounted(pool, Some(&key)).unwrap(),
        MountedRead::Unchanged
    ));
    write(&a, "doc.txt", b"newer");
    b.pull().unwrap();
    let MountedRead::Changed(second, _) = refresh_mounted(pool, Some(&key)).unwrap() else {
        panic!("missing peer update")
    };
    assert_eq!(
        first.entries, second.entries,
        "a byte-size diff would have missed this revision"
    );
    let peer = &second.versions["doc.txt"].visible.as_ref().unwrap().id;
    assert_ne!(
        first.versions["doc.txt"].visible.as_ref().unwrap().id,
        *peer
    );
    assert_eq!(core.read_at(old, 0, 20).unwrap(), b"older");
    assert_eq!(core.read_at(writer, 0, 20).unwrap(), b"older");

    let copy = super::export::save_in(&rclone, pool, peer, "separate.txt", temp.path()).unwrap();
    assert_eq!(
        copy.parent().unwrap().parent(),
        Some(temp.path().canonicalize().unwrap().as_path())
    );
    assert_eq!(fs::read(&copy).unwrap(), b"newer");
    let folder = temp.path().join("local-copies");
    fs::create_dir(&folder).unwrap();
    let saved = super::export::save_to_folder(&rclone, pool, peer, "doc.txt", &folder).unwrap();
    assert_eq!(fs::read(&saved).unwrap(), b"newer");
    fs::write(&saved, b"keep my local edits").unwrap();
    let error = super::export::save_to_folder(&rclone, pool, peer, "doc.txt", &folder).unwrap_err();
    assert!(error.to_string().contains("nothing was replaced"));
    assert_eq!(fs::read(&saved).unwrap(), b"keep my local edits");
    assert!(super::export::save_in(
        &rclone,
        pool,
        peer,
        "mount-anchor/not-local.txt",
        temp.path()
    )
    .is_err());
    assert!(!fake_mount.join("not-local.txt").exists());
    assert_eq!(core.read_at(old, 0, 20).unwrap(), b"older");

    core.write_at(writer, 0, b"local").unwrap();
    core.release(writer).unwrap();
    b.sync().unwrap();
    a.pull().unwrap();
    let ids = a.view().unwrap();
    assert_eq!(ids.len(), 3, "common original and two edit branches");
    assert!(ids.values().any(|revision| revision.id() == peer));
    let MountedRead::Changed(conflict, _) = refresh_mounted(pool, None).unwrap() else {
        panic!("missing conflict listing")
    };
    let branches = &conflict.versions["doc.txt"]
        .conflict
        .as_ref()
        .unwrap()
        .branches;
    assert_eq!(branches.len(), 2);
    assert!(branches.iter().any(|branch| branch.revision == *peer));
    let local = branches
        .iter()
        .find(|branch| branch.revision != *peer)
        .unwrap();
    let fork = super::export::save_in(
        &rclone,
        pool,
        &local.revision,
        "other-branch.txt",
        temp.path(),
    )
    .unwrap();
    assert_eq!(fs::read(&fork).unwrap(), b"local");
    core.release(old).unwrap();
}

#[test]
#[ignore = "requires rclone; sets process environment"]
fn v6_trash_versions_rollback_and_mount_requests_end_to_end() {
    let rclone = rclone();
    let temp = tempfile::tempdir().unwrap();
    setup(temp.path(), &rclone, &["hist"]);
    let ws_a = temp.path().join("pc-a");
    let a = open(&rclone, "hist", &ws_a, "PC-A");
    write(&a, "Docs/a.txt", b"version one");
    write(&a, "Docs/a.txt", b"version two");
    write(&a, "keep.txt", b"keep");
    a.delete("Docs/a.txt").unwrap();
    a.sync().unwrap();
    drop(a);

    // Without any workspace: the cloud listing has the deletion with its time.
    let trash: Vec<TrashEntry> = op(&rclone, "hist", None, Op::TrashList);
    assert_eq!(trash.len(), 1, "{trash:?}");
    assert_eq!(trash[0].path, "/Docs/a.txt");
    assert_eq!(trash[0].deleted_by.as_deref(), Some("PC-A"));
    assert!(trash[0].deleted_unix.is_some() && trash[0].expires_unix.is_some());
    let versions: Vec<VersionEntry> = op(
        &rclone,
        "hist",
        None,
        Op::VersionsList {
            path: "/Docs/a.txt".into(),
        },
    );
    assert_eq!(versions.len(), 3);
    assert!(versions.windows(2).all(|w| w[0].time_unix > w[1].time_unix));
    let first = versions[2].clone();

    // Restore from the cloud (scratch workspace, this PC's worker).
    let restored: RestoreReport = op(
        &rclone,
        "hist",
        None,
        Op::TrashRestore {
            ids: vec![trash[0].id.clone()],
            to: None,
            into: None,
        },
    );
    assert!(restored.published, "{restored:?}");
    let ws_b = temp.path().join("pc-b");
    let b = open(&rclone, "hist", &ws_b, "PC-B");
    assert_eq!(read(&b, "Docs/a.txt"), b"version two");
    drop(b);
    let trash: Vec<TrashEntry> = op(&rclone, "hist", None, Op::TrashList);
    assert!(trash.is_empty());

    // Rollback through the unmounted workspace of PC-A: back to version one;
    // keep.txt (created later) goes to the trash.
    let at = first.time_unix.unwrap();
    let preview: RollbackPlan = op(
        &rclone,
        "hist",
        Some(&ws_a),
        Op::Rollback {
            path: "/".into(),
            at,
            confirm: false,
        },
    );
    assert_eq!(preview.changes.len(), 2, "{preview:?}");
    let applied: RollbackPlan = op(
        &rclone,
        "hist",
        Some(&ws_a),
        Op::Rollback {
            path: "/".into(),
            at,
            confirm: true,
        },
    );
    assert!(applied.applied);
    let b = open(&rclone, "hist", &ws_b, "PC-B");
    assert_eq!(read(&b, "Docs/a.txt"), b"version one");
    assert!(!b.view().unwrap().contains_key("keep.txt"));
    drop(b);

    // A "mounted" PC-A answers requests from its maintenance loop.
    let a = Arc::new(open(&rclone, "hist", &ws_a, "PC-A"));
    let registry = crate::monitor::registry::registry_dir().unwrap();
    let entry = crate::monitor::model::MountEntry {
        id: crate::monitor::registry::new_id(),
        pool: "hist".into(),
        workspace: ws_a.to_string_lossy().into_owned(),
        mountpoint: "R:".into(),
        frontend: "dav".into(),
        pid: std::process::id(),
        started_unix: 1,
        process_identity: None,
    };
    let registered = crate::monitor::registry::register(&registry, &entry).unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server = {
        let (a, stop) = (a.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Acquire) {
                super::dispatch::serve_mount(&a).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        })
    };
    let trash: Vec<TrashEntry> = op(&rclone, "hist", None, Op::TrashList);
    assert_eq!(
        trash.len(),
        1,
        "keep.txt removed by the rollback: {trash:?}"
    );
    assert_eq!(trash[0].path, "/keep.txt");
    let preview: PurgeReport = op(
        &rclone,
        "hist",
        None,
        Op::TrashPurge {
            ids: vec![trash[0].id.clone()],
            expired: false,
            all: false,
            confirm: false,
        },
    );
    assert!(!preview.applied && preview.eligible_bytes > 0);
    let purged: PurgeReport = op(
        &rclone,
        "hist",
        None,
        Op::TrashPurge {
            ids: vec![trash[0].id.clone()],
            expired: false,
            all: false,
            confirm: true,
        },
    );
    assert!(purged.applied);
    stop.store(true, std::sync::atomic::Ordering::Release);
    server.join().unwrap();
    fs::remove_file(registered).unwrap();
    drop(a);
    // The purge mark hides the entry for every PC (here: the cloud listing).
    let trash: Vec<TrashEntry> = op(&rclone, "hist", None, Op::TrashList);
    assert!(trash.is_empty(), "{trash:?}");
}

#[test]
#[ignore = "requires rclone; sets process environment"]
fn conflict_resolution_publishes_a_verified_choice_to_a_second_workspace() {
    use super::conflict_resolution::{self, Preview, Receipt, Request};
    use crate::mount::fs_core::FsCore;
    use std::sync::atomic::AtomicBool;

    let rclone = rclone();
    let temp = tempfile::tempdir().unwrap();
    let pool = "resolve-local";
    setup(temp.path(), &rclone, &[pool]);
    let a = Arc::new(open(&rclone, pool, &temp.path().join("a"), "PC-A"));
    let b = open(&rclone, pool, &temp.path().join("b"), "PC-B");
    let path = "notes.txt";
    write(&a, path, b"base");
    b.pull().unwrap();
    write(&a, path, b"keep this alpha");
    let chosen_id = a.view().unwrap()[path].id().to_owned();
    write(&b, path, b"keep beta in history");
    a.pull().unwrap();
    // Match the mount's ordinary background publisher. A received tail
    // event isn't acknowledged on this workspace until readback on all replicas.
    a.publish_committed().unwrap();
    let core = FsCore::new(a.clone()).unwrap();
    let stop = AtomicBool::new(false);
    let mut request = Request {
        mount_id: "fixture-a".into(),
        path: path.into(),
        take: chosen_id.clone(),
        confirm: None,
    };
    let generation_before_preview = a.state.lock().unwrap().generation;
    let preview: Preview =
        serde_json::from_value(conflict_resolution::receive(&core, &a, &request, &stop).unwrap())
            .unwrap();
    assert_eq!(
        a.state.lock().unwrap().generation,
        generation_before_preview
    );
    assert_eq!(preview.plan.candidates.len(), 2);
    assert_eq!(preview.plan.selected, chosen_id);
    request.confirm = Some(preview.confirm);
    let receipt: Receipt =
        serde_json::from_value(conflict_resolution::receive(&core, &a, &request, &stop).unwrap())
            .unwrap();
    assert!(receipt.publication_pending);
    assert!(conflict_resolution::receive(&core, &a, &request, &stop).is_err());
    a.sync().unwrap();
    assert_eq!(read(&b, path), b"keep this alpha");
    let state = b.state.lock().unwrap();
    assert_eq!(state.heads_at(path).unwrap(), [receipt.revision]);
    assert!(state.full_projection().unwrap().conflicts.is_empty());
    assert!(preview
        .plan
        .candidates
        .iter()
        .all(|candidate| state.events.contains_key(&candidate.id)));
}

/// Top-level `virtual-*` folders stored on the pool's accounts.
fn drive_folders(rclone: &str) -> BTreeSet<String> {
    let roots: BTreeSet<String> = ["c1:".to_string(), "c2:".to_string()].into();
    let listings = crate::migration::retire::observe::list_roots(rclone, &roots);
    let mut out = BTreeSet::new();
    for listing in listings.values() {
        let files = listing.files().expect("listed");
        for path in files.keys() {
            let first = path.split('/').next().unwrap();
            if first.starts_with("virtual-") {
                out.insert(first.to_owned());
            }
        }
    }
    out
}

#[test]
#[ignore = "requires rclone; sets process environment"]
fn v6_cleanup_deletes_unreferenced_archives_after_the_grace_period() {
    use super::cleanup::{execute, live::LiveIo, select::folders};
    let rclone = rclone();
    let temp = tempfile::tempdir().unwrap();
    setup(temp.path(), &rclone, &["gc"]);
    super::retention::update("gc", Some(1), Some(1), Some(1)).unwrap();
    let ws_a = temp.path().join("pc-a");
    let a = open(&rclone, "gc", &ws_a, "PC-A");
    write(&a, "f.txt", b"one");
    write(&a, "f.txt", b"two");
    write(&a, "f.txt", b"three");
    write(&a, "keep.txt", b"kept file");
    write(&a, "gone.txt", b"deleted file");
    a.delete("gone.txt").unwrap();
    write(&a, "purge.txt", b"purged file");
    a.delete("purge.txt").unwrap();
    a.sync().unwrap();
    drop(a);
    let trash: Vec<TrashEntry> = op(&rclone, "gc", None, Op::TrashList);
    let purge = trash.iter().find(|e| e.path == "/purge.txt").unwrap();
    let purged: PurgeReport = op(
        &rclone,
        "gc",
        None,
        Op::TrashPurge {
            ids: vec![purge.id.clone()],
            expired: false,
            all: false,
            confirm: true,
        },
    );
    assert!(purged.applied);
    let before = drive_folders(&rclone);
    let versions: Vec<VersionEntry> = op(
        &rclone,
        "gc",
        None,
        Op::VersionsList {
            path: "/f.txt".into(),
        },
    );
    assert!(versions.iter().all(|v| v.restorable));

    let retention = super::retention::load("gc").unwrap();
    let settings = super::retention::load_cleanup("gc").unwrap();
    let mut options = execute::Options::new(retention, settings);
    // A preview writes nothing.
    let mut io = LiveIo::open(&rclone, "gc", None).unwrap();
    io.clock_offset = 10 * super::retention::DAY;
    let preview = execute::run(&io, "gc", &options).unwrap();
    assert!(preview.postponed.is_empty(), "{preview:?}");
    assert!(preview.candidates.files >= 4, "{preview:?}");
    // Ten days later: marked, nothing deleted.
    options.confirm = true;
    let marked = execute::run(&io, "gc", &options).unwrap();
    assert_eq!(marked.candidates, preview.candidates);
    assert_eq!(marked.deleted.archives, 0);
    assert_eq!(drive_folders(&rclone), before);
    // Past the grace: deleted (only the current files remain, which is more
    // than the guard's share, so it is forced).
    io.clock_offset = 20 * super::retention::DAY;
    let refused = execute::run(&io, "gc", &options).unwrap();
    assert!(
        refused.guard.is_some() && refused.deleted.archives == 0,
        "{refused:?}"
    );
    options.force = true;
    let deleted = execute::run(&io, "gc", &options).unwrap();
    assert_eq!(
        deleted.deleted.archives, marked.candidates.archives,
        "{deleted:?}"
    );
    let after = drive_folders(&rclone);
    assert!(after.len() < before.len());

    // Current files read back; their archives are all that is left.
    let b = open(&rclone, "gc", &temp.path().join("pc-b"), "PC-B");
    assert_eq!(read(&b, "f.txt"), b"three");
    assert_eq!(read(&b, "keep.txt"), b"kept file");
    let mut kept = BTreeSet::new();
    for revision in b.view().unwrap().values() {
        if let Revision::Cloud { content, .. } = revision {
            kept.extend(folders(&content.manifest));
        }
    }
    drop(b);
    assert!(after.is_subset(&kept), "{after:?} vs {kept:?}");
    // Old versions are no longer offered for restore.
    let versions: Vec<VersionEntry> = op(
        &rclone,
        "gc",
        None,
        Op::VersionsList {
            path: "/f.txt".into(),
        },
    );
    assert!(versions.iter().any(|v| !v.restorable && !v.current));
    assert!(versions.iter().any(|v| v.restorable && v.current));
    // Nothing left to do.
    let again = execute::run(&io, "gc", &options).unwrap();
    assert_eq!(
        (
            again.candidates.archives,
            again.due.archives,
            again.deleted.archives
        ),
        (0, 0, 0),
        "{again:?}"
    );
}
