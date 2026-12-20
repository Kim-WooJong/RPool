//! File-level resumable backup runs. The published index format is unchanged.
use super::{
    archive::{Catalog, Store},
    load_index, local,
    model::{self, Blob, Entry, Snapshot, INDEX_LIMIT},
    receipts::Receipts,
    run::{Run, State},
    transfer::{checkpoint, Approval},
};
use crate::drive_history::export_local::{identity, LocalRoot};
use anyhow::{ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::atomic::AtomicBool,
    time::{SystemTime, UNIX_EPOCH},
};

fn now_ms() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

/// Inclusive UTC lower bound. The ID is assigned while planning, not when
/// publication finishes; a later resume never changes its timestamp.
#[derive(Clone, Copy)]
struct Cycle {
    since_ms: u64,
}

impl Cycle {
    fn new(since_unix: u64, now: u64) -> Result<Self> {
        let since_ms = since_unix
            .checked_mul(1000)
            .context("--since-unix exceeds the snapshot timestamp range")?;
        ensure!(
            since_ms > 0 && since_ms <= now,
            "--since-unix must be positive and not in the future"
        );
        Ok(Self { since_ms })
    }

    fn covers(self, job: &str, id: &str, now: u64) -> Result<bool> {
        ensure!(model::snapshot_id(job, id), "invalid backup run identity");
        let stamp = id.rsplit('-').nth(1).context("missing snapshot time")?;
        let created = u64::from_str_radix(stamp, 16)?;
        ensure!(
            created > 0 && created <= now && self.since_ms <= now,
            "invalid backup run time or local clock moved backwards"
        );
        Ok(created >= self.since_ms)
    }

    fn needs_successor(self, job: &str, state: &State, now: u64) -> Result<bool> {
        let covered = self.covers(job, &state.id, now)?;
        check_saved_tree(state)?;
        if state.completed {
            index_payload(job, state)?;
        }
        Ok(state.completed && !covered)
    }
}

/// Check the saved entries against the journal's full source fingerprint.
fn check_saved_tree(state: &State) -> Result<()> {
    let tree: BTreeMap<_, _> = state
        .entries
        .iter()
        .map(|(path, entry)| {
            let file = match entry {
                Entry::Directory => None,
                Entry::File(blob) => Some((blob.size, &blob.hash)),
            };
            (path, file)
        })
        .collect();
    ensure!(
        blake3::hash(&serde_json::to_vec(&tree)?).to_hex().as_str() == state.tree_hash,
        "backup run entries differ from the saved source fingerprint"
    );
    Ok(())
}

/// Even a completed journal must match the exact reviewed snapshot and tree.
fn validate_pinned(job: &str, state: &State, expected: &str) -> Result<()> {
    ensure!(state.id == expected, "different active snapshot");
    ensure!(state.version == 2, "strict journal required");
    check_saved_tree(state)?;
    index_payload(job, state)?;
    Ok(())
}

/// Source tree inventory before assigning or using any cloud object names.
pub(super) type Tree = BTreeMap<String, Option<(u64, String)>>;

/// The same canonical tree commitment for native journals and transfer approvals.
pub(super) fn tree_hash(tree: &Tree) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(tree)?).to_hex().to_string())
}

/// Full source fingerprint, not a metadata-only change detector.
pub(super) fn inventory(root: &LocalRoot) -> Result<Tree> {
    inventory_with(root, None, |_| Ok(()))
}

/// Cancellable walk. Admission runs at the entry boundary, before directory
/// descent or byte reads; native callers pass no cancellation and admit all.
pub(super) fn inventory_with(
    root: &LocalRoot,
    cancel: Option<&AtomicBool>,
    admit: impl Fn(&str) -> Result<()>,
) -> Result<Tree> {
    checkpoint(cancel)?;
    let mut tree = Tree::new();
    let mut folded = BTreeSet::new();
    let mut estimate = 0u64;
    local::walk(root, |name, file| {
        checkpoint(cancel)?;
        admit(name)?;
        model::check_path(name)?;
        ensure!(
            folded.insert(name.to_lowercase()),
            "case-colliding source path: {name:?}"
        );
        estimate = estimate.saturating_add(name.len() as u64 + 192);
        ensure!(
            estimate <= INDEX_LIMIT,
            "backup index would exceed its size limit"
        );
        let leaf = file
            .map(|f| local::digest_with_cancel(f, cancel))
            .transpose()?;
        tree.insert(name.to_owned(), leaf);
        Ok(())
    })?;
    checkpoint(cancel)?;
    Ok(tree)
}

/// Derives a run-private blob name from the random snapshot identity and exact content.
pub(super) fn run_blob_id(run_id: &str, size: u64, hash: &str) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"rpool-backup-run-blob-v1\0");
    h.update(run_id.as_bytes());
    h.update(&size.to_le_bytes());
    h.update(hash.as_bytes());
    format!("bkb-v1-{}", &h.finalize().to_hex().as_str()[..32])
}

/// Finds a retained prior file only if its contents and protection shards verify now.
fn retained(store: &Store<'_>, catalog: &Catalog, id: &str, size: u64, hash: &str) -> Result<bool> {
    let direct = store.direct_blob(id, size);
    if let Ok(Some(manifest)) = &direct {
        if store.reusable(manifest, hash)? {
            return Ok(true);
        }
    }
    for manifest in store.moved_blobs(catalog, id, size) {
        if store.reusable(manifest, hash)? {
            return Ok(true);
        }
    }
    direct?;
    Ok(false)
}

/// Assign the complete index tree before writing blobs, and freeze it for a retry.
pub(super) fn plan(
    store: &Store<'_>,
    job: &str,
    root: &LocalRoot,
    tree: &Tree,
    id: String,
) -> Result<(State, Option<String>)> {
    let tree_hash = tree_hash(tree)?;
    let catalog = store.catalog(job, true)?;
    let scratch = local::scratch()?;
    let previous = catalog
        .indices
        .last_key_value()
        .map(|(id, copies)| load_index(store, &scratch, job, id, copies))
        .transpose()?;
    let previous_id = previous.as_ref().map(|snapshot| snapshot.id.clone());
    let known: BTreeMap<(u64, String), String> = previous
        .into_iter()
        .flat_map(|s| s.entries.into_values())
        .filter_map(|entry| match entry {
            Entry::File(Blob {
                archive: Some(id),
                size,
                hash,
            }) => Some(((size, hash), id)),
            _ => None,
        })
        .collect();
    let mut assigned: BTreeMap<(u64, String), String> = BTreeMap::new();
    let mut reused_files = 0;
    let mut entries = BTreeMap::new();
    for (name, actual) in tree {
        checkpoint(store.cancel)?;
        let entry = match actual {
            None => Entry::Directory,
            Some((size, hash)) => {
                let archive = if *size == 0 {
                    None
                } else {
                    let key = (*size, hash.clone());
                    let archive = if let Some(id) = assigned.get(&key) {
                        reused_files += 1;
                        id.clone()
                    } else {
                        let mut selected = run_blob_id(&id, *size, hash);
                        if let Some(retained_id) = known.get(&key) {
                            if retained(store, &catalog, retained_id, *size, hash)? {
                                selected = retained_id.clone();
                                reused_files += 1;
                            }
                        }
                        assigned.insert(key, selected.clone());
                        selected
                    };
                    Some(archive)
                };
                Entry::File(Blob {
                    archive,
                    size: *size,
                    hash: hash.clone(),
                })
            }
        };
        entries.insert(name.clone(), entry);
    }
    let state = State {
        version: store.journal_version(),
        policy: store.policy(&id)?,
        id,
        source_identity: identity(root.directory())?,
        tree_hash,
        entries,
        completed: false,
        reused_files,
        transfer: None,
    };
    Ok((state, previous_id))
}

/// Compare a previously sealed spool or stage just the current file safely.
fn stage(
    file: fs::File,
    path: &Path,
    size: u64,
    hash: &str,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let parent = path.parent().context("backup spool parent missing")?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.file_type().is_file()
                    && meta.len() == size
                    && crate::utils::hash_file_range(path, 0, size)? == hash,
                "saved backup spool differs from frozen source"
            );
            let seen = local::digest_with_cancel(file, cancel)?;
            ensure!(
                seen.0 == size && seen.1 == hash,
                "backup source changed after inventory"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            let seen = local::capture_into(file, temp.as_file_mut(), cancel)?;
            ensure!(
                seen.0 == size && seen.1 == hash,
                "backup source changed after inventory"
            );
            temp.persist_noclobber(path)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Execute or reconcile a single durable backup run without allocating a retry ID.
pub(super) fn execute(
    store: Store<'_>,
    pool: &str,
    job: &str,
    source: &Path,
    resume: bool,
) -> Result<()> {
    let root = local::source_root(source)?;
    let run = Run::open(&root, pool, job, resume)?;
    execute_locked(store, job, &root, run, None)
}

/// One invocation handles at most one snapshot, even when recovering an
/// unfinished run from before this cycle. Never unlock and retry as create.
pub(super) fn scheduled(
    store: Store<'_>,
    pool: &str,
    job: &str,
    source: &Path,
    since_unix: u64,
) -> Result<()> {
    ensure!(
        store.journal_version() == 2,
        "backup run-due requires strict --sftp-routes"
    );
    let cycle = Cycle::new(since_unix, now_ms()?)?;
    let root = local::source_root(source)?;
    let run = Run::open_scheduled(&root, pool, job)?;
    execute_locked(store, job, &root, run, Some(cycle))
}

/// Check the exact active ID under the same set lock that protects dispatch.
/// Run::load also enforces the pinned phase header on the second read.
pub(super) fn resume_pinned(
    store: Store<'_>,
    job: &str,
    root: &LocalRoot,
    run: Run,
    expected: &str,
    active: &mut Option<String>,
) -> Result<bool> {
    let state = run.load()?.context("missing active backup run")?;
    *active = Some(state.id.clone());
    ensure!(store.journal_version() == 2, "strict routes required");
    validate_pinned(job, &state, expected)?;
    let completed = state.completed;
    drop(state);
    execute_locked(store, job, root, run, None)?;
    Ok(completed)
}

fn execute_locked(
    store: Store<'_>,
    job: &str,
    root: &LocalRoot,
    mut run: Run,
    cycle: Option<Cycle>,
) -> Result<()> {
    // Native create/resume/schedule never plans or replays a transfer set.
    ensure!(!model::transfer_job(job), "transfer jobs require approval");
    store.check_destinations()?;
    let mut previous = run.load()?;
    if let Some(state) = &previous {
        check_binding(
            state,
            job,
            identity(root.directory())?,
            store.journal_version(),
            |id| store.policy(id),
        )?;
        let advance = match cycle {
            Some(cycle) => cycle.needs_successor(job, state, now_ms()?)?,
            None => false,
        };
        if advance {
            run = run.advance()?;
            previous = None;
        } else if state.completed {
            println!("snapshot={} already_completed=true", state.id);
            return Ok(());
        }
    }
    let resume = previous.is_some();
    let tree = inventory(root)?;
    let mut state = match previous {
        Some(state) => {
            ensure!(
                state.tree_hash == blake3::hash(&serde_json::to_vec(&tree)?).to_hex().as_str(),
                "backup source changed; original run preserved"
            );
            state
        }
        None => {
            let id = model::new_snapshot_id(job)?;
            if let Some(cycle) = cycle {
                ensure!(
                    cycle.covers(job, &id, now_ms()?)?,
                    "new snapshot predates --since-unix; check the local clock"
                );
            }
            plan(&store, job, root, &tree, id)?.0
        }
    };
    let processed = publish_run(store, job, root, run, &tree, &mut state, |_, _| Ok(()))?;
    if resume {
        println!(
            "snapshot={} reconciled_archives={} reused_files={}",
            state.id, processed, state.reused_files
        );
    } else {
        println!(
            "snapshot={} uploaded_files={} reused_files={}",
            state.id, processed, state.reused_files
        );
    }
    Ok(())
}

/// Journaled upload. A confirmed create can additionally reject plan drift
/// before the final source and policy checks, without affecting ordinary resume.
pub(super) fn publish_run(
    store: Store<'_>,
    job: &str,
    root: &LocalRoot,
    run: Run,
    tree: &Tree,
    state: &mut State,
    before_index: impl FnOnce(&Store<'_>, &State) -> Result<()>,
) -> Result<usize> {
    publish_run_with(store, job, root, run, tree, state, before_index, |_| Ok(()), true)
}

/// Execute only an existing, approved transfer plan under its held set lock.
/// It never plans, advances or re-sends a completed run: a completed plan is
/// only read back again. The dispatch bit is saved before the first write.
pub(super) fn execute_transfer(
    store: Store<'_>,
    job: &str,
    root: &LocalRoot,
    run: Run,
    approval: &Approval<'_>,
) -> Result<()> {
    checkpoint(store.cancel)?;
    ensure!(
        model::transfer_job(job) && store.cancel.is_some() && store.journal_version() == 2,
        "transfer requires an existing approved plan"
    );
    store.check_destinations()?;
    let mut state = run
        .load()?
        .context("transfer requires an existing approved plan")?;
    check_binding(
        &state,
        job,
        identity(root.directory())?,
        store.journal_version(),
        |id| store.policy(id),
    )?;
    let tree = inventory_with(root, store.cancel, |_| Ok(()))?;
    ensure!(
        state.tree_hash == tree_hash(&tree)?,
        "backup source changed; original run preserved"
    );
    let payload = index_payload(job, &state)?;
    approval.authorize(&mut state, &tree, &payload)?;
    if state.completed {
        return approval.verify_delivery(&store, root);
    }
    checkpoint(store.cancel)?;
    publish_run_with(
        store,
        job,
        root,
        run,
        &tree,
        &mut state,
        |_, _| Ok(()),
        |store| approval.verify_delivery(store, root),
        false,
    )
    .map(|_| ())
}

/// Shared journaled upload. `after_index` runs after the index write and before
/// the completion record; `native` adds the CLI resume hint to failures.
#[allow(clippy::too_many_arguments)]
fn publish_run_with(
    store: Store<'_>,
    job: &str,
    root: &LocalRoot,
    run: Run,
    tree: &Tree,
    state: &mut State,
    before_index: impl FnOnce(&Store<'_>, &State) -> Result<()>,
    after_index: impl FnOnce(&Store<'_>) -> Result<()>,
    native: bool,
) -> Result<usize> {
    let payload = index_payload(job, state)?;
    run.save(state)?;
    let store = store.with_reservations(Receipts::open(run.path())?);
    let mut processed = 0usize;
    let action = (|| -> Result<()> {
        crate::mount::crash::point("backup.before_upload")?;
        upload_files(&store, job, root, state, |id, blob, file| {
            let input = run.path().join(id);
            let saved = crate::utils::append_suffix(&input, ".rpool.json");
            if saved.is_file() {
                let seen = local::digest_with_cancel(file, store.cancel)?;
                ensure!(
                    seen.0 == blob.size && seen.1 == blob.hash,
                    "backup source file changed"
                );
            } else {
                stage(file, &input, blob.size, &blob.hash, store.cancel)?;
            }
            store.put_resumable(&input, id, blob.size, &blob.hash)?;
            if input.is_file() {
                fs::remove_file(input)?;
            }
            processed += 1;
            crate::mount::crash::point("backup.after_blob")?;
            Ok(())
        })?;
        before_index(&store, state)?;
        let after = inventory_with(root, store.cancel, |_| Ok(()))?;
        ensure!(
            &after == tree,
            "backup source changed during upload; no index published"
        );
        ensure!(
            store.policy(&state.id)? == state.policy,
            "backup pool policy changed; no index published"
        );
        let input = run.path().join(&state.id);
        let frozen = crate::utils::append_suffix(&input, ".rpool.json");
        let hash = blake3::hash(&payload).to_hex().to_string();
        if !frozen.is_file() {
            match fs::symlink_metadata(&input) {
                Ok(meta) => ensure!(
                    meta.file_type().is_file() && fs::read(&input)? == payload,
                    "backup index staging differs"
                ),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    crate::mount::namespace::durable_bytes(&input, &payload)?
                }
                Err(e) => return Err(e.into()),
            }
        }
        store.put_resumable(&input, &state.id, payload.len() as u64, &hash)?;
        crate::mount::crash::point("backup.after_index")?;
        after_index(&store)?;
        state.completed = true;
        run.save(state)?;
        if input.is_file() {
            fs::remove_file(input)?;
        }
        Ok(())
    })();
    if !native {
        return action.map(|()| processed);
    }
    action.with_context(|| {
        format!(
            "backup {} not confirmed complete; use backup resume with the same source and pool",
            state.id
        )
    })?;
    Ok(processed)
}

/// Consume only files from the frozen plan. Recheck reused archives and
/// require coverage before returning control to either index publisher.
pub(super) fn upload_files(
    store: &Store<'_>,
    job: &str,
    root: &LocalRoot,
    state: &State,
    mut send: impl FnMut(&str, &Blob, fs::File) -> Result<()>,
) -> Result<()> {
    let mut accepted = BTreeSet::new();
    let mut relocated_catalog = None;
    local::walk(root, |name, file| {
        checkpoint(store.cancel)?;
        let entry = state
            .entries
            .get(name)
            .context("backup source tree changed")?;
        let (blob, file) = match (entry, file) {
            (Entry::File(blob), Some(file)) => (blob, file),
            (Entry::Directory, None) => return Ok(()),
            _ => anyhow::bail!("backup source entry type changed"),
        };
        let Some(id) = &blob.archive else {
            ensure!(
                local::digest_with_cancel(file, store.cancel)?.0 == 0,
                "empty backup source file changed"
            );
            return Ok(());
        };
        if !accepted.insert(id.clone()) {
            let seen = local::digest_with_cancel(file, store.cancel)?;
            ensure!(
                seen.0 == blob.size && seen.1 == blob.hash,
                "backup source file changed"
            );
            return Ok(());
        }
        if id == &run_blob_id(&state.id, blob.size, &blob.hash) {
            send(id, blob, file)?;
        } else {
            let seen = local::digest_with_cancel(file, store.cancel)?;
            ensure!(
                seen.0 == blob.size && seen.1 == blob.hash,
                "backup source file changed"
            );
            if !retained(store, &Catalog::default(), id, blob.size, &blob.hash)? {
                if relocated_catalog.is_none() {
                    relocated_catalog = Some(store.catalog(job, true)?);
                }
                ensure!(
                    retained(
                        store,
                        relocated_catalog.as_ref().unwrap(),
                        id,
                        blob.size,
                        &blob.hash
                    )?,
                    "retained backup archive cannot be verified; no index published"
                );
            }
        }
        Ok(())
    })?;
    // A file may disappear during the second walk and return unchanged
    // before the final inventory. Never point an index at an unprocessed blob.
    require_payload_coverage(state, &accepted)
}

/// The policy is keyed by the *old* ID, including for a completed run that
/// predates this period. Never check it against a proposed successor ID.
pub(super) fn check_binding(
    state: &State,
    job: &str,
    source_identity: (u64, u64),
    version: u32,
    policy: impl FnOnce(&str) -> Result<String>,
) -> Result<()> {
    ensure!(
        state.version == version && model::snapshot_id(job, &state.id),
        "invalid backup run identity"
    );
    ensure!(
        state.source_identity == source_identity,
        "backup source folder identity changed"
    );
    ensure!(
        state.policy == policy(&state.id)?,
        "backup pool or encryption configuration changed; not resumed"
    );
    Ok(())
}

fn require_payload_coverage(state: &State, accepted: &BTreeSet<String>) -> Result<()> {
    let expected: BTreeSet<&str> = state
        .entries
        .values()
        .filter_map(|entry| match entry {
            Entry::File(file) => file.archive.as_deref(),
            Entry::Directory => None,
        })
        .collect();
    ensure!(
        expected.len() == accepted.len() && expected.iter().all(|id| accepted.contains(*id)),
        "backup file payload missing from upload pass; no index published"
    );
    Ok(())
}

pub(super) fn index_payload(job: &str, state: &State) -> Result<Vec<u8>> {
    let snapshot = Snapshot {
        version: 1,
        job: job.to_owned(),
        id: state.id.clone(),
        entries: state.entries.clone(),
    };
    model::validate(&snapshot, job, &state.id)?;
    let payload = serde_json::to_vec(&snapshot)?;
    ensure!(
        (payload.len() as u64) <= INDEX_LIMIT,
        "backup index exceeds size limit"
    );
    Ok(payload)
}

#[cfg(test)]
mod cycle_tests;

#[cfg(test)]
#[test]
fn pinned_resume_rejects_a_different_current_id_or_damaged_journal_even_if_completed() {
    let id = format!("bki-v1-job-0000000000000001-{}", "a".repeat(32));
    let stale = format!("bki-v1-job-0000000000000001-{}", "b".repeat(32));
    for completed in [false, true] {
        let mut state = State {
            version: 2,
            id: id.clone(),
            source_identity: (1, 2),
            policy: "a".repeat(64),
            tree_hash: blake3::hash(b"{}").to_hex().to_string(),
            entries: BTreeMap::new(),
            completed,
            reused_files: 0,
            transfer: None,
        };
        validate_pinned("job", &state, &id).unwrap();
        assert!(validate_pinned("job", &state, &stale).is_err());
        state.version = 1;
        assert!(validate_pinned("job", &state, &id).is_err());
        state.version = 2;
        state.entries.insert("unexpected".into(), Entry::Directory);
        assert!(validate_pinned("job", &state, &id).is_err());
    }
}
