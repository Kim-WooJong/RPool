use super::error::{StorageError, StorageErrorKind};
use super::memory::{
    faults::{Fault, FaultBackend, Operation, Rule},
    MemoryBackend,
};
use super::reader::StorageReader;
use super::reference::{BackendId, ObjectKey, ObjectRef};
use super::registry::BackendRegistry;
use super::traits::{OperationContext, StorageBackend, WriteOptions};
use super::writer::StorageWriter;
use crate::planning::{build_upload_plan, shard_from_plan};
use crate::prelude::*;
use crate::utils::{hash_file_range, remote_join};

struct Fixture {
    memory: Arc<MemoryBackend>,
    bindings: BTreeMap<String, ObjectRef>,
    plan: UploadPlan,
    temp: tempfile::TempDir,
    source: PathBuf,
}
impl Fixture {
    fn new(coded: bool) -> Self {
        let plan = build_upload_plan(
            "no-rclone",
            9,
            4,
            "archive".into(),
            vec!["a:".into(), "b:".into()],
            Placement::RoundRobin,
            coded.then(|| Coding {
                algorithm: RS_ALGORITHM.into(),
                data_shards: 2,
                parity_shards: 1,
                stripe_size: 2,
            }),
        )
        .unwrap();
        let memory = Arc::new(MemoryBackend::new(BackendId::new("synthetic").unwrap()));
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::write(&source, b"ABCDEFGHI").unwrap();
        let mut f = Self {
            memory,
            bindings: BTreeMap::new(),
            plan,
            temp,
            source,
        };
        for shard in f.plan.shards.clone() {
            f.bind(&shard.object);
            let relative =
                crate::utils::relative_remote_object(&shard.remote, &shard.object).unwrap();
            f.bind(&remote_join("c:", &relative));
        }
        for remote in ["a:", "b:", "c:"] {
            f.bind(&remote_join(remote, "archive/manifest.json"));
        }
        f
    }
    fn bind(&mut self, raw: &str) {
        if !self.bindings.contains_key(raw) {
            let key = ObjectKey::new(format!("object-{}", self.bindings.len())).unwrap();
            self.bindings
                .insert(raw.into(), ObjectRef::new(self.memory.id(), key));
        }
    }
    fn writer(&self, rules: Vec<Rule>) -> StorageWriter {
        let backend = Arc::new(FaultBackend::new(self.memory.clone(), rules).unwrap());
        let mut registry = BackendRegistry::new();
        registry.register(backend).unwrap();
        let mut bindings = self.bindings.clone();
        crate::manifest::object_fence::bind_absent_fences(&mut registry, &mut bindings);
        StorageWriter::synthetic(StorageReader::from_registry(
            registry,
            bindings,
            OperationContext::none(),
        ))
    }
    fn seed(&self, raw: &str, bytes: &[u8]) {
        self.memory
            .write(
                &OperationContext::none(),
                self.bindings[raw].key(),
                &mut std::io::Cursor::new(bytes),
                &WriteOptions::default(),
            )
            .unwrap();
    }
    fn bytes(&self, raw: &str) -> Vec<u8> {
        self.memory
            .read_all(&OperationContext::none(), self.bindings[raw].key(), None)
            .unwrap()
    }
    fn manifest(&self, writer: &StorageWriter) -> Manifest {
        let mut shards: Vec<Shard> = self
            .plan
            .shards
            .iter()
            .filter(|p| p.kind == ShardKind::Data)
            .map(|p| crate::storage::upload_one_data_shard(writer, &self.source, p, 2).unwrap())
            .collect();
        if let Some(coding) = &self.plan.coding {
            let temp = tempfile::tempdir().unwrap();
            for group in 0..crate::manifest::coding_group_count(3, coding.data_shards) {
                for item in crate::erasure::generate_parity_group(
                    &self.source,
                    &self.plan,
                    coding,
                    group as u32,
                    temp.path(),
                )
                .unwrap()
                {
                    let shard = crate::planning::shard_from_plan(&item.plan, item.blake3);
                    writer.write_file(&item.path, 0, &shard, 2).unwrap();
                    shards.push(shard);
                }
            }
        }
        shards.sort_by_key(|s| s.index);
        Manifest {
            shared: None,
            version: 2,
            archive_id: "archive".into(),
            original_name: "source".into(),
            original_size: 9,
            shard_size: 4,
            created_unix: 0,
            content_root_blake3: crate::manifest::content_root_v2(9, 4, &self.plan.coding, &shards),
            coding: self.plan.coding.clone(),
            shards,
        }
    }
}
fn error(kind: StorageErrorKind) -> StorageError {
    match kind {
        StorageErrorKind::Authentication => StorageError::Authentication {
            detail: "synthetic".into(),
        },
        StorageErrorKind::Timeout => StorageError::Timeout {
            detail: "synthetic".into(),
        },
        _ => StorageError::unknown_outcome("synthetic"),
    }
}

#[test]
fn disappearing_fence_body_never_authorizes_a_write_or_delete() {
    let mut f = Fixture::new(false);
    let dst = f.plan.shards[0].object.clone();
    let marker = crate::manifest::object_fence::probe_addresses(&dst)[0].clone();
    f.bind(&marker);
    f.seed(&marker, b"sticky");
    let writer = || f.writer(vec![Rule {
        operation: Operation::ReadAll,
        call: 1,
        fault: Fault::Error(StorageError::not_found("lost marker body")),
    }]);
    assert!(writer().write_shared_record(&dst, b"new").is_err());
    assert!(writer().write_bytes(&dst, b"new", 1).is_err());
    assert!(f.writer(vec![]).reader().read_optional_metadata(&dst).unwrap().is_none());
    f.seed(&dst, b"kept");
    assert!(writer().delete(&dst).is_err());
    assert_eq!(f.bytes(&dst), b"kept");
    assert!(f.writer(vec![]).delete(&marker).is_err());
    assert_eq!(f.bytes(&marker), b"sticky");
    assert!(crate::manifest::object_fence::is_marker(&marker.to_ascii_uppercase()));
    assert!(!crate::manifest::object_fence::is_marker(&dst));
}

#[test]
fn immutable_shared_record_rechecks_racing_publishers_without_repair() {
    let f = Fixture::new(false);
    let dst = &f.plan.shards[0].object;
    let writer = f.writer(vec![]);
    assert!(!writer.reader().shared_record_exists(dst, b"same").unwrap());
    f.seed(dst, b"late");
    assert!(writer
        .write_shared_record(dst, b"same")
        .unwrap_err()
        .to_string()
        .contains("refusing overwrite"));
    assert_eq!(f.bytes(dst), b"late");
    let safe = f.writer(vec![Rule {
        operation: Operation::Write,
        call: 1,
        fault: Fault::Error(error(StorageErrorKind::Authentication)),
    }]);
    safe.write_shared_record(dst, b"late").unwrap();
    assert!(safe.write_shared_record(dst, b"short").is_err());
    assert_eq!(f.bytes(dst), b"late");
}

#[test]
fn immutable_shared_record_propagates_stat_body_and_unknown_write_errors() {
    let f = Fixture::new(false);
    let dst = &f.plan.shards[0].object;
    let time_out = |op| Rule {
        operation: op,
        call: 1,
        fault: Fault::Error(error(StorageErrorKind::Timeout)),
    };
    assert!(f
        .writer(vec![time_out(Operation::Stat)])
        .write_shared_record(dst, b"body")
        .is_err());
    assert!(!f
        .writer(vec![])
        .reader()
        .shared_record_exists(dst, b"body")
        .unwrap());
    let writer = f.writer(vec![
        Rule {
            operation: Operation::Write,
            call: 1,
            fault: Fault::LoseResponse(None),
        },
        Rule {
            operation: Operation::Write,
            call: 2,
            fault: Fault::Error(error(StorageErrorKind::Authentication)),
        },
    ]);
    let first = writer.write_shared_record(dst, b"body").unwrap_err();
    assert_eq!(
        first.downcast_ref::<StorageError>().unwrap().kind(),
        StorageErrorKind::UnknownOutcome
    );
    assert!(f
        .writer(vec![time_out(Operation::ReadAll)])
        .write_shared_record(dst, b"body")
        .is_err());
    writer.write_shared_record(dst, b"body").unwrap();
    assert_eq!(f.bytes(dst), b"body");
}

#[test]
fn data_and_parity_replace_same_size_corruption_and_reuse_only_hash_match() {
    let f = Fixture::new(true);
    for p in &f.plan.shards {
        f.seed(&p.object, &vec![b'X'; p.size as usize]);
    }
    let manifest = f.manifest(&f.writer(vec![]));
    for shard in &manifest.shards {
        f.writer(vec![]).reader().verify(shard, true).unwrap();
    }
    // Any write would now fail: all data and regenerated parity must be reusable.
    f.manifest(&f.writer(vec![Rule {
        operation: Operation::Write,
        call: 1,
        fault: Fault::Error(error(StorageErrorKind::Authentication)),
    }]));
}

#[test]
fn fixture_fence_routes_are_typed_absence_not_a_guard_bypass() {
    let f = Fixture::new(false);
    let p = &f.plan.shards[0];
    let probes = crate::manifest::object_fence::probe_addresses(&p.object);
    assert!(!probes.is_empty(), "{}", p.object);
    let mut registry = BackendRegistry::new();
    registry.register(f.memory.clone()).unwrap();
    let mut bindings = f.bindings.clone();
    let fences = crate::manifest::object_fence::bind_absent_fences(&mut registry, &mut bindings);
    let marker = bindings[&probes[0]].clone();
    let writer = StorageWriter::synthetic(StorageReader::from_registry(
        registry,
        bindings,
        OperationContext::none(),
    ));
    let absent = writer.reader().read_metadata(&probes[0]).unwrap_err();
    assert_eq!(
        absent.downcast_ref::<StorageError>().unwrap().kind(),
        StorageErrorKind::NotFound
    );
    // A present marker still blocks the mutation before any object write.
    fences
        .write(
            &OperationContext::none(),
            marker.key(),
            &mut std::io::Cursor::new(b"{}".to_vec()),
            &WriteOptions::default(),
        )
        .unwrap();
    let error = crate::storage::upload_one_data_shard(&writer, &f.source, p, 1).unwrap_err();
    assert!(
        format!("{error:#}").contains("immutable shared-source namespace"),
        "{error:#}"
    );
    assert!(f
        .memory
        .read_all(&OperationContext::none(), f.bindings[&p.object].key(), None)
        .is_err());
}

#[test]
fn lost_write_acknowledgement_is_not_retried_or_recorded() {
    let f = Fixture::new(false);
    let p = &f.plan.shards[0];
    let writer = f.writer(vec![
        Rule {
            operation: Operation::Write,
            call: 1,
            fault: Fault::LoseResponse(None),
        },
        Rule {
            operation: Operation::Write,
            call: 2,
            fault: Fault::Error(error(StorageErrorKind::Authentication)),
        },
    ]);
    let err = crate::storage::upload_one_data_shard(&writer, &f.source, p, 5).unwrap_err();
    assert_eq!(
        err.downcast_ref::<StorageError>().unwrap().kind(),
        StorageErrorKind::UnknownOutcome
    );
    assert_eq!(f.bytes(&p.object), b"ABCD");
}

#[test]
fn failed_readback_never_retries_the_write_or_returns_completed_shard() {
    let f = Fixture::new(false);
    let writer = f.writer(vec![
        Rule {
            operation: Operation::Read,
            call: 1,
            fault: Fault::CorruptRead,
        },
        Rule {
            operation: Operation::Write,
            call: 2,
            fault: Fault::Error(error(StorageErrorKind::Authentication)),
        },
    ]);
    let err = crate::storage::upload_one_data_shard(&writer, &f.source, &f.plan.shards[0], 5)
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<StorageError>().unwrap().kind(),
        StorageErrorKind::CorruptData
    );
}

#[test]
fn operational_probe_error_never_authorizes_overwrite() {
    let f = Fixture::new(false);
    let p = &f.plan.shards[0];
    f.seed(&p.object, b"XXXX");
    let writer = f.writer(vec![Rule {
        operation: Operation::Stat,
        call: 1,
        fault: Fault::Error(error(StorageErrorKind::Authentication)),
    }]);
    assert!(crate::storage::upload_one_data_shard(&writer, &f.source, p, 3).is_err());
    assert_eq!(f.bytes(&p.object), b"XXXX");
}

#[test]
fn journal_revalidates_source_identity_and_preserves_state_on_operational_error() {
    let f = Fixture::new(false);
    let path = f.temp.path().join("journal");
    let manifest = f.manifest(&f.writer(vec![]));
    let mut journal = crate::journal::load_or_create_upload_journal(&path, &f.plan).unwrap();
    for shard in manifest.shards {
        journal.completed.insert(shard.index, shard);
    }
    let before = serde_json::to_vec(&journal).unwrap();
    let writer = f.writer(vec![Rule {
        operation: Operation::Stat,
        call: 2,
        fault: Fault::Error(error(StorageErrorKind::Timeout)),
    }]);
    assert!(
        crate::journal::validate_upload_journal(&writer, &f.source, &f.plan, &mut journal).is_err()
    );
    assert_eq!(serde_json::to_vec(&journal).unwrap(), before);
    journal.completed.get_mut(&1).unwrap().offset += 1;
    fs::write(&f.source, b"ZBCDEFGHI").unwrap();
    assert_eq!(
        crate::journal::validate_upload_journal(
            &f.writer(vec![]),
            &f.source,
            &f.plan,
            &mut journal
        )
        .unwrap(),
        2
    );
    assert_eq!(
        journal.completed.keys().copied().collect::<Vec<_>>(),
        vec![2]
    );
}

#[test]
fn captured_source_is_stable_after_original_changes_and_expected_hash_is_enforced() {
    let f = Fixture::new(false);
    let snapshot = super::source::UploadSource::capture(&f.source, 9).unwrap();
    fs::write(&f.source, b"XXXXXXXXX").unwrap();
    assert_eq!(fs::read(snapshot.path()).unwrap(), b"ABCDEFGHI");
    // A sealed source is read in place, without a copy.
    let sealed = super::source::UploadSource::sealed(&f.source, 9).unwrap();
    assert_eq!(sealed.path(), f.source);
    assert!(super::source::UploadSource::sealed(&f.source, 8).is_err());
    let shard = shard_from_plan(
        &f.plan.shards[0],
        blake3::hash(b"ABCD").to_hex().to_string(),
    );
    assert!(f
        .writer(vec![])
        .write_file(&f.source, 0, &shard, 2)
        .is_err());
    assert!(f
        .memory
        .stat(&OperationContext::none(), f.bindings[&shard.object].key())
        .is_err());
    f.writer(vec![])
        .write_file(&snapshot.path(), 0, &shard, 2)
        .unwrap();
}

#[test]
fn repair_is_injected_verified_and_dry_run_does_not_mutate() {
    let f = Fixture::new(true);
    let manifest = f.manifest(&f.writer(vec![]));
    let bad = &manifest.shards[0];
    f.seed(&bad.object, b"XXXX");
    let writer = f.writer(vec![]);
    let (_, probes) =
        crate::maintenance::scan_manifest_with_storage(writer.reader(), &manifest, true, 1)
            .unwrap();
    assert_eq!(
        crate::maintenance::repair_manifest_with_storage(
            &writer, &manifest, &probes, 2, true, None
        )
        .unwrap(),
        1
    );
    assert_eq!(f.bytes(&bad.object), b"XXXX");
    assert_eq!(
        crate::maintenance::repair_manifest_with_storage(
            &writer, &manifest, &probes, 2, false, None
        )
        .unwrap(),
        1
    );
    assert_eq!(f.bytes(&bad.object), b"ABCD");
}

#[test]
fn migration_replica_failure_retains_all_source_shards() {
    let f = Fixture::new(false);
    let manifest = f.manifest(&f.writer(vec![]));
    let count = manifest.shards.iter().filter(|s| s.remote == "a:").count();
    let writer = f.writer(vec![Rule {
        operation: Operation::Write,
        call: count as u64 + 1,
        fault: Fault::Error(error(StorageErrorKind::Authentication)),
    }]);
    let output = f.temp.path().join("migrated.json");
    assert!(crate::provider::drain_manifest_with_storage(
        &writer, &manifest, "a:", "c:", &output, 1, 2, false, true, false
    )
    .is_err());
    assert!(output.exists()); // Existing local-publication-before-replicas semantics.
    for shard in &manifest.shards {
        f.writer(vec![]).reader().verify(shard, true).unwrap();
    }
    // Replicas are written concurrently, so the faulted first manifest write may
    // land on either replica remote; exactly that one is missing, the other
    // finished before the error was returned.
    let missing = ["b:", "c:"]
        .iter()
        .filter(|remote| {
            f.memory
                .stat(
                    &OperationContext::none(),
                    f.bindings[&remote_join(remote, "archive/manifest.json")].key(),
                )
                .is_err()
        })
        .count();
    assert_eq!(missing, 1);
}

#[test]
fn destructive_drain_rejects_virtual_archives_before_any_copy() {
    let f = Fixture::new(false);
    let mut manifest = f.manifest(&f.writer(vec![]));
    {
        manifest.archive_id = format!("virtual-{}", "a".repeat(64));
        let output = f.temp.path().join("must-not-publish.json");
        let error = crate::provider::drain_manifest_with_storage(
            &f.writer(vec![]),
            &manifest,
            "a:",
            "c:",
            &output,
            1,
            2,
            false,
            true,
            false,
        )
        .unwrap_err();
        assert!(error.to_string().contains("immutable shared revisions"));
        assert!(!output.exists());
        for shard in &manifest.shards {
            f.writer(vec![]).reader().verify(shard, true).unwrap();
        }
    }
}

#[test]
fn migration_copy_failure_never_publishes_or_deletes_and_dry_run_is_read_only() {
    let f = Fixture::new(false);
    let manifest = f.manifest(&f.writer(vec![]));
    let writer = f.writer(vec![Rule {
        operation: Operation::Write,
        call: 1,
        fault: Fault::Error(error(StorageErrorKind::Authentication)),
    }]);
    let output = f.temp.path().join("migrated.json");
    crate::provider::drain_manifest_with_storage(
        &writer, &manifest, "a:", "c:", &output, 1, 1, true, true, false,
    )
    .unwrap();
    assert!(!output.exists());
    assert!(crate::provider::drain_manifest_with_storage(
        &writer, &manifest, "a:", "c:", &output, 1, 1, false, true, false
    )
    .is_err());
    assert!(!output.exists());
    for shard in &manifest.shards {
        f.writer(vec![]).reader().verify(shard, true).unwrap();
    }
}

#[test]
fn successful_migration_verifies_replicas_before_deleting_sources() {
    let f = Fixture::new(false);
    let manifest = f.manifest(&f.writer(vec![]));
    let output = f.temp.path().join("migrated.json");
    let writer = f.writer(vec![]);
    let updated = crate::provider::drain_manifest_with_storage(
        &writer, &manifest, "a:", "c:", &output, 1, 1, false, true, false,
    )
    .unwrap();
    for shard in &updated.shards {
        writer.reader().verify(shard, true).unwrap();
    }
    for shard in manifest.shards.iter().filter(|s| s.remote == "a:") {
        assert!(f
            .memory
            .stat(&OperationContext::none(), f.bindings[&shard.object].key())
            .is_err());
    }
    for remote in ["b:", "c:"] {
        let replica: Manifest =
            serde_json::from_slice(&f.bytes(&remote_join(remote, "archive/manifest.json")))
                .unwrap();
        assert_eq!(
            serde_json::to_vec(&replica).unwrap(),
            serde_json::to_vec(&updated).unwrap()
        );
    }
}

#[test]
fn put_command_core_writes_verified_archive_and_can_rebuild_changed_source() {
    let mut f = Fixture::new(false);
    f.bind("a:archive/shards/00000000.bin");
    let writer = f.writer(vec![]);
    for bytes in [b"ABCDEFGHI", b"123456789"] {
        fs::write(&f.source, bytes).unwrap();
        crate::commands::put_with_storage(
            &writer,
            "no-rclone",
            &f.source,
            vec!["a:".into()],
            1,
            1,
            Placement::RoundRobin,
            2,
            2,
            0,
            Some("archive".into()),
            None,
        )
        .unwrap();
        let local = crate::utils::append_suffix(&f.source, ".rpool.json");
        let manifest: Manifest = crate::utils::read_json(&local).unwrap();
        assert_eq!(
            manifest.shards[0].blake3,
            hash_file_range(&f.source, 0, 9).unwrap()
        );
        writer.reader().verify(&manifest.shards[0], true).unwrap();
        assert!(!crate::utils::append_suffix(&f.source, ".rpool.upload.state.json").exists());
    }
}

#[test]
fn command_dry_runs_preserve_local_integrity_snapshot_and_remote_bytes() {
    let f = Fixture::new(true);
    let writer = f.writer(vec![]);
    let manifest = f.manifest(&writer);
    let local = f.temp.path().join("manifest.json");
    fs::write(&local, serde_json::to_vec(&manifest).unwrap()).unwrap();
    f.seed(&manifest.shards[0].object, b"XXXX");
    let snapshot_path = crate::config::integrity_snapshot_path().unwrap();
    let before = fs::read(&snapshot_path).ok();
    crate::commands::repair_with_storage(
        &writer,
        local.to_str().unwrap(),
        true,
        1,
        1,
        true,
        vec![],
    )
    .unwrap();
    crate::commands::scrub_with_storage(
        &writer,
        local.to_str().unwrap(),
        false,
        true,
        true,
        1,
        1,
        false,
    )
    .unwrap();
    assert_eq!(fs::read(&snapshot_path).ok(), before);
    assert_eq!(f.bytes(&manifest.shards[0].object), b"XXXX");
}

#[test]
fn repair_readback_corruption_is_not_success() {
    let f = Fixture::new(true);
    let manifest = f.manifest(&f.writer(vec![]));
    f.seed(&manifest.shards[0].object, b"XXXX");
    let (_, probes) = crate::maintenance::scan_manifest_with_storage(
        f.writer(vec![]).reader(),
        &manifest,
        true,
        1,
    )
    .unwrap();
    // Two healthy downloads, corrupted existing destination check, then readback.
    let writer = f.writer(vec![Rule {
        operation: Operation::Read,
        call: 4,
        fault: Fault::CorruptRead,
    }]);
    let err = crate::maintenance::repair_manifest_with_storage(
        &writer, &manifest, &probes, 1, false, None,
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<StorageError>().unwrap().kind(),
        StorageErrorKind::CorruptData
    );
}

#[test]
fn migration_replica_readback_failure_preserves_sources() {
    let f = Fixture::new(false);
    let manifest = f.manifest(&f.writer(vec![]));
    // Two copies: source + destination readback + caller verify, then replica readback.
    let writer = f.writer(vec![Rule {
        operation: Operation::Read,
        call: 7,
        fault: Fault::CorruptRead,
    }]);
    let err = crate::provider::drain_manifest_with_storage(
        &writer,
        &manifest,
        "a:",
        "c:",
        &f.temp.path().join("out"),
        1,
        1,
        false,
        true,
        false,
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<StorageError>().unwrap().kind(),
        StorageErrorKind::CorruptData
    );
    for shard in &manifest.shards {
        f.writer(vec![]).reader().verify(shard, true).unwrap();
    }
}

#[test]
fn failed_put_does_not_publish_manifest_or_mark_unverified_data_complete() {
    let f = Fixture::new(false);
    let writer = f.writer(vec![Rule {
        operation: Operation::Read,
        call: 1,
        fault: Fault::CorruptRead,
    }]);
    assert!(crate::commands::put_with_storage(
        &writer,
        "no-rclone",
        &f.source,
        vec!["a:".into()],
        1,
        1,
        Placement::RoundRobin,
        1,
        2,
        0,
        Some("archive".into()),
        None
    )
    .is_err());
    let local = crate::utils::append_suffix(&f.source, ".rpool.json");
    assert!(!local.exists());
    let journal: UploadJournal = crate::utils::read_json(&crate::utils::append_suffix(
        &f.source,
        ".rpool.upload.state.json",
    ))
    .unwrap();
    assert!(journal.completed.is_empty());
    assert!(f
        .memory
        .stat(
            &OperationContext::none(),
            f.bindings["a:archive/manifest.json"].key()
        )
        .is_err());
}

#[test]
fn interrupted_put_resumes_changed_source_consistently() {
    let f = Fixture::new(false);
    let writer = f.writer(vec![Rule {
        operation: Operation::Write,
        call: 2,
        fault: Fault::Error(error(StorageErrorKind::Authentication)),
    }]);
    assert!(crate::commands::put_with_storage(
        &writer,
        "no-rclone",
        &f.source,
        vec!["a:".into()],
        1,
        1,
        Placement::RoundRobin,
        1,
        2,
        0,
        Some("archive".into()),
        None
    )
    .is_err());
    let journal_path = crate::utils::append_suffix(&f.source, ".rpool.upload.state.json");
    let journal: UploadJournal = crate::utils::read_json(&journal_path).unwrap();
    assert_eq!(journal.completed.len(), 1);
    fs::write(&f.source, b"123456789").unwrap();
    crate::commands::put_with_storage(
        &f.writer(vec![]),
        "no-rclone",
        &f.source,
        vec!["a:".into()],
        1,
        1,
        Placement::RoundRobin,
        1,
        2,
        0,
        Some("archive".into()),
        None,
    )
    .unwrap();
    assert_eq!(f.bytes("a:archive/shards/00000000.bin"), b"123456789");
    assert!(!journal_path.exists());
}

#[test]
fn copy_between_distinct_backends_moves_verified_logical_bytes() {
    let f = Fixture::new(false);
    let p = &f.plan.shards[0];
    f.seed(&p.object, b"ABCD");
    let other = Arc::new(MemoryBackend::new(BackendId::new("other").unwrap()));
    let target_key = ObjectKey::new("destination").unwrap();
    let mut bindings = f.bindings.clone();
    bindings.insert(
        "other:target".into(),
        ObjectRef::new(other.id(), target_key.clone()),
    );
    let mut registry = BackendRegistry::new();
    registry.register(f.memory.clone()).unwrap();
    registry.register(other.clone()).unwrap();
    let writer = StorageWriter::synthetic(StorageReader::from_registry(
        registry,
        bindings,
        OperationContext::none(),
    ));
    let shard = shard_from_plan(p, blake3::hash(b"ABCD").to_hex().to_string());
    writer.copy_verified(&shard, "other:target", 1).unwrap();
    assert_eq!(
        other
            .read_all(&OperationContext::none(), &target_key, None)
            .unwrap(),
        b"ABCD"
    );
    assert_eq!(f.bytes(&p.object), b"ABCD");
}

#[test]
fn multi_group_scheduled_upload_and_two_shard_recovery_roundtrip() {
    let mut f = Fixture::new(false);
    let bytes: Vec<u8> = (0..5 * 1024 * 1024 + 19).map(|i| (i % 251) as u8).collect();
    fs::write(&f.source, &bytes).unwrap();
    let remotes = vec!["a:".into(), "b:".into(), "c:".into()];
    f.plan = build_upload_plan(
        "no-rclone",
        bytes.len() as u64,
        1024 * 1024,
        "archive".into(),
        remotes.clone(),
        Placement::RoundRobin,
        Some(Coding {
            algorithm: RS_ALGORITHM.into(),
            data_shards: 2,
            parity_shards: 2,
            stripe_size: EC_STRIPE_SIZE,
        }),
    )
    .unwrap();
    for shard in f.plan.shards.clone() {
        f.bind(&shard.object);
    }
    let writer = f.writer(vec![]);
    crate::commands::put_with_storage(
        &writer,
        "no-rclone",
        &f.source,
        remotes,
        1,
        4,
        Placement::RoundRobin,
        2,
        2,
        2,
        Some("archive".into()),
        None,
    )
    .unwrap();
    let manifest_path = crate::utils::append_suffix(&f.source, ".rpool.json");
    let manifest: Manifest = crate::utils::read_json(&manifest_path).unwrap();
    assert_eq!(manifest.shards.len(), 12);
    for shard in manifest
        .shards
        .iter()
        .filter(|s| s.kind == ShardKind::Data && s.group == 0)
    {
        f.memory
            .delete(&OperationContext::none(), f.bindings[&shard.object].key())
            .unwrap();
    }
    let restored = f.temp.path().join("restored");
    crate::commands::get_with_storage(
        writer.reader(),
        manifest_path.to_str().unwrap(),
        &restored,
        4,
        2,
    )
    .unwrap();
    assert_eq!(fs::read(restored).unwrap(), bytes);
}

#[test]
fn scheduler_never_retries_acknowledged_upload_after_readback_timeout() {
    let f = Fixture::new(false);
    let writer = f.writer(vec![Rule {
        operation: Operation::Read,
        call: 1,
        fault: Fault::Error(StorageError::Timeout {
            detail: "readback".into(),
        }),
    }]);
    let error = crate::storage::upload_one_data_shard(&writer, &f.source, &f.plan.shards[0], 1)
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<StorageError>().unwrap().kind(),
        StorageErrorKind::Timeout
    );
    assert!(super::writer::upload_retry(&error, 1).is_none());
}

#[test]
fn backup_claim_refuses_absent_after_uncertain_write_but_adopts_late_exact_bytes() {
    let f = Fixture::new(false);
    let shard = &f.plan.shards[0];
    let claims = Arc::new(Mutex::new(BTreeSet::new()));
    let setup = |rules| {
        let claims = Arc::clone(&claims);
        f.writer(rules)
            .with_write_reservations(Arc::new(move |address, _, _| {
                Ok(claims.lock().unwrap().insert(address.to_owned()))
            }))
    };
    let first = setup(vec![Rule {
        operation: Operation::Write,
        call: 1,
        fault: Fault::Error(error(StorageErrorKind::Timeout)),
    }]);
    let failure = crate::storage::upload_one_data_shard(&first, &f.source, shard, 3).unwrap_err();
    assert!(super::writer::upload_retry(&failure, 1).is_none());
    // The first request had no visible effect yet. With no positive observation
    // the second call must not send a write, even after a successful stat call.
    let retry = setup(vec![]);
    assert!(crate::storage::upload_one_data_shard(&retry, &f.source, shard, 3).is_err());
    assert!(retry.reader().stat(&shard.object).is_err());
    f.seed(&shard.object, b"ABCD");
    crate::storage::upload_one_data_shard(&retry, &f.source, shard, 3).unwrap();
    assert_eq!(claims.lock().unwrap().len(), 1);
    assert_eq!(f.bytes(&shard.object), b"ABCD");
}

#[test]
fn backup_manifest_replication_reconciles_matching_partial_ack_without_replacement() {
    let f = Fixture::new(false);
    let manifest = f.manifest(&f.writer(vec![]));
    let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    let a = "a:archive/manifest.json";
    let b = "b:archive/manifest.json";
    let targets = vec!["a:".to_owned(), "b:".to_owned()];
    let claims = Arc::new(Mutex::new(BTreeSet::from([a.to_owned()])));
    f.seed(a, &bytes);
    let setup = |rules| {
        let claims = Arc::clone(&claims);
        f.writer(rules)
            .with_write_reservations(Arc::new(move |address, _, _| {
                Ok(claims.lock().unwrap().insert(address.to_owned()))
            }))
    };
    let first = setup(vec![Rule {
        operation: Operation::Write,
        call: 1,
        fault: Fault::LoseResponse(None),
    }]);
    assert!(
        crate::manifest::replicate_manifest_bytes_with_storage(&first, &bytes, &targets, 2)
            .is_err()
    );
    assert_eq!(f.bytes(a), bytes);
    assert_eq!(f.bytes(b), bytes);
    let retry = setup(vec![Rule {
        operation: Operation::Write,
        call: 1,
        fault: Fault::Error(error(StorageErrorKind::Authentication)),
    }]);
    crate::manifest::replicate_manifest_bytes_with_storage(&retry, &bytes, &targets, 2).unwrap();
    assert_eq!(claims.lock().unwrap().len(), 2);
    let mut different = manifest;
    different.created_unix += 1;
    assert!(
        crate::manifest::replicate_manifest_with_storage(&retry, &different, &targets, 1).is_err()
    );
    assert_eq!(f.bytes(a), bytes);
    assert_eq!(f.bytes(b), bytes);
}

#[test]
fn strict_backup_uses_fixed_routes_and_refuses_blind_replacement() {
    assert!(StorageWriter::strict_backup(
        StorageReader::rclone("no-rclone"),
        Arc::new(|_, _, _| Ok(true))
    )
    .is_err());
    use std::sync::atomic::{AtomicUsize, Ordering};
    let object = "test:archive/blob";
    let id = BackendId::new("strict-backup-test").unwrap();
    let memory = Arc::new(MemoryBackend::new(id));
    let backend: Arc<dyn StorageBackend> = memory.clone();
    let reader =
        StorageReader::with_fixed_routes([(String::from("test"), backend)].into()).unwrap();
    let issued = Arc::new(AtomicUsize::new(0));
    let count = issued.clone();
    let writer = StorageWriter::strict_backup(
        reader,
        Arc::new(move |_, _, _| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        }),
    )
    .unwrap();
    assert!(writer.ensure_destination("other:").is_err());
    assert!(writer
        .write_bytes("other:archive/blob", b"other", 4)
        .is_err());
    writer.write_bytes(object, b"original", 3).unwrap();
    writer.write_bytes(object, b"original", 3).unwrap();
    assert!(writer.write_bytes(object, b"tampered", 3).is_err());
    assert!(writer.delete(object).is_err());
    assert_eq!(issued.load(Ordering::SeqCst), 1);
    assert_eq!(writer.reader().read_metadata(object).unwrap(), b"original");
    // The ordinary metadata optimization cannot bypass the backup journal.
    let record = "test:archive/events/one.json";
    writer.write_shared_record(record, b"record").unwrap();
    writer.write_shared_record(record, b"record").unwrap();
    assert!(writer.write_shared_record(record, b"change").is_err());
    assert_eq!(issued.load(Ordering::SeqCst), 2);
    assert_eq!(writer.reader().read_metadata(record).unwrap(), b"record");

    let marked = writer.with_dispatch_journal(
        Arc::new(|_, _, _| bail!("invalid dispatch marker")),
        Arc::new(|_, _, _| panic!("must not dispatch")),
    );
    assert!(marked.write_shared_record(record, b"record").unwrap_err().to_string().contains("invalid dispatch marker"));

    let backend: Arc<dyn StorageBackend> = memory;
    let reader =
        StorageReader::with_fixed_routes([(String::from("test"), backend)].into()).unwrap();
    let pending = StorageWriter::fixed_backup(reader)
        .unwrap()
        .with_dispatch_journal(
            Arc::new(|_, _, _| Ok(true)),
            Arc::new(|_, _, _| panic!("marked absent object must never be restaged or dispatched")),
        );
    let missing = "test:archive/absent-marked";
    assert!(pending.write_shared_record(missing, b"cannot replay").is_err());
    let error = pending
        .write_bytes(missing, b"cannot replay", 4)
        .unwrap_err();
    assert!(format!("{error:#}").contains("no rewrite sent"));
    assert!(pending
        .reader()
        .read_optional_metadata(missing)
        .unwrap()
        .is_none());
}
