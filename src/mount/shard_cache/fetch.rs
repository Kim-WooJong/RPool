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
    ) -> Result<Self> {
        let group = match (mode, m.coding.is_some()) {
            (Admission::Demand, true) => Some(group_manifest(m, s.group)?),
            _ => None,
        };
        Ok(Self { shard: s.clone(), group, workers, retries })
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
        let mut temp = tempfile::Builder::new().prefix(PARTIAL_PREFIX).tempfile_in(&self.root)?;
        flight.stream_to(File::open(temp.path())?);
        let direct = reader.verified_read(
            s,
            &mut ProgressSink { file: temp.as_file_mut(), flight },
        );
        match direct {
            Ok(()) => {
                temp.as_file().sync_all()?;
                check_read_context(context)?;
                temp.persist(self.path(s)).map_err(|e| e.error)?;
                self.remember_verified(s)?;
                self.admit_entry(s)?;
                drop(reservation);
                Ok(())
            }
            Err(error) => {
                if flight.stop_stream() && is_corrupt(&error) {
                    eprintln!(
                        "warning: shard {} failed verification after part of it was served unverified; later reads reconstruct it",
                        s.object
                    );
                }
                self.windows.forget(&entry_name(s));
                // In particular, never hold a failed shard's reservation
                // while waiting for another group's recovery permit.
                drop(temp);
                drop(reservation);
                match &job.group {
                    Some(mini) if flight.mode == Admission::Demand && is_restore_unavailable(&error) => {
                        check_read_context(context)?;
                        self.recover(reader, mini, job)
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
            retry: self.flight.mode == Admission::Prefetch,
        });
        self.inner.retire(self.shard, self.flight, outcome);
    }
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
