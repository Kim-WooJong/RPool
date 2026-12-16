//! One single-flight download. Publication requires exact verified bytes;
//! reconstruction is available only for demand, never for speculative reads.
use super::flight::{Flight, Outcome, ProgressSink};
use super::index::Admission;
use super::{check_name, entry_name, Inner, PARTIAL_PREFIX, SPACE_WAIT};
use crate::prelude::*;
use crate::storage::error::{StorageError, StorageErrorKind};
use crate::storage::reader::{check_read_context, is_restore_unavailable, StorageReader};
use std::time::Instant;

pub(super) struct Job {
    pub(super) shard: Shard,
    /// Other verified-content candidates from the same validated manifest.
    alternatives: Vec<Shard>,
    pub(super) group: Option<Manifest>,
    pub(super) workers: usize,
    pub(super) retries: u32,
}

impl Job {
    pub(super) fn new(
        m: &Manifest,
        s: &Shard,
        mode: Admission,
        workers: usize,
        retries: u32,
        reader: &StorageReader,
    ) -> Result<Self> {
        let group = match (mode, m.coding.is_some()) {
            (Admission::Demand, true) => Some(group_manifest(m, s.group)?),
            _ => None,
        };
        let alternatives = if mode == Admission::Demand {
            reader.alternatives(m, s)
        } else { vec![] };
        Ok(Self { shard: s.clone(), alternatives, group, workers, retries })
    }

    /// Try at most one more source, sequentially. A different source starts
    /// with a new private file; no prefix or range from either attempt escapes.
    fn staged(&self, reader: &StorageReader, flight: &Flight, root: &std::path::Path) -> Result<tempfile::NamedTempFile> {
        let fresh = || tempfile::Builder::new().prefix(PARTIAL_PREFIX).tempfile_in(root);
        let mut temp = fresh()?;
        if self.alternatives.is_empty() {
            flight.stream_to(File::open(temp.path())?);
            reader.verified_read(&self.shard, &mut ProgressSink { file: temp.as_file_mut(), flight })?;
            return Ok(temp);
        }
        let meter = reader.performance().context("unbound smart read")?;
        let options: Vec<_> = std::iter::once(&self.shard).chain(self.alternatives.iter())
            .enumerate().map(|(i, s)| (i, s, false, 0)).collect();
        let first = meter.choose(&options, false).unwrap_or(0);
        if let Err(error) = reader.verified_read(options[first].1, temp.as_file_mut()) {
            if !is_restore_unavailable(&error) { return Err(error); }
            check_read_context(reader.operation_context())?;
            drop(temp);
            temp = fresh()?;
            let remaining = if first == 0 { &options[1..] } else { &options[..1] };
            let Some(next) = meter.retry(remaining) else { return Err(error) };
            reader.verified_read(options[next].1, temp.as_file_mut())
                .map_err(|last| after_read_failure(last, &error, "equivalent read"))?;
        }
        Ok(temp)
    }
}

impl Inner {
    pub(super) fn run(
        &self,
        reader: &StorageReader,
        job: &Job,
        flight: &Arc<Flight>,
    ) -> Result<()> {
        let mut retire = Retire {
            inner: self,
            shard: &job.shard,
            flight,
            outcome: None,
        };
        let result = self.fetch(reader, job, flight);
        retire.outcome = Some(match &result {
            Ok(()) => Outcome::Published,
            Err(error) => Outcome::Failed {
                message: format!("{error:#}"),
                cause: error.downcast_ref::<StorageError>().cloned(),
                retry: flight.mode == Admission::Prefetch,
            },
        });
        drop(retire);
        result
    }

    /// Close unverified serving before invalidating windows, then retire
    /// before waking readers. No progress or range lock spans a state lock.
    pub(super) fn retire(&self, shard: &Shard, flight: &Arc<Flight>, outcome: Outcome) {
        let name = entry_name(shard);
        flight.stop_stream();
        self.windows.forget(&name);
        {
            let mut st = self.state();
            if st.flights.get(&name).is_some_and(|f| Arc::ptr_eq(f, flight)) {
                st.flights.remove(&name);
                if flight.mode == Admission::Prefetch {
                    st.prefetching = st.prefetching.saturating_sub(1);
                }
            }
        }
        flight.finish(outcome);
        self.space.notify_all();
    }

    fn fetch(&self, reader: &StorageReader, job: &Job, flight: &Flight) -> Result<()> {
        let context = reader.operation_context();
        check_read_context(context)?;
        let s = &job.shard;
        if self.valid(s)? {
            self.admit_entry(s)?;
            return Ok(());
        }
        let reservation = self.reserve_for(s.size, flight.mode, context)?;
        let ahead = flight.mode == Admission::Prefetch;
        if let Some(meter) = reader.performance() { meter.fetching(&entry_name(s), ahead); }
        let direct = job.staged(reader, flight, &self.root);
        match direct {
            Ok(temp) => {
                let result = (|| -> Result<()> {
                    temp.as_file().sync_all()?;
                    check_read_context(context)?;
                    temp.persist(self.path(s)).map_err(|e| e.error)?;
                    self.remember_verified(s)?;
                    self.admit_entry(s)
                })();
                if let Some(meter) = reader.performance().filter(|_| ahead) {
                    meter.prefetched(entry_name(s), s.size, result.is_ok());
                }
                drop(reservation);
                result
            }
            Err(error) => {
                if let Some(meter) = reader.performance().filter(|_| ahead) {
                    meter.prefetched(entry_name(s), s.size, false);
                }
                if flight.stop_stream() && is_corrupt(&error) {
                    eprintln!(
                        "warning: shard {} failed verification after part of it was served unverified; later reads reconstruct it",
                        s.object
                    );
                }
                self.windows.forget(&entry_name(s));
                // In particular, never hold a failed shard's reservation
                // while waiting for another group's recovery permit.
                drop(reservation);
                match &job.group {
                    Some(mini) if flight.mode == Admission::Demand && is_restore_unavailable(&error) => {
                        check_read_context(context)?;
                        let result = self.recover(reader, mini, job);
                        if let Some(meter) = reader.performance() { meter.recovery(result.is_ok()); }
                        result.map_err(|last| after_read_failure(last, &error, "recovery"))
                    }
                    _ => Err(error),
                }
            }
        }
    }

    /// Serialize nested RS pools per cache. A successful earlier recovery
    /// already published all its data, so a sibling can adopt its own entry
    /// instead of downloading the same group again. No disk pins while waiting.
    fn recovery_permit(&self, reader: &StorageReader) -> Result<Recovery<'_>> {
        let deadline = Instant::now() + SPACE_WAIT;
        let mut st = self.lock()?;
        while st.recovering {
            check_read_context(reader.operation_context())?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!("cache recovery slot busy");
            }
            st = self.wait_for_change(st, left)?;
        }
        st.recovering = true;
        Ok(Recovery(self))
    }

    fn recover(&self, reader: &StorageReader, mini: &Manifest, job: &Job) -> Result<()> {
        let _permit = self.recovery_permit(reader)?;
        let context = reader.operation_context();
        check_read_context(context)?;
        if self.valid(&job.shard)? {
            return self.admit_entry(&job.shard);
        }
        // Account for output, staged attempts, published data and both
        // journal images. No intermediate JSON manifest file is needed.
        let staged = mini.shards.iter().try_fold(0u64, |n, shard| {
            n.checked_add(
                shard.size.checked_mul(job.retries.max(1) as u64)
                    .context("recovery cache size overflow")?,
            ).context("recovery cache size overflow")
        })?;
        let required = mini.original_size.checked_mul(2)
            .and_then(|n| n.checked_add(staged))
            .and_then(|n| n.checked_add(8192 + mini.shards.len() as u64 * 32))
            .context("recovery cache size overflow")?;
        let _reservation = self.reserve_for(required, Admission::Demand, context)?;
        let stage = tempfile::tempdir_in(&self.root)?;
        let output = stage.path().join("group");
        crate::commands::get_manifest_with_storage(reader, mini, &output, job.workers, job.retries)?;
        for shard in crate::manifest::data_shards(mini) {
            check_read_context(context)?;
            self.publish(shard, &output, shard.offset)?;
        }
        Ok(())
    }

    /// Group-relative offsets still name the same exact content. A restore
    /// output is not by itself sufficient proof for an individual cache file.
    fn publish(&self, s: &Shard, source: &Path, offset: u64) -> Result<()> {
        check_name(s)?;
        if self.state().index.contains(&entry_name(s)) {
            return Ok(());
        }
        let mut temp = tempfile::Builder::new().prefix(PARTIAL_PREFIX).tempfile_in(&self.root)?;
        let mut input = File::open(source)?;
        input.seek(SeekFrom::Start(offset))?;
        let n = std::io::copy(&mut input.take(s.size), &mut temp)?;
        if n != s.size || crate::utils::hash_file_range(temp.path(), 0, s.size)? != s.blake3 {
            bail!("invalid recovered cache bytes");
        }
        temp.as_file().sync_all()?;
        temp.persist(self.path(s)).map_err(|e| e.error)?;
        self.remember_verified(s)?;
        self.admit_entry(s)?;
        self.windows.forget(&entry_name(s));
        Ok(())
    }
}

struct Recovery<'a>(&'a Inner);
impl Drop for Recovery<'_> {
    fn drop(&mut self) {
        self.0.state().recovering = false;
        self.0.space.notify_all();
    }
}

struct Retire<'a> {
    inner: &'a Inner,
    shard: &'a Shard,
    flight: &'a Arc<Flight>,
    outcome: Option<Outcome>,
}
impl Drop for Retire<'_> {
    fn drop(&mut self) {
        let outcome = self.outcome.take().unwrap_or_else(|| Outcome::Failed {
            message: "shard download aborted".into(),
            cause: None,
            retry: self.flight.mode == Admission::Prefetch,
        });
        self.inner.retire(self.shard, self.flight, outcome);
    }
}

/// Display the final, actionable error even to callers using Display without
/// its alternate form. Preserve its typed cause and only the first failure's
/// category; never append an earlier remote's address or message.
fn after_read_failure(last: anyhow::Error, first: &anyhow::Error, step: &str) -> anyhow::Error {
    let Some(kind) = first.downcast_ref::<StorageError>().map(StorageError::kind) else { return last };
    let message = format!("{last} ({step} after {kind:?})");
    last.context(message)
}

fn is_corrupt(error: &anyhow::Error) -> bool {
    error.downcast_ref::<StorageError>()
        .is_some_and(|e| e.kind() == StorageErrorKind::CorruptData)
}

/// A group with its real data and parity shards renumbered as one archive.
pub(super) fn group_manifest(m: &Manifest, group: u32) -> Result<Manifest> {
    let coding = m.coding.clone().context("plain archive has no recovery group")?;
    let mut shards = vec![];
    let mut offset = 0u64;
    for old in m.shards.iter().filter(|s| s.kind == ShardKind::Data && s.group == group) {
        let mut s = old.clone();
        s.index = shards.len() as u32;
        s.offset = offset;
        s.group = 0;
        offset += s.size;
        shards.push(s);
    }
    let data_count = shards.len();
    for old in m.shards.iter().filter(|s| s.group == group && s.kind == ShardKind::Parity) {
        let mut s = old.clone();
        s.index = (data_count + s.slot as usize - coding.data_shards) as u32;
        s.group = 0;
        shards.push(s);
    }
    let root = crate::manifest::content_root_v2(offset, m.shard_size, &Some(coding.clone()), &shards);
    let mini = Manifest {
        shared: None,
        version: 2,
        archive_id: format!("{}-group-{group}", m.archive_id),
        original_name: m.original_name.clone(),
        original_size: offset,
        shard_size: m.shard_size,
        created_unix: m.created_unix,
        content_root_blake3: root,
        coding: Some(coding),
        shards,
    };
    crate::manifest::validate_manifest(&mini)?;
    Ok(mini)
}
