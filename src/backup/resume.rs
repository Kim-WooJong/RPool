//! File-level resumable backup runs. The published index format is unchanged.
use super::{
    archive::{Catalog, Store},
    load_index, local,
    model::{self, Blob, Entry, Snapshot, INDEX_LIMIT},
    receipts::Receipts,
    run::{Run, State},
};
use crate::drive_history::export_local::{identity, LocalRoot};
use anyhow::{ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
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
        // Check the saved tree, not today's files. Even a completed journal
        // must be coherent before we rely on it or supersede its pointer.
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
        if state.completed {
            index_payload(job, state)?;
        }
        Ok(state.completed && !covered)
    }
}

/// Source tree inventory before assigning or using any cloud object names.
type Tree = BTreeMap<String, Option<(u64, String)>>;

/// Full source fingerprint, not a metadata-only change detector.
fn inventory(root: &LocalRoot) -> Result<Tree> {
    let mut tree = Tree::new();
    let mut folded = BTreeSet::new();
    let mut estimate = 0u64;
    local::walk(root, |name, file| {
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
        tree.insert(name.to_owned(), file.map(local::digest).transpose()?);
        Ok(())
    })?;
    Ok(tree)
}

/// Derives a run-private blob name from the random snapshot identity and exact content.
fn run_blob_id(run_id: &str, size: u64, hash: &str) -> String {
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
fn plan(
    store: &Store<'_>,
    job: &str,
    root: &LocalRoot,
    tree: &Tree,
    tree_hash: String,
    cycle: Option<Cycle>,
) -> Result<State> {
    let id = model::new_snapshot_id(job)?;
    if let Some(cycle) = cycle {
        ensure!(
            cycle.covers(job, &id, now_ms()?)?,
            "new snapshot predates --since-unix; check the local clock"
        );
    }
    let catalog = store.catalog(job, true)?;
    let scratch = local::scratch()?;
    let previous = catalog
        .indices
        .last_key_value()
        .map(|(id, copies)| load_index(store, &scratch, job, id, copies))
        .transpose()?;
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
    Ok(State {
        version: store.journal_version(),
        policy: store.policy(&id)?,
        id,
        source_identity: identity(root.directory())?,
        tree_hash,
        entries,
        completed: false,
        reused_files,
    })
}

/// Compare a previously sealed spool or stage just the current file safely.
fn stage(file: fs::File, path: &Path, size: u64, hash: &str) -> Result<()> {
    let parent = path.parent().context("backup spool parent missing")?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.file_type().is_file()
                    && meta.len() == size
                    && crate::utils::hash_file_range(path, 0, size)? == hash,
                "saved backup spool differs from frozen source"
            );
            let seen = local::digest(file)?;
            ensure!(
                seen.0 == size && seen.1 == hash,
                "backup source changed after inventory"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            let seen = local::capture_into(file, temp.as_file_mut())?;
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

fn execute_locked(
    store: Store<'_>,
    job: &str,
    root: &LocalRoot,
    mut run: Run,
    cycle: Option<Cycle>,
) -> Result<()> {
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
    let tree_hash = blake3::hash(&serde_json::to_vec(&tree)?)
        .to_hex()
        .to_string();
    let mut state = match previous {
        Some(state) => {
            ensure!(
                state.tree_hash == tree_hash,
                "backup source changed; original run preserved"
            );
            state
        }
        None => plan(&store, job, root, &tree, tree_hash, cycle)?,
    };
    let payload = index_payload(job, &state)?;
    run.save(&state)?;
    let store = store.with_reservations(Receipts::open(run.path())?);
    let mut accepted = BTreeSet::new();
    let mut processed = 0usize;
    let mut relocated_catalog = None;
    let action = (|| -> Result<()> {
        crate::mount::crash::point("backup.before_upload")?;
        local::walk(root, |name, file| {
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
                    local::digest(file)?.0 == 0,
                    "empty backup source file changed"
                );
                return Ok(());
            };
            if !accepted.insert(id.clone()) {
                let seen = local::digest(file)?;
                ensure!(
                    seen.0 == blob.size && seen.1 == blob.hash,
                    "backup source file changed"
                );
                return Ok(());
            }
            if id == &run_blob_id(&state.id, blob.size, &blob.hash) {
                let input = run.path().join(id);
                let saved = crate::utils::append_suffix(&input, ".rpool.json");
                if saved.is_file() {
                    let seen = local::digest(file)?;
                    ensure!(
                        seen.0 == blob.size && seen.1 == blob.hash,
                        "backup source file changed"
                    );
                } else {
                    stage(file, &input, blob.size, &blob.hash)?;
                }
                store.put_resumable(&input, id, blob.size, &blob.hash)?;
                if input.is_file() {
                    fs::remove_file(input)?;
                }
                processed += 1;
                crate::mount::crash::point("backup.after_blob")?;
            } else {
                let seen = local::digest(file)?;
                ensure!(
                    seen.0 == blob.size && seen.1 == blob.hash,
                    "backup source file changed"
                );
                if !retained(&store, &Catalog::default(), id, blob.size, &blob.hash)? {
                    if relocated_catalog.is_none() {
                        relocated_catalog = Some(store.catalog(job, true)?);
                    }
                    ensure!(
                        retained(
                            &store,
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
        require_payload_coverage(&state, &accepted)?;
        let after = inventory(root)?;
        ensure!(
            after == tree,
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
        state.completed = true;
        run.save(&state)?;
        if input.is_file() {
            fs::remove_file(input)?;
        }
        Ok(())
    })();
    action.with_context(|| {
        format!(
            "backup {} not confirmed complete; use backup resume with the same source and pool",
            state.id
        )
    })?;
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

/// The policy is keyed by the *old* ID, including for a completed run that
/// predates this period. Never check it against a proposed successor ID.
fn check_binding(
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

fn index_payload(job: &str, state: &State) -> Result<Vec<u8>> {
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
