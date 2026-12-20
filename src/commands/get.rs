//! `rpool get`: verified plain restore or the hedged erasure reader.
//! Progress is kept in `<output>.rpool.resume.json` across interruptions.
use crate::journal::{persist_restore_state, validate_restore_state};
use crate::manifest::{
    data_shards, load_manifest_with_storage, manifest_fingerprint, validate_manifest,
};
use crate::prelude::*;
#[cfg(test)]
use crate::storage::reader::is_recoverable_loss;
use crate::storage::reader::StorageReader;
use crate::storage::scheduler;
use crate::utils::{append_suffix, ensure_positive, now_unix, read_json};

#[cfg(test)]
#[path = "get_tests.rs"]
mod tests;

/// Restores `manifest_src` (local path or rclone path) to `output` through rclone.
pub(crate) fn get(
    rclone: &str,
    manifest_src: &str,
    output: &Path,
    workers: usize,
    retries: u32,
) -> Result<()> {
    get_with_storage(
        &StorageReader::rclone(rclone),
        manifest_src,
        output,
        workers,
        retries,
    )
}

/// Same as [`get`] with a caller-supplied reader, including cache recovery.
pub(crate) fn get_with_storage(
    reader: &StorageReader,
    manifest_src: &str,
    output: &Path,
    workers: usize,
    retries: u32,
) -> Result<()> {
    let manifest = load_manifest_with_storage(reader, manifest_src)?;
    get_manifest_with_storage(reader, &manifest, output, workers, retries)
}

/// Restore a manifest the caller has already loaded and scoped to its own pool.
pub(crate) fn get_manifest_with_storage(
    reader: &StorageReader,
    manifest: &Manifest,
    output: &Path,
    workers: usize,
    retries: u32,
) -> Result<()> {
    ensure_positive(workers, "workers")?;
    validate_manifest(manifest)?;
    match &manifest.coding {
        Some(coding) if coding.parity_shards > 0 => {
            get_erasure(reader, manifest, coding, output, workers, retries)
        }
        _ => get_plain(reader, manifest, output, workers, retries),
    }
}

/// A local job always points to a completed, immutable output interval. A
/// remote job may produce local followers, but followers never form chains.
#[derive(Clone, Copy)]
struct PlainJob<'a> {
    target: &'a Shard,
    source: Option<&'a Shard>,
}

/// Limit both the scheduler's channel allocation and its worker pool. No
/// shard-sized buffers: a local copy needs at most 256 KiB per active worker.
const PLAIN_WORKERS: usize = 32;

impl PlainJob<'_> {
    fn domain(&self) -> String {
        match self.source {
            Some(_) => "\0verified-local-copy".to_owned(),
            None => scheduler::remote_key(&self.target.remote),
        }
    }
}

/// `scheduler::run` scans its queued attempts for retry deadlines after
/// every completion. Keep a bounded frontier per domain (including local
/// copies) there, leaving backoff, fairness and worker ownership unchanged.
/// Every initial remote is represented even on domain-clustered manifests.
#[derive(Default)]
struct Frontier<'a> {
    queued: std::collections::VecDeque<PlainJob<'a>>,
    issued: usize,
}

impl<'a> Frontier<'a> {
    fn refill(&mut self, workers: usize, jobs: &mut Vec<PlainJob<'a>>) {
        while self.issued < workers * 2 {
            let Some(job) = self.queued.pop_front() else { break };
            jobs.push(job);
            self.issued += 1;
        }
    }
}

/// Restore each distinct payload once. Resume ranges have already been
/// rehashed by `validate_restore_state`; prefer them even if their offset
/// comes after the first missing instance. Never dispatch followers until
/// the source download and its journal update have both succeeded.
pub(crate) fn get_plain(
    reader: &StorageReader,
    manifest: &Manifest,
    output: &Path,
    workers: usize,
    retries: u32,
) -> Result<()> {
    use crate::storage::reader::check_read_context;
    use std::collections::HashMap;

    ensure_positive(workers, "workers")?;
    let context = reader.operation_context();
    check_read_context(context)?;
    let data = data_shards(manifest);
    let mut covered = 0u64;
    for s in &data {
        if s.offset != covered {
            bail!("non-contiguous plain restore data");
        }
        covered = covered.checked_add(s.size).context("plain restore size overflow")?;
    }
    if covered != manifest.original_size {
        bail!("incomplete plain restore data");
    }
    let (state_path, mut state) = prepare_restore(manifest, output)?;
    let mut sources = HashMap::<(&str, u64), &Shard>::new();
    let mut followers = HashMap::<u32, Vec<PlainJob<'_>>>::new();
    let mut queues = HashMap::<String, Frontier<'_>>::new();
    let mut order = Vec::new();
    for &s in &data {
        if state.completed.contains(&s.index) {
            sources.entry((&s.blake3, s.size)).or_insert(s);
        }
    }
    for &s in &data {
        if state.completed.contains(&s.index) {
            continue;
        }
        let key = (s.blake3.as_str(), s.size);
        let source = sources.get(&key).copied();
        let job = PlainJob { target: s, source };
        if let Some(seed) = source {
            if !state.completed.contains(&seed.index) {
                followers.entry(seed.index).or_default().push(job);
                continue;
            }
        } else {
            sources.insert(key, s);
        }
        let key = job.domain();
        if !queues.contains_key(&key) {
            order.push(key.clone());
        }
        queues.entry(key).or_default().queued.push_back(job);
    }
    drop(sources);
    let remaining = data.len().saturating_sub(state.completed.len());
    let workers = workers.min(PLAIN_WORKERS).min(remaining.max(1));
    let mut jobs = Vec::new();
    for domain in order {
        queues.get_mut(&domain).expect("queued domain").refill(workers, &mut jobs);
    }
    if !crate::backup::transfer::quiet() {
        eprintln!("[get] {remaining} remaining data shards, {workers} workers");
    }
    check_read_context(context)?;
    scheduler::run(
        jobs,
        workers,
        retries,
        PlainJob::domain,
        |job| {
            check_read_context(context)?;
            match job.source {
                Some(source) => copy_verified(reader, output, source, job.target),
                None => reader.download(job.target, output, 1, true),
            }
        },
        |error, attempt| {
            check_read_context(context).ok()?;
            scheduler::read_retry(error, attempt)
        },
        |job, result| {
            result?;
            let index = job.target.index;
            state.completed.insert(index);
            persist_restore_state(&state_path, &mut state)?;
            check_read_context(context)?;
            let mut next = Vec::new();
            let domain = queues.get_mut(&job.domain()).context("missing restore domain")?;
            domain.issued -= 1;
            domain.refill(workers, &mut next);
            if let Some(copies) = followers.remove(&index) {
                let local = queues.entry(copies[0].domain()).or_default();
                local.queued.extend(copies);
                local.refill(workers, &mut next);
            }
            Ok(next)
        },
    )?;
    check_read_context(context)?;
    if !followers.is_empty() || state.completed.len() != data.len()
        || queues.values().any(|q| q.issued != 0 || !q.queued.is_empty())
    {
        bail!("restore finished without all data shards being marked complete");
    }
    fs::remove_file(&state_path).ok();
    if !crate::backup::transfer::quiet() {
        println!("restored={}", output.display());
    }
    Ok(())
}

/// The source is not trusted merely because its index is complete: hash
/// exactly the bytes written. A short read, local write error, cancellation
/// or changed source leaves the destination out of the resume journal.
fn copy_verified(reader: &StorageReader, path: &Path, from: &Shard, to: &Shard) -> Result<()> {
    use crate::storage::reader::check_read_context;
    use crate::utils::{read_exact_at, write_all_at};

    let source_end = from.offset.checked_add(from.size).context("source overflow")?;
    let target_end = to.offset.checked_add(to.size).context("target overflow")?;
    if from.size != to.size
        || from.blake3 != to.blake3
        || (from.offset < target_end && to.offset < source_end)
    {
        bail!("invalid verified restore copy");
    }
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    if file.metadata()?.len() < source_end.max(target_end) {
        bail!("restore output truncated during local copy");
    }
    let mut buffer = vec![0; to.size.min(256 * 1024) as usize];
    let mut hash = Hasher::new();
    let mut position = 0;
    while position < to.size {
        check_read_context(reader.operation_context())?;
        let n = (to.size - position).min(buffer.len() as u64) as usize;
        read_exact_at(&file, &mut buffer[..n], from.offset + position)?;
        write_all_at(&file, &buffer[..n], to.offset + position)?;
        hash.update(&buffer[..n]);
        position += n as u64;
    }
    if hash.finalize().to_hex().as_str() != to.blake3.as_str() {
        bail!("verified restore source changed during local copy");
    }
    check_read_context(reader.operation_context())
}

/// Restore a coded archive with bounded speculative parity reads.
pub(crate) fn get_erasure(
    reader: &StorageReader,
    manifest: &Manifest,
    coding: &Coding,
    output: &Path,
    workers: usize,
    retries: u32,
) -> Result<()> {
    hedged::restore(
        reader,
        manifest,
        coding,
        output,
        workers,
        retries,
        hedged::Policy::default(),
    )
}

#[path = "get_hedged.rs"]
mod hedged;

/// Compatibility entry point for hedged restores and recovery tests.
pub(crate) fn prepare_output_and_state(manifest: &Manifest, output: &Path) -> Result<PathBuf> {
    prepare_restore(manifest, output).map(|(path, _)| path)
}

/// Create or revalidate the journal. Pass the checked state directly to the
/// plain coordinator, rather than re-opening a mutable file after validation.
fn prepare_restore(manifest: &Manifest, output: &Path) -> Result<(PathBuf, ResumeState)> {
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let fingerprint = manifest_fingerprint(manifest)?;
    let state_path = append_suffix(output, ".rpool.resume.json");
    let resume = if state_path.exists() && output.exists() {
        read_json::<ResumeState>(&state_path).ok().filter(|state| {
            let len_ok = fs::metadata(output)
                .map(|m| m.len() == manifest.original_size)
                .unwrap_or(false);
            state.manifest_fingerprint == fingerprint && len_ok
        })
    } else {
        None
    };
    let state = if let Some(mut state) = resume {
        let invalid = validate_restore_state(manifest, output, &mut state, &state_path)?;
        if !crate::backup::transfer::quiet() {
            eprintln!(
                "[resume] {} verified completed data shards from {}{}",
                state.completed.len(),
                state_path.display(),
                if invalid > 0 {
                    format!("; invalidated {invalid}")
                } else {
                    String::new()
                }
            );
        }
        state
    } else {
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(output)
            .with_context(|| format!("cannot create output: {}", output.display()))?;
        file.set_len(manifest.original_size)?;
        let mut state = ResumeState {
            version: 2,
            manifest_fingerprint: fingerprint,
            original_size: manifest.original_size,
            completed: BTreeSet::new(),
            updated_unix: now_unix(),
        };
        persist_restore_state(&state_path, &mut state)?;
        state
    };
    Ok((state_path, state))
}

#[cfg(test)]
mod repeated_payload_tests {
    use super::*;
    use crate::storage::memory::MemoryBackend;
    use crate::storage::reference::{BackendId, ObjectKey, ObjectRef};
    use crate::storage::registry::BackendRegistry;
    use crate::storage::traits::{OperationContext, StorageBackend, WriteOptions};

    #[test]
    fn one_bound_object_restores_repeats_and_a_later_resume_seed() {
        let id = BackendId::new("repeat").unwrap();
        let backend = Arc::new(MemoryBackend::new(id.clone()));
        let key = ObjectKey::new("payload").unwrap();
        let ctx = OperationContext::none();
        backend.write(&ctx, &key, &mut &b"abcd"[..], &WriteOptions::default()).unwrap();
        let mut registry = BackendRegistry::new();
        registry.register(backend.clone()).unwrap();
        let routes = BTreeMap::from([("a:0".into(), ObjectRef::new(id, key.clone()))]);
        let reader = StorageReader::from_registry(registry, routes, ctx);
        let shards: Vec<_> = (0..3).map(|index| Shard {
            index, offset: u64::from(index) * 4, size: 4, remote: "a:".into(),
            object: format!("a:{index}"), blake3: blake3::hash(b"abcd").to_string(),
            kind: ShardKind::Data, group: 0, slot: 0,
        }).collect();
        let m = Manifest {
            shared: None, version: 1, archive_id: "repeat".into(), original_name: "x".into(),
            original_size: 12, shard_size: 4, created_unix: 0,
            content_root_blake3: crate::manifest::content_root_v1(&shards), coding: None, shards,
        };
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("out");
        get_manifest_with_storage(&reader, &m, &path, 2, 1).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"abcdabcdabcd");
        let (journal, mut state) = prepare_restore(&m, &path).unwrap();
        fs::write(&path, b"xxxxxxxxabcd").unwrap();
        state.completed.insert(2);
        persist_restore_state(&journal, &mut state).unwrap();
        backend.delete(reader.operation_context(), &key).unwrap();
        get_manifest_with_storage(&reader, &m, &path, 1, 1).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"abcdabcdabcd");
        fs::write(&path, b"abcdabcdxxxx").unwrap();
        assert!(copy_verified(&reader, &path, &m.shards[2], &m.shards[0]).is_err());
    }
}
