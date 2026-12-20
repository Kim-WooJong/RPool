//! RS-specific coordinator: workers write only private staging files. Only the
//! coordinator writes output/commits the journal, including after hedge wins.
use super::*;
use crate::erasure::reconstruct_group;
use crate::storage::error::{StorageError, StorageErrorKind};
use crate::storage::reader::{check_read_context, is_restore_unavailable, ReadProgress};
use crate::storage::writer::Scratch;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Timing policy for speculative (hedged) parity reads.
pub(super) struct Policy {
    /// Stall/slow threshold used until enough samples exist or when not adaptive.
    pub delay: Duration,
    /// How long the coordinator waits for a worker completion per loop turn.
    pub tick: Duration,
    /// Derive the threshold from recent shard timings instead of using `delay`.
    pub adaptive: bool,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            delay: Duration::from_secs(2),
            tick: Duration::from_millis(50),
            adaptive: true,
        }
    }
}
impl Policy {
    /// Stall threshold: `delay`, or twice the median of the last samples
    /// (normalized per full shard) clamped to 250 ms..30 s once 4 samples exist.
    fn threshold(&self, samples: &VecDeque<Sample>) -> Duration {
        if !self.adaptive || samples.len() < 4 {
            return self.delay;
        }
        let mut sorted: Vec<_> = samples.iter().map(|s| s.elapsed).collect();
        sorted.sort();
        (sorted[sorted.len() / 2] * 2).clamp(Duration::from_millis(250), Duration::from_secs(30))
    }
}

/// The same 16 verified timings drive both stall detection and parity selection.
/// Never keep an unbounded table of aliases or persist observations across gets.
struct Sample {
    remote: String,
    elapsed: Duration,
}

#[derive(Clone)]
/// One queued shard download.
struct Task {
    /// Shard to download.
    shard: Shard,
    /// 1-based attempt number; retries stop at the `retries` limit.
    attempt: u32,
    /// Earliest start time (retry backoff).
    ready: Instant,
    /// Hedge read for a slow group; counts against the hedge budget.
    speculative: bool,
}
/// A download currently handed to a worker, keyed by shard index.
struct Active {
    /// The task being executed.
    task: Task,
    /// Private staging file the worker writes.
    path: PathBuf,
    /// Set by the coordinator to cancel the read cooperatively.
    cancel: Arc<AtomicBool>,
    /// Byte progress used to detect stalled or slow reads.
    progress: Arc<ReadProgress>,
    /// A result waiting behind a local commit is not a remote stall.
    finished: Arc<AtomicBool>,
}
impl Active {
    fn lagging(&self, threshold: Duration, warmed: bool) -> bool {
        !self.cancel.load(Ordering::Acquire)
            && !self.finished.load(Ordering::Acquire)
            && (self.progress.stalled(threshold)
                || (warmed && self.progress.slow(self.task.shard.size, threshold)))
    }
}
/// Restore state of one Reed-Solomon coding group (at most two are open).
struct Group {
    /// Data shards of the group.
    data: Vec<Shard>,
    /// Parity shards not yet requested.
    candidates: VecDeque<Shard>,
    /// Parity reads cancelled as slow; retried once alternatives are exhausted.
    deferred: VecDeque<Shard>,
    /// Data reads cancelled as slow; retried when parity cannot cover them.
    deferred_data: VecDeque<Shard>,
    /// Data shard indexes on their final protected retry (never cancelled as slow again).
    protected: BTreeSet<u32>,
    /// Parity shard indexes on their final protected retry.
    protected_parity: BTreeSet<u32>,
    /// Verified parity inputs: coding slot -> staged file.
    parity: BTreeMap<usize, PathBuf>,
    /// Data shard indexes that failed or were given up as slow.
    failed: BTreeSet<u32>,
    /// Staging directory for this group's shard files.
    temp: Scratch,
    /// Group fully restored (directly or reconstructed).
    done: bool,
}
/// Message sent to a worker thread.
struct Work {
    /// Shard index; identifies the completion.
    id: u32,
    /// Shard to download.
    shard: Shard,
    /// Staging file to write.
    path: PathBuf,
    /// Cancellation flag shared with the coordinator.
    cancel: Arc<AtomicBool>,
    /// Progress counter shared with the coordinator.
    progress: Arc<ReadProgress>,
    /// Advisory only; the coordinator must still consume and classify the result.
    finished: Arc<AtomicBool>,
}

/// Restores an erasure-coded archive into `output`. Workers only download into
/// staging files; this coordinator commits data, reconstructs a group once the
/// verified parity covers its missing data, and issues bounded speculative
/// parity reads (hedge budget 1–2 workers) for stalled or slow groups.
/// Resumable through the shared resume state. Called by `get_erasure`.
pub(super) fn restore(
    reader: &StorageReader,
    manifest: &Manifest,
    coding: &Coding,
    output: &Path,
    workers: usize,
    retries: u32,
    policy: Policy,
) -> Result<()> {
    if workers == 0 {
        bail!("workers must be positive");
    }
    let state_path = prepare_output_and_state(manifest, output)?;
    let mut state: ResumeState = read_json(&state_path)?;
    let mut planned = BTreeMap::<u32, (Vec<Shard>, VecDeque<Shard>)>::new();
    for shard in &manifest.shards {
        let (data, parity) = planned.entry(shard.group).or_default();
        if shard.kind == ShardKind::Data {
            data.push(shard.clone());
        } else {
            parity.push_back(shard.clone());
        }
    }
    let mut planned = planned.into_iter();
    let mut exhausted = false;
    let mut groups = BTreeMap::<u32, Group>::new();
    let mut pending = VecDeque::<Task>::new();
    let mut active = BTreeMap::<u32, Active>::new();
    let mut samples = VecDeque::new();
    // Reserve room for speculative progress even if every normal stream stalls.
    // Single-worker operation retains error recovery but cannot race reads.
    let hedge_budget = if workers > 1 {
        (workers / 4).clamp(1, 2)
    } else {
        0
    };
    let normal_limit = workers - hedge_budget;
    let (work_tx, work_rx) = mpsc::sync_channel::<Work>(workers);
    let work_rx = Mutex::new(work_rx);
    let (done_tx, done_rx) = mpsc::channel();
    let mut fatal: Option<anyhow::Error> = None;
    let mut last_remote = String::new();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let rx = &work_rx;
            let tx = done_tx.clone();
            scope.spawn(move || loop {
                let Ok(work) = rx.lock().expect("hedge receiver poisoned").recv() else {
                    break;
                };
                let context = reader.operation_context().child(work.cancel.clone());
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    reader.download_staged(&work.shard, &work.path, &context, &work.progress)
                }))
                .unwrap_or_else(|_| Err(anyhow!("hedged read worker panicked")));
                let elapsed = work.progress.elapsed();
                work.finished.store(true, Ordering::Release);
                if tx.send((work.id, result, elapsed)).is_err() {
                    break;
                }
            });
        }
        loop {
            debug_assert!(active.len() <= workers);
            debug_assert!(groups.len() <= 2);
            debug_assert!(active.values().filter(|a| a.task.speculative).count() <= hedge_budget);
            if fatal.is_none() {
                let step = (|| -> Result<()> {
                    check_read_context(reader.operation_context())?;
                    // A finished group's scratch outlives every losing worker.
                    groups.retain(|id, g| {
                        !g.done || active.values().any(|a| a.task.shard.group == *id)
                    });
                    while groups.len() < 2 && !exhausted {
                        let Some((id, (data, parity))) = planned.next() else {
                            exhausted = true;
                            break;
                        };
                        if data.iter().all(|s| state.completed.contains(&s.index)) {
                            continue;
                        }
                        // Only a smart mount undergoing actual RS recovery has
                        // this evidence. Defer, never discard: each deferred
                        // input needs an eligible parity slot, and can be
                        // retried if there are too few verified alternatives.
                        let smart = reader.performance().filter(|m| m.smart());
                        let spare = smart.map_or(0, |m| parity.iter().filter(|s| {
                            reader.comparable(s) && !m.cooling(s)
                        }).count());
                        let mut deferred_data = VecDeque::new();
                        let mut failed = BTreeSet::new();
                        for shard in &data {
                            if !state.completed.contains(&shard.index) {
                                if deferred_data.len() < spare && reader.comparable(shard)
                                    && smart.is_some_and(|m| m.cooling(shard))
                                {
                                    deferred_data.push_back(shard.clone());
                                    failed.insert(shard.index);
                                    continue;
                                }
                                pending.push_back(Task {
                                    shard: shard.clone(),
                                    attempt: 1,
                                    ready: Instant::now(),
                                    speculative: false,
                                });
                            }
                        }
                        groups.insert(
                            id,
                            Group {
                                data,
                                candidates: parity,
                                deferred: VecDeque::new(),
                                deferred_data,
                                protected: BTreeSet::new(),
                                protected_parity: BTreeSet::new(),
                                parity: BTreeMap::new(),
                                failed,
                                temp: Scratch::new(reader)?,
                                done: false,
                            },
                        );
                    }
                    let threshold = policy.threshold(&samples);
                    let warmed = samples.len() >= 4;
                    for (id, group) in groups.iter_mut().filter(|(_, g)| !g.done) {
                        let missing: Vec<_> = group
                            .data
                            .iter()
                            .filter(|s| !state.completed.contains(&s.index))
                            .cloned()
                            .collect();
                        // Only real data inputs are counted; absent final-group
                        // slots are supplied as known zeros by the decoder.
                        if missing.len() <= group.parity.len() {
                            for a in active.values().filter(|a| a.task.shard.group == *id) {
                                a.cancel.store(true, Ordering::Release);
                            }
                            pending.retain(|t| t.shard.group != *id);
                            if !missing.is_empty() {
                                let parity: Vec<_> = group
                                    .parity
                                    .iter()
                                    .map(|(slot, p)| (*slot, p.clone()))
                                    .collect();
                                reconstruct_group(
                                    manifest, coding, *id, &missing, output, &parity,
                                )?;
                                for shard in &missing {
                                    state.completed.insert(shard.index);
                                }
                                persist_restore_state(&state_path, &mut state)?;
                                if !crate::backup::transfer::quiet() {
                                    eprintln!("[hedge] group {id} recovered from verified inputs");
                                }
                            }
                            group.done = true;
                            continue;
                        }
                        // A verified parity input can stand in for one slow
                        // data input, freeing a normal slot for queued useful data.
                        // Retain the data candidate for a final required retry if
                        // other inputs later fail: slow never means permanently lost.
                        for a in active.values().filter(|a| {
                            a.task.shard.group == *id && a.task.shard.kind == ShardKind::Data
                        }) {
                            if group.parity.len() > group.failed.len()
                                && !group.protected.contains(&a.task.shard.index)
                                && a.lagging(threshold, warmed)
                            {
                                group.failed.insert(a.task.shard.index);
                                group.deferred_data.push_back(a.task.shard.clone());
                                a.cancel.store(true, Ordering::Release);
                            }
                        }
                        let parity_inflight = active
                            .values()
                            .filter(|a| {
                                a.task.shard.group == *id && a.task.shard.kind == ShardKind::Parity
                            })
                            .count()
                            + pending
                                .iter()
                                .filter(|t| {
                                    t.shard.group == *id && t.shard.kind == ShardKind::Parity
                                })
                                .count();
                        let mut covered = group.parity.len() + parity_inflight;
                        let required = group.failed.len().saturating_sub(covered);
                        for _ in 0..required {
                            if let Some(shard) = take_candidate(
                                reader, &mut group.candidates, &active, &pending, &samples, threshold,
                            )
                            .or_else(|| take_deferred(group))
                            {
                                covered += 1;
                                pending.push_back(Task {
                                    shard,
                                    attempt: 1,
                                    ready: Instant::now(),
                                    speculative: false,
                                });
                            }
                        }
                        // Replace a stalled speculative candidate, but only
                        // after its cooperative worker acknowledges cancellation.
                        if !group.candidates.is_empty()
                            || pending
                                .iter()
                                .any(|t| t.shard.group == *id && t.shard.kind == ShardKind::Parity)
                        {
                            for a in active.values().filter(|a| {
                                a.task.shard.group == *id
                                    && a.task.shard.kind == ShardKind::Parity
                                    && !group.protected_parity.contains(&a.task.shard.index)
                            }) {
                                if a.progress.elapsed() >= threshold * 2
                                    && a.lagging(threshold, warmed)
                                {
                                    a.cancel.store(true, Ordering::Release);
                                }
                            }
                        }
                        // Only speculate for an uncovered input. A cancelled data
                        // read is already in `failed`; a slow required parity read
                        // is not reliable coverage. Queued results still go through
                        // normal verification/error handling, never into `parity` here.
                        let mut demand = group.failed.len();
                        for a in active.values().filter(|a| a.task.shard.group == *id) {
                            if a.lagging(threshold, warmed) {
                                if a.task.shard.kind == ShardKind::Data {
                                    demand += 1;
                                } else {
                                    covered = covered.saturating_sub(1);
                                }
                            }
                        }
                        let slow = demand > covered;
                        let spec_count = active.values().filter(|a| a.task.speculative).count()
                            + pending.iter().filter(|t| t.speculative).count();
                        let group_spec = active
                            .values()
                            .any(|a| a.task.shard.group == *id && a.task.speculative)
                            || pending
                                .iter()
                                .any(|t| t.shard.group == *id && t.speculative);
                        if hedge_budget > 0 && slow && !group_spec && spec_count < hedge_budget {
                            if let Some(shard) = take_candidate(
                                reader, &mut group.candidates, &active, &pending, &samples, threshold,
                            ) {
                                if !crate::backup::transfer::quiet() {
                                    eprintln!("[hedge] requesting parity for slow group {id}");
                                }
                                pending.push_front(Task {
                                    shard,
                                    attempt: 1,
                                    ready: Instant::now(),
                                    speculative: true,
                                });
                            }
                        }
                        // A slow candidate is not lost. Once alternatives are
                        // exhausted, retry it once without speculative retirement.
                        if slow
                            && group.candidates.is_empty()
                            && !group.deferred.is_empty()
                            && !active.values().any(|a| {
                                a.task.shard.group == *id && a.task.shard.kind == ShardKind::Parity
                            })
                            && !pending
                                .iter()
                                .any(|t| t.shard.group == *id && t.shard.kind == ShardKind::Parity)
                        {
                            let shard = take_deferred(group).expect("deferred parity available");
                            pending.push_back(Task {
                                shard,
                                attempt: 1,
                                ready: Instant::now(),
                                speculative: false,
                            });
                        }
                        if group.candidates.is_empty()
                            && group.deferred.is_empty()
                            && group.failed.len() > group.parity.len()
                            && !active.values().any(|a| {
                                a.task.shard.group == *id && a.task.shard.kind == ShardKind::Parity
                            })
                            && !pending
                                .iter()
                                .any(|t| t.shard.group == *id && t.shard.kind == ShardKind::Parity)
                        {
                            if let Some(pos) = group
                                .deferred_data
                                .iter()
                                .position(|s| !active.contains_key(&s.index))
                            {
                                let shard = group.deferred_data.remove(pos).unwrap();
                                group.failed.remove(&shard.index);
                                group.protected.insert(shard.index);
                                pending.push_back(Task {
                                    shard,
                                    attempt: 1,
                                    ready: Instant::now(),
                                    speculative: false,
                                });
                            }
                        }
                        if !active.values().any(|a| a.task.shard.group == *id)
                            && !pending.iter().any(|t| t.shard.group == *id)
                        {
                            bail!("group {id} has insufficient verified inputs for reconstruction");
                        }
                    }
                    // Round-robin configured remote names; necessary recovery
                    // and one bounded hedge may use reserved transfer capacity.
                    while active.len() < workers {
                        let domains: BTreeSet<_> = pending
                            .iter()
                            .map(|t| scheduler::remote_key(&t.shard.remote))
                            .chain(
                                active
                                    .values()
                                    .map(|a| scheduler::remote_key(&a.task.shard.remote)),
                            )
                            .collect();
                        let cap = if domains.len() <= 1 {
                            workers
                        } else {
                            workers.div_ceil(2)
                        };
                        let mut ring: Vec<_> = domains
                            .iter()
                            .filter(|d| **d > last_remote)
                            .chain(domains.iter().filter(|d| **d <= last_remote))
                            .cloned()
                            .collect();
                        let data_active = active
                            .values()
                            .filter(|a| a.task.shard.kind == ShardKind::Data)
                            .count();
                        let mut selected = None;
                        for domain in ring.drain(..) {
                            if active
                                .values()
                                .filter(|a| scheduler::remote_key(&a.task.shard.remote) == domain)
                                .count()
                                >= cap
                            {
                                continue;
                            }
                            if let Some(i) = pending.iter().position(|t| {
                                t.ready <= Instant::now()
                                    && scheduler::remote_key(&t.shard.remote) == domain
                                    && (t.shard.kind == ShardKind::Parity
                                        || data_active < normal_limit)
                            }) {
                                selected = Some((i, domain));
                                break;
                            }
                        }
                        if selected.is_none() {
                            // Do not strand a reserved hedge slot behind the
                            // normal per-remote cap. Only parity may borrow one
                            // extra slot; global workers remains a hard bound.
                            if let Some(i) = pending.iter().position(|t| {
                                t.ready <= Instant::now()
                                    && t.shard.kind == ShardKind::Parity
                                    && active
                                        .values()
                                        .filter(|a| {
                                            scheduler::remote_key(&a.task.shard.remote)
                                                == scheduler::remote_key(&t.shard.remote)
                                        })
                                        .count()
                                        < (cap + 1).min(workers)
                            }) {
                                selected =
                                    Some((i, scheduler::remote_key(&pending[i].shard.remote)));
                            }
                        }
                        let Some((i, domain)) = selected else {
                            break;
                        };
                        let task = pending.remove(i).unwrap();
                        last_remote = domain;
                        let path = groups[&task.shard.group]
                            .temp
                            .path()
                            .join(format!("{}-{}", task.shard.index, task.attempt));
                        let cancel = Arc::new(AtomicBool::new(false));
                        let progress = Arc::new(ReadProgress::new());
                        let finished = Arc::new(AtomicBool::new(false));
                        let work = Work {
                            id: task.shard.index,
                            shard: task.shard.clone(),
                            path: path.clone(),
                            cancel: cancel.clone(),
                            progress: progress.clone(),
                            finished: finished.clone(),
                        };
                        active.insert(
                            work.id,
                            Active {
                                task,
                                path,
                                cancel,
                                progress,
                                finished,
                            },
                        );
                        work_tx
                            .send(work)
                            .map_err(|_| anyhow!("hedge workers disconnected"))?;
                    }
                    Ok(())
                })();
                if let Err(error) = step {
                    fatal = Some(error);
                }
            }
            if fatal.is_some() {
                for a in active.values() {
                    a.cancel.store(true, Ordering::Release);
                }
                pending.clear();
            }
            if active.is_empty()
                && (fatal.is_some() || (exhausted && groups.values().all(|g| g.done)))
            {
                break;
            }
            // Refill a newly released window slot before sleeping for a tick or
            // waiting on an unrelated group. Never retire a live staging dir.
            if fatal.is_none()
                && !exhausted
                && groups.iter().any(|(id, g)| {
                    g.done && !active.values().any(|a| a.task.shard.group == *id)
                })
            {
                continue;
            }
            let Ok((id, result, elapsed)) = done_rx.recv_timeout(policy.tick) else {
                continue;
            };
            let a = active.remove(&id).expect("registered read completion");
            if fatal.is_some() {
                continue;
            }
            let handled = (|| -> Result<()> {
                check_read_context(reader.operation_context())?;
                let group = groups
                    .get_mut(&a.task.shard.group)
                    .expect("active group retained");
                if group.done {
                    // Ignore only deliberate loser cancellation/unavailability;
                    // auth and local disk errors are never reclassified as loss.
                    if let Err(error) = result {
                        let cancelled = a.cancel.load(Ordering::Acquire)
                            && error
                                .downcast_ref::<StorageError>()
                                .is_some_and(|e| e.kind() == StorageErrorKind::Cancelled);
                        if !cancelled && !is_restore_unavailable(&error) {
                            return Err(error);
                        }
                    }
                    let _ = fs::remove_file(&a.path);
                    return Ok(());
                }
                if a.task.shard.kind == ShardKind::Data && a.cancel.load(Ordering::Acquire) {
                    if let Err(error) = &result {
                        if is_restore_unavailable(error)
                            || error
                                .downcast_ref::<StorageError>()
                                .is_some_and(|e| e.kind() == StorageErrorKind::Cancelled)
                        {
                            return Ok(());
                        }
                    }
                }
                if a.task.shard.kind == ShardKind::Parity && a.cancel.load(Ordering::Acquire) {
                    if let Err(error) = &result {
                        if is_restore_unavailable(error)
                            || error
                                .downcast_ref::<StorageError>()
                                .is_some_and(|e| e.kind() == StorageErrorKind::Cancelled)
                        {
                            group.deferred.push_back(a.task.shard.clone());
                            return Ok(());
                        }
                    }
                }
                match result {
                    Ok(()) => {
                        samples.push_back(Sample {
                            remote: scheduler::remote_key(&a.task.shard.remote),
                            elapsed: Duration::from_secs_f64(
                                (elapsed.as_secs_f64() * manifest.shard_size as f64
                                    / a.task.shard.size.max(1) as f64)
                                    .min(600.0),
                            ),
                        });
                        if samples.len() > 16 {
                            samples.pop_front();
                        }
                        if a.task.shard.kind == ShardKind::Data {
                            commit_data(&a.task.shard, &a.path, output)?;
                            group.failed.remove(&id);
                            state.completed.insert(id);
                            persist_restore_state(&state_path, &mut state)?;
                            fs::remove_file(&a.path)?;
                        } else {
                            group.parity.insert(a.task.shard.slot as usize, a.path);
                        }
                    }
                    Err(error) => {
                        if a.task.attempt < retries.max(1) {
                            if let Some(delay) = scheduler::read_retry(&error, a.task.attempt) {
                                let mut task = a.task;
                                task.attempt += 1;
                                task.ready = Instant::now() + delay;
                                pending.push_back(task);
                                return Ok(());
                            }
                        }
                        if !is_restore_unavailable(&error) {
                            return Err(error);
                        }
                        if a.task.shard.kind == ShardKind::Data {
                            group.failed.insert(id);
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = handled {
                fatal = Some(error);
            }
        }
        drop(work_tx);
    });
    if let Some(error) = fatal {
        return Err(error);
    }
    if data_shards(manifest)
        .iter()
        .any(|s| !state.completed.contains(&s.index))
    {
        bail!("incomplete hedged restore");
    }
    fs::remove_file(state_path)?;
    if !crate::backup::transfer::quiet() {
        println!("restored={}", output.display());
    }
    Ok(())
}

/// Copies a verified staged data shard into `output` at its offset; fails if
/// the staged file is not exactly the shard size.
fn commit_data(shard: &Shard, staged: &Path, output: &Path) -> Result<()> {
    let mut input = File::open(staged)?;
    let target = OpenOptions::new().read(true).write(true).open(output)?;
    let mut buffer = vec![0; IO_BUFFER];
    let mut copied = 0;
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        if copied + n as u64 > shard.size {
            bail!("staged shard grew before commit");
        }
        crate::utils::write_all_at(&target, &buffer[..n], shard.offset + copied)?;
        copied += n as u64;
    }
    if copied != shard.size {
        bail!("staged shard shortened before commit");
    }
    Ok(())
}

/// Use the recent pool mean for an unobserved alias, not zero or infinity.
/// Durations are capped at 600 s and the window at 16 samples.
fn expected_time(samples: &VecDeque<Sample>, key: &str) -> Duration {
    if samples.len() < 4 {
        return Duration::ZERO;
    }
    let mut total = Duration::ZERO;
    let mut count = 0u32;
    for sample in samples.iter().filter(|s| s.remote == key) {
        total += sample.elapsed;
        count += 1;
    }
    if count == 0 {
        samples.iter().map(|s| s.elapsed).sum::<Duration>() / samples.len() as u32
    } else {
        total / count
    }
}

/// Prefer non-stalling aliases, spread concurrent requests, then prefer fast
/// verified reads. Preserve manifest order on ties. No candidate is excluded.
fn take_candidate(
    reader: &StorageReader,
    candidates: &mut VecDeque<Shard>,
    active: &BTreeMap<u32, Active>,
    pending: &VecDeque<Task>,
    samples: &VecDeque<Sample>,
    threshold: Duration,
) -> Option<Shard> {
    let rank = |shard: &Shard| {
            let key = scheduler::remote_key(&shard.remote);
            let mut lagging = false;
            let mut load = pending
                .iter()
                .filter(|t| {
                    t.shard.kind == ShardKind::Parity
                        && scheduler::remote_key(&t.shard.remote) == key
                })
                .count();
            for a in active
                .values()
                .filter(|a| scheduler::remote_key(&a.task.shard.remote) == key)
            {
                lagging |= a.lagging(threshold, samples.len() >= 4);
                load += 1;
            }
            (lagging, load, expected_time(samples, &key))
    };
    // Keep the existing delay/load/verified ordering as the stable baseline.
    // Only reorder the already-qualified parity slots of this exact group.
    if let Some(meter) = reader.performance().filter(|m| m.smart()) {
        if candidates.iter().all(|s| reader.comparable(s)) {
            let mut ranked: Vec<_> = candidates.iter().enumerate()
                .map(|(i,s)| (i, s, rank(s))).collect();
            ranked.sort_by_key(|item| item.2);
            let options: Vec<_> = ranked.into_iter().map(|(i,s,(slow,load,_))| (i,s,slow,load)).collect();
            if let Some(index) = meter.choose(&options, true) { return candidates.remove(index); }
        }
    }
    let index = candidates.iter().enumerate().min_by_key(|(_, s)| rank(s)).map(|(i, _)| i)?;
    candidates.remove(index)
}

/// Retry a previously retired candidate only after fresh alternatives run out.
fn take_deferred(group: &mut Group) -> Option<Shard> {
    let shard = group.deferred.pop_front()?;
    group.protected_parity.insert(shard.index);
    Some(shard)
}
