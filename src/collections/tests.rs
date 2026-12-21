//! End to end over the installed rclone with local crypt remotes only (no
//! cloud, no OS mount, no gateway): two encrypted replicas and two PCs, each
//! with its own RPOOL_CONFIG_DIR and rclone config copy. One original is
//! seeded through the ordinary drive upload (put_sealed_with_storage) and its
//! v6 event (SharedTransport); classifications then reference that original.
//! Run alone: cargo test --bin rpool collections::tests -- --ignored --test-threads=1
mod file_links;
use super::{load, Member, Preview, View};

fn add(rclone: &str, pool: &str, label: &str, path: &str, revision: &str) -> anyhow::Result<View> {
    super::add(
        rclone,
        pool,
        &load(rclone, pool)?.scope,
        label,
        path,
        revision,
    )
}
fn remove(rclone: &str, pool: &str, member: Member) -> anyhow::Result<View> {
    super::remove(rclone, pool, &load(rclone, pool)?.scope, member)
}
fn preview(rclone: &str, pool: &str, member: Member) -> anyhow::Result<Preview> {
    super::preview(rclone, pool, &load(rclone, pool)?.scope, member)
}
fn repair(rclone: &str, pool: &str) -> anyhow::Result<View> {
    super::repair(rclone, pool, &load(rclone, pool)?.scope)
}
use crate::mount::history_bridge::{Revision, VirtualDrive};
use crate::prelude::*;

const POOL: &str = "collections-local";
const ORIGINAL: &str = "Docs/report.txt";
const TEXT: &str = "original classified bytes\n";
const WORK: &str = "업무 Work";
const FAMILY: &str = "Family";

fn rclone() -> String {
    std::env::var("RPOOL_TEST_RCLONE").unwrap_or_else(|_| {
        if cfg!(target_os = "macos") {
            "/opt/homebrew/bin/rclone"
        } else {
            // Windows resolves rclone.exe from PATH.
            "rclone"
        }
        .into()
    })
}

/// One PC: its own config directory and its own copy of the rclone config.
struct Pc {
    config: PathBuf,
    rclone_conf: PathBuf,
}

impl Pc {
    /// Makes this PC current. Ignored test, run single-threaded: nothing else
    /// reads these variables.
    fn activate(&self) {
        std::env::set_var("RCLONE_CONFIG", &self.rclone_conf);
        std::env::set_var("RPOOL_CONFIG_DIR", &self.config);
    }
}

/// Two local backends wrapped by crypt (c1:, c2:), the same keys on both PCs,
/// and the pool defined separately in each PC's config directory.
fn setup(temp: &Path, rclone: &str) -> (Pc, Pc) {
    let mut text = String::new();
    for i in 1..=2 {
        let data = temp.join(format!("data{i}"));
        fs::create_dir_all(&data).unwrap();
        let out = std::process::Command::new(rclone)
            .args(["obscure", &format!("collections-pw{i}")])
            .output()
            .unwrap();
        assert!(out.status.success(), "rclone obscure failed");
        text.push_str(&format!(
            "[b{i}]\ntype = local\n\n[c{i}]\ntype = crypt\nremote = b{i}:{}\npassword = {}\n\n",
            data.display(),
            String::from_utf8(out.stdout).unwrap().trim()
        ));
    }
    let pc = |name: &str| {
        let home = temp.join(name);
        let config = home.join("config");
        fs::create_dir_all(&config).unwrap();
        let rclone_conf = home.join("rclone.conf");
        fs::write(&rclone_conf, &text).unwrap();
        let pc = Pc {
            config,
            rclone_conf,
        };
        pc.activate();
        crate::storage::admin::domains::update(
            &["b1=a1".into(), "b2=a2".into()],
            &["b1=g1".into(), "b2=g2".into()],
        )
        .unwrap();
        let mut store = crate::pool::load_pool_store().unwrap();
        store.pools.insert(
            POOL.to_string(),
            PoolDefinition {
                remotes: vec!["c1:".into(), "c2:".into()],
                shard_size: crate::models::shard_size::ShardSize::from_mib(1).unwrap(),
                data_shards: 1,
                parity_shards: 1,
                native_crypt: std::env::var_os("RPOOL_TEST_NATIVE_COLLECTIONS").is_some(),
                ..PoolDefinition::default()
            },
        );
        crate::pool::save_pool_store(&store).unwrap();
        pc
    };
    (pc("pc-a"), pc("pc-b"))
}

fn open(rclone: &str, root: &Path, worker: &str) -> VirtualDrive {
    let drive = VirtualDrive::open(rclone, POOL, root, worker, 64 << 20).unwrap();
    fs::write(root.join("pool-worker.json"), format!("\"{worker}\"")).unwrap();
    drive
}

/// Seals and publishes one file through the drive's ordinary upload and
/// pool-sync event path; returns the new revision id.
fn write(drive: &VirtualDrive, path: &str, bytes: &[u8]) -> String {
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
    drive.view().unwrap()[path].id().to_owned()
}

fn read(drive: &VirtualDrive, path: &str) -> (String, Vec<u8>) {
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
    (revision.id().to_owned(), bytes)
}

/// PC-A publishes the original; returns its revision id.
fn seed(rclone: &str, workspace: &Path) -> String {
    let drive = open(rclone, workspace, "PC-A");
    let revision = write(&drive, ORIGINAL, TEXT.as_bytes());
    drop(drive);
    revision
}

/// Every stored (encrypted) object of both replicas, by path below temp.
fn replica_objects(temp: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for i in 1..=2 {
        let mut stack = vec![temp.join(format!("data{i}"))];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    stack.push(path);
                } else {
                    let bytes = fs::read(&path).unwrap();
                    out.insert(path.strip_prefix(temp).unwrap().to_path_buf(), bytes);
                }
            }
        }
    }
    out
}

/// Objects present before a collection operation are all still present,
/// byte for byte (the original archive, its v6 event and drive metadata).
fn assert_objects_kept(temp: &Path, before: &BTreeMap<PathBuf, Vec<u8>>, after: &str) {
    let now = replica_objects(temp);
    for (path, bytes) in before {
        assert_eq!(
            now.get(path),
            Some(bytes),
            "{after} changed or removed object {}",
            path.display()
        );
    }
}

/// The pool's ordinary drive listing (cloud, no workspace) has only the
/// original file and its folder: classifications never enter the drive tree.
fn assert_drive_only_original(rclone: &str) {
    let listing = crate::pool::browse::browse(rclone, POOL).unwrap();
    assert_eq!(listing.mode, "v6");
    let entries: Vec<_> = listing
        .entries
        .iter()
        .map(|e| (e.path.as_str(), e.is_dir, e.size))
        .collect();
    assert_eq!(
        entries,
        [("Docs", true, 0), (ORIGINAL, false, TEXT.len() as u64)],
        "{listing:?}"
    );
}

fn member(collection: &str, revision: &str) -> Member {
    Member {
        collection: collection.into(),
        revision: revision.into(),
    }
}

/// (collection, revision, current drive path) of every entry; asserts a complete view.
fn entries(view: &View) -> BTreeSet<(String, String, Option<String>)> {
    assert_eq!(view.pending, 0);
    view.entries
        .iter()
        .map(|e| {
            (
                e.member.collection.clone(),
                e.member.revision.clone(),
                e.path.clone(),
            )
        })
        .collect()
}

fn entry(collection: &str, revision: &str, path: Option<&str>) -> (String, String, Option<String>) {
    (collection.into(), revision.into(), path.map(Into::into))
}

/// A verified preview of the member shows exactly the original bytes.
fn assert_preview(rclone: &str, collection: &str, revision: &str) {
    let shown = preview(rclone, POOL, member(collection, revision)).unwrap();
    assert_eq!(shown.path, ORIGINAL);
    assert_eq!(shown.size, TEXT.len() as u64);
    assert_eq!(shown.text.as_deref(), Some(TEXT), "{collection}");
}

fn error_text<T>(result: Result<T>) -> String {
    match result {
        Ok(_) => panic!("operation unexpectedly succeeded"),
        Err(error) => format!("{error:#}"),
    }
}

/// The review is metadata-only, changes shared labels only on explicit apply,
/// and never silently retargets a file changed while the operator was reading.
#[test]
#[ignore = "isolated local crypt replicas and per-process configuration only"]
fn organizer_review_and_scoped_apply_across_profiles() {
    use super::organize::{apply, plan, By, Problem, Query};
    let tool = rclone();
    let root = tempfile::tempdir_in(crate::drive_history::export_local::user_temp_dir().unwrap()).unwrap();
    let temp = root.path();
    let (a, b) = setup(temp, &tool);
    a.activate();
    let drive = open(&tool, &temp.join("pc-a/workspace"), "PC-A");
    let original = write(&drive, ORIGINAL, TEXT.as_bytes());
    let other = write(&drive, "Docs/talk.PPTX", b"group two");
    write(&drive, "Docs/secret.pdf", b"withheld");
    write(&drive, "Docs2/other.pdf", b"different folder");
    let q = Query {pool: POOL.into(), folder: "Docs".into(), ..Query::default()};
    let before = replica_objects(temp);
    let first = plan(&tool,&q).unwrap();
    assert_eq!(first.rows.len(),2);
    assert_eq!(first.held,1);
    assert_eq!(first.rows[0].revision,original);
    assert_eq!(first.rows[1].revision,other);
    assert!(matches!(apply(&tool,&q,&first.id,&[]), Err(Problem::Selection)));
    let changed = Query { extension:Some("txt".into()), ..q.clone() };
    assert!(matches!(apply(&tool,&changed,&first.id,&[1]),Err(Problem::Stale)));
    b.activate();
    assert!(matches!(apply(&tool,&q,&first.id,&[1]),Err(Problem::Stale)));
    a.activate();
    assert_eq!(replica_objects(temp), before);
    let outcome=apply(&tool,&q,&first.id,&[1]).unwrap();
    assert_eq!(outcome.confirmed,vec![1]);
    assert!(outcome.uncertain.is_none() && outcome.remaining.is_empty() && !outcome.moved);
    assert!(matches!(apply(&tool,&q,&first.id,&[1]),Err(Problem::Stale)));
    assert_objects_kept(temp,&before,"organizer label");
    b.activate();
    assert_eq!(entries(&load(&tool,POOL).unwrap()),BTreeSet::from([entry("문서",&original,Some(ORIGINAL))]));
    a.activate();
    let second = plan(&tool,&q).unwrap();
    assert_eq!((second.rows.len(),second.already),(1,1));
    write(&drive,"Docs/talk.PPTX", b"group six");
    assert!(matches!(apply(&tool,&q,&second.id,&[1]),Err(Problem::Stale)));
    assert_eq!(read(&drive,ORIGINAL).1,TEXT.as_bytes());
    assert_eq!(read(&drive,"Docs/talk.PPTX").1,b"group six");

    let path = "Docs/Orion/2025-meeting.md";
    let text = b"Meeting agenda and decisions\n";
    let id = write(&drive, path, text);
    let mut scoped = Query { recursive:true, extension:Some("md".into()), by:By::Project, ..q.clone() };
    let project = plan(&tool, &scoped).unwrap();
    assert_eq!(project.rows.len(),1);
    assert_eq!(project.rows[0].label.as_deref(),Some("프로젝트 Orion"));
    scoped.by = By::Year;
    assert!(matches!(apply(&tool,&scoped,&project.id,&[1]),Err(Problem::Stale)));
    let year = plan(&tool, &scoped).unwrap();
    assert_eq!(year.rows[0].label.as_deref(),Some("연도 2025"));
    assert_eq!(apply(&tool,&scoped,&year.id,&[1]).unwrap().confirmed, [1]);
    b.activate();
    assert!(entries(&load(&tool,POOL).unwrap()).contains(&entry("연도 2025",&id,Some(path))));
    a.activate();
    assert_eq!(read(&drive,path).1,text);
}

#[test]
#[ignore = "requires rclone; sets process environment"]
fn two_classifications_share_one_original_across_independent_pcs() {
    let rclone = rclone();
    let temp = tempfile::tempdir().unwrap();
    let temp = temp.path();
    let (pc_a, pc_b) = setup(temp, &rclone);

    // PC-A: one original archive and its v6 event.
    pc_a.activate();
    let ws_a = temp.join("pc-a").join("workspace");
    let revision = seed(&rclone, &ws_a);
    let original = replica_objects(temp);
    assert!(!original.is_empty());
    assert_drive_only_original(&rclone);
    assert!(entries(&load(&rclone, POOL).unwrap()).is_empty());
    let wrong_scope = "0".repeat(64);
    assert!(error_text(super::add(
        &rclone,
        POOL,
        &wrong_scope,
        WORK,
        ORIGINAL,
        &revision
    ))
    .contains("refresh and reselect"));
    assert_eq!(
        replica_objects(temp),
        original,
        "stale selection attempted a write"
    );

    // Two classifications of the same original.
    add(&rclone, POOL, WORK, ORIGINAL, &revision).unwrap();
    let added = add(&rclone, POOL, FAMILY, ORIGINAL, &revision).unwrap();
    let both = BTreeSet::from([
        entry(WORK, &revision, Some(ORIGINAL)),
        entry(FAMILY, &revision, Some(ORIGINAL)),
    ]);
    assert_eq!(entries(&added), both);
    assert_objects_kept(temp, &original, "add");
    assert_eq!(
        replica_objects(temp).len(),
        original.len() + 4,
        "two adds must write only two collection records on each replica"
    );

    // PC-B, independent config and no workspace, observes both from the cloud
    // and verifies the original's bytes through each classification.
    pc_b.activate();
    assert_eq!(entries(&load(&rclone, POOL).unwrap()), both);
    assert_preview(&rclone, WORK, &revision);
    assert_preview(&rclone, FAMILY, &revision);
    assert_drive_only_original(&rclone);

    // PC-B removes one classification; nothing of the original changes.
    let before_remove = replica_objects(temp);
    let removed = remove(&rclone, POOL, member(WORK, &revision)).unwrap();
    let family_only = BTreeSet::from([entry(FAMILY, &revision, Some(ORIGINAL))]);
    assert_eq!(entries(&removed), family_only);
    assert_objects_kept(temp, &original, "remove");
    assert_objects_kept(temp, &before_remove, "remove");
    assert_eq!(
        replica_objects(temp).len(),
        original.len() + 6,
        "remove must append only one collection record on each replica"
    );
    if let Ok(baseline) = std::env::var("RPOOL_TEST_BASELINE_BIN") {
        let output = std::process::Command::new(baseline)
            .args(["--rclone", &rclone, "pool", "browse", "--json", POOL])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "baseline browse failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let listing: crate::pool::browse::PoolBrowse =
            serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            ["Docs", ORIGINAL]
        );
        eprintln!("COLLECTIONS_BASELINE_BROWSE: exact_original_only=true");
    }
    assert!(
        error_text(remove(&rclone, POOL, member(WORK, &revision))).contains("membership changed")
    );

    // PC-A sees the removal, the other classification and the untouched drive.
    pc_a.activate();
    assert_eq!(entries(&load(&rclone, POOL).unwrap()), family_only);
    assert_preview(&rclone, FAMILY, &revision);
    assert!(preview(&rclone, POOL, member(WORK, &revision)).is_err());
    assert_drive_only_original(&rclone);
    let drive = open(&rclone, &ws_a, "PC-A");
    assert_eq!(
        read(&drive, ORIGINAL),
        (revision.clone(), TEXT.as_bytes().to_vec())
    );
    assert_eq!(drive.view().unwrap().len(), 1);
    assert!(drive.state.lock().unwrap().events.contains_key(&revision));
    drop(drive);

    // An explicit add of the removed member observes its tombstone.
    add(&rclone, POOL, WORK, ORIGINAL, &revision).unwrap();
    pc_b.activate();
    assert_eq!(entries(&load(&rclone, POOL).unwrap()), both);

    // The drive file is deleted (tombstone) and recreated with identical bytes
    // at the same path: a new revision. Classifications stay bound to the
    // original revision and are not reattached to the recreate.
    pc_a.activate();
    let drive = open(&rclone, &ws_a, "PC-A");
    let original_event = drive.state.lock().unwrap().events[&revision].clone();
    drop(drive);
    // Seed exact legacy-compatible events directly: this deliberately models
    // the causal tombstone successor, not a writer reopening an old saved base.
    let publish = |event: &crate::mount::history_bridge::Event| {
        let id = event.id().unwrap();
        let bytes = serde_json::to_vec(event).unwrap();
        for root in crate::mount::pool_sync::roots(POOL, &["c1:".into(), "c2:".into()]).unwrap() {
            crate::mount::shared_transport::SharedTransport::new(&rclone, &root)
                .unwrap()
                .publish(&id, &bytes)
                .unwrap();
        }
        id
    };
    let mut deletion = original_event.clone();
    deletion.parents = vec![revision.clone()];
    deletion.content = None;
    let deleted = publish(&deletion);
    pc_b.activate();
    let detached = BTreeSet::from([entry(WORK, &revision, None), entry(FAMILY, &revision, None)]);
    assert_eq!(entries(&load(&rclone, POOL).unwrap()), detached);
    pc_a.activate();
    let mut recreate = original_event;
    recreate.parents = vec![deleted];
    let recreated = publish(&recreate);
    assert_ne!(recreated, revision);

    pc_b.activate();
    assert_eq!(entries(&load(&rclone, POOL).unwrap()), detached);
    assert!(
        error_text(preview(&rclone, POOL, member(FAMILY, &revision)))
            .contains("exact original cannot be verified")
    );
    assert!(error_text(add(&rclone, POOL, FAMILY, ORIGINAL, &revision))
        .contains("published source cannot be verified"));
    assert_drive_only_original(&rclone);

    // Classifying the recreate is a separate, explicit member.
    let before_add = replica_objects(temp);
    let view = add(&rclone, POOL, FAMILY, ORIGINAL, &recreated).unwrap();
    assert_objects_kept(temp, &before_add, "add of the recreate");
    let mut expected = detached.clone();
    expected.insert(entry(FAMILY, &recreated, Some(ORIGINAL)));
    assert_eq!(entries(&view), expected);
    pc_a.activate();
    assert_eq!(entries(&load(&rclone, POOL).unwrap()), expected);
    assert_preview(&rclone, FAMILY, &recreated);
    assert_drive_only_original(&rclone);
}

/// Decrypted paths of the collection records stored on one replica.
fn records_on(rclone: &str, remote: &str) -> BTreeSet<String> {
    let out = std::process::Command::new(rclone)
        .args([
            "lsf",
            "-R",
            "--files-only",
            &format!("{remote}.rpool-sync/collections-v1"),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|line| line.ends_with(".json"))
        .map(Into::into)
        .collect()
}

#[test]
#[ignore = "requires rclone; sets process environment"]
fn a_record_on_one_replica_blocks_changes_until_repaired() {
    let rclone = rclone();
    let temp = tempfile::tempdir().unwrap();
    let temp = temp.path();
    let (pc_a, pc_b) = setup(temp, &rclone);
    pc_a.activate();
    let revision = seed(&rclone, &temp.join("pc-a").join("workspace"));
    add(&rclone, POOL, WORK, ORIGINAL, &revision).unwrap();
    let first = records_on(&rclone, "c2:");
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(records_on(&rclone, "c1:"), first);
    add(&rclone, POOL, FAMILY, ORIGINAL, &revision).unwrap();
    let newest: Vec<_> = records_on(&rclone, "c2:")
        .difference(&first)
        .cloned()
        .collect();
    let [newest] = newest.as_slice() else {
        panic!("one new record expected: {newest:?}")
    };
    let out = std::process::Command::new(&rclone)
        .args([
            "deletefile",
            &format!("c2:.rpool-sync/collections-v1/{newest}"),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // PC-B sees an incomplete set: no partial view and no new changes.
    pc_b.activate();
    let partial = load(&rclone, POOL).unwrap();
    assert!(partial.entries.is_empty());
    assert_eq!(partial.pending, 1);
    for refused in [
        error_text(add(&rclone, POOL, "Other", ORIGINAL, &revision)),
        error_text(remove(&rclone, POOL, member(WORK, &revision))),
        error_text(preview(&rclone, POOL, member(WORK, &revision))),
    ] {
        assert!(
            refused.contains("synchronization is incomplete"),
            "{refused}"
        );
    }

    // Repair copies the exact record to the missing replica.
    let repaired = repair(&rclone, POOL).unwrap();
    let both = BTreeSet::from([
        entry(WORK, &revision, Some(ORIGINAL)),
        entry(FAMILY, &revision, Some(ORIGINAL)),
    ]);
    assert_eq!(entries(&repaired), both);
    assert_eq!(records_on(&rclone, "c2:"), records_on(&rclone, "c1:"));
    pc_a.activate();
    assert_eq!(entries(&load(&rclone, POOL).unwrap()), both);
    assert_preview(&rclone, FAMILY, &revision);
    assert_drive_only_original(&rclone);
}
