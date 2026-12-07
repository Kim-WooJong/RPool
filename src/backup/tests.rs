use super::model::{self, Blob, Entry, Snapshot};

#[test]
fn snapshot_rejects_paths_that_are_not_a_portable_tree() {
    let job = "fixture";
    let id = model::new_snapshot_id(job).unwrap();
    for paths in [
        vec!["../escape"],
        vec!["CON"],
        vec!["sub/file"],
        vec!["Sub", "sub"],
        vec!["a\\b"],
    ] {
        let snapshot = Snapshot {
            version: 1,
            job: job.into(),
            id: id.clone(),
            entries: paths
                .into_iter()
                .map(|path| (path.into(), Entry::Directory))
                .collect(),
        };
        assert!(
            model::validate(&snapshot, job, &id).is_err(),
            "{:?}",
            snapshot.entries
        );
    }
}

#[test]
fn snapshot_blob_reference_has_consistent_content() {
    let job = "fixture";
    let id = model::new_snapshot_id(job).unwrap();
    let archive = model::new_blob_id().unwrap();
    let blob = Blob {
        archive: Some(archive),
        size: 3,
        hash: blake3::hash(b"yes").to_hex().to_string(),
    };
    let mut snapshot = Snapshot {
        version: 1,
        job: job.into(),
        id: id.clone(),
        entries: [
            ("sub".into(), Entry::Directory),
            ("sub/first".into(), Entry::File(blob.clone())),
            ("sub/other".into(), Entry::File(blob.clone())),
        ]
        .into(),
    };
    model::validate(&snapshot, job, &id).unwrap();
    snapshot
        .entries
        .insert("conflict".into(), Entry::File(Blob { size: 4, ..blob }));
    assert!(model::validate(&snapshot, job, &id).is_err());
}

#[test]
fn migration_recognizes_stable_backup_names_only() {
    let index = model::new_snapshot_id("pc-documents").unwrap();
    let blob = model::new_blob_id().unwrap();
    assert!(super::is_backup_archive_name(&index));
    assert!(super::is_backup_archive_name(&blob));
    for unrelated in [
        "ordinary-file",
        "migrate-1234567890abcdef12345678",
        "bki-v1-job-bad",
    ] {
        assert!(!super::is_backup_archive_name(unrelated));
    }
}
