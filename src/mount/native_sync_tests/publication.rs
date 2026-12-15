//! End-to-end local crypt publication fixtures. Each test needs its own process.
use super::*;
use crate::storage::native_crypt::route::RecordCipher;
use crate::storage::rclone::{DaemonShutdownGuard, RcloneContext};

/// Measure publication separately from local saves, packed uploads and reader startup.
#[test]
#[ignore = "requires rclone and dedicated process; run alone with --exact --test-threads=1"]
fn packed_small_file_publication_benchmark() {
    use crate::mount::{
        pool_sync::EventStore,
        virtual_drive::{Revision, VirtualDrive},
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    let count: usize = std::env::var("RPOOL_TEST_PUBLISH_FILES")
        .ok()
        .map(|s| s.parse().unwrap())
        .unwrap_or(96);
    assert!((2..=256).contains(&count));
    let rclone = rclone();
    let temp = tempfile::tempdir().unwrap();
    let conf = temp.path().join("rclone.conf");
    let config_dir = temp.path().join("config");
    fs::create_dir(&config_dir).unwrap();
    let password =
        String::from_utf8(run(&rclone, &["obscure", "isolated-publication-benchmark"])).unwrap();
    let mut settings = String::new();
    for i in 1..=3 {
        let dir = temp.path().join(format!("data{i}"));
        fs::create_dir(&dir).unwrap();
        settings.push_str(&format!(
            "[b{i}]\ntype = local\n\n[c{i}]\ntype = crypt\nremote = b{i}:{}\npassword = {}\n\n",
            dir.display(),
            password.trim(),
        ));
    }
    fs::write(&conf, settings).unwrap();
    // SAFETY: ignored integration test runs alone; only disposable roots are configured.
    unsafe {
        std::env::set_var("RCLONE_CONFIG", &conf);
        std::env::set_var("RPOOL_CONFIG_DIR", &config_dir);
        std::env::remove_var("RPOOL_MOVE_LINEAGE_POOL");
    }
    RcloneContext::enable_fixture_daemons(&conf);
    let _daemons = DaemonShutdownGuard;
    let pool = "publish-benchmark";
    let mut pools = crate::pool::load_pool_store().unwrap();
    pools.pools.insert(
        pool.into(),
        PoolDefinition {
            remotes: vec!["c1:".into(), "c2:".into(), "c3:".into()],
            data_shards: 2,
            parity_shards: 1,
            workers: 2,
            shard_size: crate::models::shard_size::ShardSize::from_mib(1).unwrap(),
            native_crypt: std::env::var_os("RPOOL_TEST_LEGACY_CRYPT").is_none(),
            small_file_packing: true,
            ..PoolDefinition::default()
        },
    );
    crate::pool::save_pool_store(&pools).unwrap();
    let drive = Arc::new(
        VirtualDrive::open(
            &rclone,
            pool,
            &temp.path().join("writer"),
            "writer",
            64 << 20,
        )
        .unwrap(),
    );
    let core = FsCore::new(drive.clone()).unwrap();
    let expected: BTreeMap<_, _> = (0..count)
        .map(|i| {
            (
                format!("small-{i:04}.bin"),
                blake3::hash(&i.to_le_bytes()).as_bytes().repeat(128),
            )
        })
        .collect();
    let reader_root = temp.path().join("reader");
    let open_peer = || VirtualDrive::open(&rclone, pool, &reader_root, "reader", 64 << 20).unwrap();
    let offline = open_peer();
    offline.pull().unwrap();
    assert!(offline.view().unwrap().is_empty());
    let reader_id = offline.state.lock().unwrap().device.clone();
    assert_ne!(reader_id, drive.state.lock().unwrap().device);
    drop(offline);
    let start = Instant::now();
    for (path, bytes) in &expected {
        let h = core
            .open(
                path,
                Access::Write {
                    truncate: true,
                    append: false,
                },
                true,
                false,
            )
            .unwrap();
        core.write_at(h, 0, bytes).unwrap();
        core.release(h).unwrap();
    }
    let seal = start.elapsed();
    let start = Instant::now();
    // No publisher thread is installed in this test; defer publication to the stopwatch below.
    drive.publisher_running.store(true, Ordering::Release);
    let report = drive
        .upload_pending(&mut Default::default(), &AtomicBool::new(false))
        .unwrap();
    drive.publisher_running.store(false, Ordering::Release);
    let upload = start.elapsed();
    assert_eq!(report.committed, count, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");
    let records: BTreeMap<_, _> = {
        let state = drive.state.lock().unwrap();
        assert!(state.pending.is_empty() && state.published.is_empty());
        assert_eq!(state.events.len(), count);
        state
            .events
            .iter()
            .map(|(id, event)| {
                assert!(event.content.as_ref().unwrap().pack.is_some());
                (id.clone(), serde_json::to_vec(event).unwrap())
            })
            .collect()
    };
    let before = RcloneContext::test_upload_counts();
    let initial_keys = RecordCipher::derivations();
    let start = Instant::now();
    crate::mount::adoption_fence::check_publish(&drive).unwrap();
    drive.publish_committed().unwrap();
    let publication = start.elapsed();
    let derivations = RecordCipher::derivations() - initial_keys;
    let expected_keys = if drive.policy.native_crypt {
        count.div_ceil(8) * 3
    } else {
        0
    };
    assert_eq!(derivations, expected_keys);
    let after = RcloneContext::test_upload_counts();
    let (rcat, daemon) = (after.0 - before.0, after.1 - before.1);
    assert_eq!(rcat + daemon, count * 3);
    assert_eq!(
        *drive.state.lock().unwrap().published,
        records.keys().cloned().collect::<BTreeSet<_>>()
    );
    let stores = drive.pool_transports().unwrap();
    assert_eq!(stores.len(), 3);
    drop(core);
    drop(drive);
    let start = Instant::now();
    let peer = open_peer();
    assert_eq!(peer.state.lock().unwrap().device, reader_id);
    assert!(peer.view().unwrap().is_empty());
    assert!(files(&reader_root.join("clean-cache")).is_empty());
    let reopen = start.elapsed();
    let start = Instant::now();
    peer.pull().unwrap();
    let view = peer.view().unwrap();
    assert!(view.keys().eq(expected.keys()));
    let pull = start.elapsed();
    let start = Instant::now();
    for (path, bytes) in &expected {
        let revision = &view[path];
        assert!(matches!(revision, Revision::Cloud { .. }));
        assert_eq!(revision.size(), bytes.len() as u64);
        let got = peer.read(revision, 0, bytes.len() + 1).unwrap();
        assert_eq!(blake3::hash(&got), blake3::hash(bytes));
        assert_eq!(&got, bytes);
    }
    let read = start.elapsed();
    assert!(!files(&reader_root.join("clean-cache")).is_empty());
    drop(peer);
    let reopened = open_peer();
    assert!(reopened.view().unwrap().keys().eq(expected.keys()));
    for store in stores {
        assert_eq!(store.missing(&BTreeSet::new()).unwrap(), records);
    }
    println!("PUBLISH_BENCH files={count} replicas=3 seal_ms={} upload_ms={} publish_ms={} rcat={rcat} daemon={daemon} derivations={derivations} reopen_ms={} pull_ms={} read_ms={} peer_exact={count} bytes={}",
        seal.as_millis(), upload.as_millis(), publication.as_millis(), reopen.as_millis(), pull.as_millis(), read.as_millis(), count * 4096);
}

#[test]
#[ignore = "requires rclone and dedicated process; run alone with --exact --test-threads=1"]
fn native_publication_batch_refuses_corrupt_replica_before_children() {
    use crate::mount::{shared_model::Event, virtual_drive::fixture_reopen};
    use crate::storage::{reader::StorageReader, writer::StorageWriter};

    let rclone = rclone();
    // Native crypt passes the base path to rcd. A Windows drive prefix or a
    // backslash deliberately forces CLI fallback. Both children inherit this
    // cwd, so bind a unique child via an unambiguous relative remote path.
    #[cfg(windows)]
    let temp = tempfile::Builder::new()
        .prefix("rpool-publication-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap();
    #[cfg(not(windows))]
    let temp = tempfile::tempdir().unwrap();
    let conf = temp.path().join("rclone.conf");
    let config_dir = temp.path().join("config");
    let root = temp.path().join("workspace");
    fs::create_dir(&config_dir).unwrap();
    fs::create_dir(&root).unwrap();
    let password =
        String::from_utf8(run(&rclone, &["obscure", "synthetic-publication-fault"])).unwrap();
    let mut settings = String::new();
    for i in 1..=2 {
        let dir = temp.path().join(format!("data{i}"));
        fs::create_dir(&dir).unwrap();
        #[cfg(windows)]
        let base = {
            let name = temp.path().file_name().unwrap().to_str().unwrap();
            let relative = format!("{name}/data{i}");
            assert_eq!(fs::canonicalize(&relative).unwrap(), fs::canonicalize(&dir).unwrap());
            relative
        };
        #[cfg(not(windows))]
        let base = dir.display().to_string();
        settings.push_str(&format!(
            "[b{i}]\ntype = local\n\n[c{i}]\ntype = crypt\nremote = b{i}:{base}\npassword = {}\n\n",
            password.trim(),
        ));
    }
    fs::write(&conf, settings).unwrap();
    // SAFETY: ignored integration test runs alone over disposable storage.
    unsafe {
        std::env::set_var("RCLONE_CONFIG", &conf);
        std::env::set_var("RPOOL_CONFIG_DIR", &config_dir);
    }
    RcloneContext::enable_fixture_daemons(&conf);
    let _daemons = DaemonShutdownGuard;
    let bind = |mut drive: crate::mount::virtual_drive::VirtualDrive| {
        drive.rclone = rclone.clone();
        drive.policy.native_crypt = true;
        drive.pool_sync_roots = vec!["c1:batch-fault".into(), "c2:batch-fault".into()];
        drive
    };
    let drive = bind(fixture(&root));
    let event = |path: &str, parents| Event {
        version: 1,
        worker: "test-worker".into(),
        device: "test-device".into(),
        path: path.into(),
        parents,
        content: None,
        moved: None,
    };
    let parent = event("file.txt", vec![]);
    let parent_id = parent.id().unwrap();
    let child = event("file.txt", vec![parent_id.clone()]);
    let child_id = child.id().unwrap();
    let independent = event("other.txt", vec![]);
    let independent_id = independent.id().unwrap();
    let parent_bytes = serde_json::to_vec(&parent).unwrap();
    let child_bytes = serde_json::to_vec(&child).unwrap();
    let wrong = vec![b'x'; parent_bytes.len()];
    let address = |i: usize, id: &str| format!("c{i}:batch-fault/events/{id}.json");
    let writer = StorageWriter::for_pool(&rclone, true);
    let reader = StorageReader::rclone(&rclone);
    writer
        .write_bytes(&address(2, &parent_id), &wrong, 1)
        .unwrap();
    {
        let mut state = drive.state.lock().unwrap();
        state
            .ingest(
                [
                    (parent_id.clone(), parent),
                    (child_id.clone(), child),
                    (independent_id.clone(), independent),
                ]
                .into(),
            )
            .unwrap();
        state.save(&root).unwrap();
    }
    let failure = drive.publish_committed().unwrap_err();
    assert!(format!("{failure:#}").contains("existing shared event differs"));
    assert_eq!(
        reader.read_metadata(&address(2, &parent_id)).unwrap(),
        wrong
    );
    for i in [1, 2] {
        assert!(reader
            .read_optional_metadata(&address(i, &child_id))
            .unwrap()
            .is_none());
        assert!(reader
            .read_optional_metadata(&address(i, &independent_id))
            .unwrap()
            .is_some());
    }
    drop(drive);
    let drive = bind(fixture_reopen(&root));
    {
        let state = drive.state.lock().unwrap();
        assert_eq!(&*state.published, &BTreeSet::from([independent_id]));
    }
    // Fixture-only repair. The retry must re-verify both parents, including the copy
    // left by the earlier partial success, before the child is published anywhere.
    writer
        .write_bytes(&address(2, &parent_id), &parent_bytes, 1)
        .unwrap();
    let before = RcloneContext::test_upload_counts();
    drive.publish_committed().unwrap();
    let after = RcloneContext::test_upload_counts();
    // Both copies of the parent are present: only the two child copies are new.
    assert_eq!((after.0 - before.0) + (after.1 - before.1), 2);
    for i in [1, 2] {
        assert_eq!(
            reader.read_metadata(&address(i, &parent_id)).unwrap(),
            parent_bytes
        );
        assert_eq!(
            reader.read_metadata(&address(i, &child_id)).unwrap(),
            child_bytes
        );
    }
    assert_eq!(drive.state.lock().unwrap().published.len(), 3);

    // At the cap and just beyond it, the exact crypt wire lengths differ.
    // The oversized record must still stream. Neither path can ignore a fence.
    for size in [256 * 1024, 256 * 1024 + 1] {
        let bytes = vec![0x2a; size];
        let path = format!("c1:limits/{size}.json");
        let before = RcloneContext::test_upload_counts();
        writer.write_shared_record(&path, &bytes).unwrap();
        let after = RcloneContext::test_upload_counts();
        assert_eq!(reader.read_metadata(&path).unwrap(), bytes);
        if size > 256 * 1024 {
            assert_eq!(after, (before.0 + 1, before.1));
        } else if std::env::var_os("RPOOL_RCLONE_DAEMON").is_none() {
            assert_eq!(after, (before.0, before.1 + 1));
        }
    }
    let protected = "c1:protected/events/another.json";
    let marker = crate::manifest::object_fence::probe_addresses(protected)[0].clone();
    writer.write_bytes(&marker, b"protected", 1).unwrap();
    let before = RcloneContext::test_upload_counts();
    let error = writer.write_shared_record(protected, b"event").unwrap_err();
    assert!(error.to_string().contains("immutable shared-source"));
    assert_eq!(before, RcloneContext::test_upload_counts());
    assert!(reader.read_optional_metadata(protected).unwrap().is_none());
}
