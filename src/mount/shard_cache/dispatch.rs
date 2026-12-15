//! Foreground admission and bounded overlap for verified and interactive reads.
use super::fetch::Job;
use super::flight::{Outcome, Ready};
use super::prefetch::Motion;
use super::*;

#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    Inline(&'a StorageReader),
    Shared(&'a Arc<StorageReader>),
}

impl<'a> Source<'a> {
    fn reader(self) -> &'a StorageReader {
        match self {
            Self::Inline(r) => r,
            Self::Shared(r) => r.as_ref(),
        }
    }
}

struct Request<'a> {
    source: Source<'a>,
    manifest: &'a Manifest,
    workers: usize,
    retries: u32,
    /// Never enabled for a borrowed/verified reader.
    interactive: bool,
    chunks: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Priority {
    /// The foreground thread is about to copy this shard. May wait for a slot.
    Now,
    /// Still in the caller's range, but do not queue ahead of a waiting reader.
    Next,
    /// Outside the caller's range; no reconstruction or demand eviction.
    Ahead,
}

/// One extra scoped helper for a verified request, bounded across the cache.
struct Helper<'a>(&'a Inner);
impl Drop for Helper<'_> {
    fn drop(&mut self) {
        self.0.state().helpers -= 1;
        self.0.space.notify_all();
    }
}

impl ShardCache {
    pub(super) fn read_with(
        &self,
        source: Source<'_>,
        m: &Manifest,
        offset: u64,
        count: usize,
        workers: usize,
        retries: u32,
    ) -> Result<Vec<u8>> {
        let context = source.reader().operation_context();
        check_read_context(context)?;
        crate::manifest::validate_manifest(m)?;
        if count == 0 || offset >= m.original_size {
            return Ok(vec![]);
        }
        let count = (count as u64).min(m.original_size - offset) as usize;
        let end = offset.checked_add(count as u64).context("range overflow")?;
        // Validation established sorted offsets and non-overflowing extents.
        // Exclude empty spans and parity before binary-searching both edges.
        let data: Vec<_> = m.shards.iter()
            .filter(|s| s.kind == ShardKind::Data && s.size != 0).collect();
        let first = data.partition_point(|s| s.offset + s.size <= offset);
        let last = data.partition_point(|s| s.offset < end);
        let range = &data[first..last];
        let mut covered = offset;
        for &s in range {
            check_name(s)?;
            if s.offset.max(offset) != covered {
                bail!("incomplete verified range");
            }
            covered = end.min(s.offset + s.size);
        }
        if covered != end {
            bail!("incomplete verified range");
        }
        let mut result = Vec::new();
        result.try_reserve_exact(count).context("cannot allocate read buffer")?;
        result.resize(count, 0);
        let mut request = Request {
            source, manifest: m, workers: workers.clamp(1, MAX_DEMAND), retries,
            interactive: false, chunks: 0,
        };
        match source {
            Source::Inline(_) => self.inner.inline(&request, range, offset, &mut result)?,
            Source::Shared(_) => {
                // VirtualDrive supplies archive offsets, not the PackSlice or
                // member id. A pack prefix can only restrict speculation; it
                // never authorizes a read or changes physical cache identity.
                let pack = m.archive_id.starts_with("virtual-pack-");
                let key = prefetch::stream_key(m);
                let policy = if pack { Ahead::Off } else {
                    self.ahead.get(&key).copied().unwrap_or_default()
                };
                request.interactive = self.inner.serve_prefix && (!pack
                    || self.inner.ranged_only.load(std::sync::atomic::Ordering::Relaxed));
                let (motion, due) = if policy != Ahead::Off {
                    self.inner.lock()?.sequential.observe(&key, offset, end, last)
                } else {
                    (Motion::Random, false)
                };
                if policy == Ahead::Normal {
                    request.chunks = match motion {
                        Motion::Cold => 1,
                        Motion::Forward => 2,
                        Motion::Random => 0,
                    }.min(request.workers);
                }
                let width = if !due { 0 } else if policy == Ahead::One { 1 } else {
                    request.workers.min(MAX_PREFETCH)
                };
                self.inner.shared(&request, range, offset, &mut result, &data[last..], width)?;
            }
        }
        check_read_context(context)?;
        Ok(result)
    }
}

impl Inner {
    fn helper(&self, a: &Shard, b: &Shard, workers: usize) -> Option<Helper<'_>> {
        if workers < 2 || a.blake3 == b.blake3 || a.size.checked_add(b.size)? > self.limit / 2 {
            return None;
        }
        let mut st = self.state();
        if st.helpers >= (workers - 1).min(MAX_PREFETCH) || st.waiting != 0 || st.recovering
            || st.flights.len() >= workers || st.index.contains(&entry_name(b))
            || st.index.kept().saturating_add(st.index.reserved()) > self.limit / 2
        {
            return None;
        }
        st.helpers += 1;
        Some(Helper(self))
    }

    /// Only the exact demanded slices are touched. The helper shares the
    /// existing single-flight table and writes a disjoint part of the final
    /// result. All threads join before returning any bytes or any error.
    fn inline(
        self: &Arc<Self>,
        req: &Request<'_>,
        range: &[&Shard],
        offset: u64,
        out: &mut [u8],
    ) -> Result<()> {
        let end = offset + out.len() as u64;
        let mut i = 0;
        while i < range.len() {
            let a = range[i];
            let start = offset.max(a.offset);
            let left = (start - offset) as usize;
            let middle = (end.min(a.offset + a.size) - offset) as usize;
            if let Some(&b) = range.get(i + 1) {
                if let Some(_permit) = self.helper(a, b, req.workers) {
                    let right = (end.min(b.offset + b.size) - offset) as usize;
                    let (first, second) = out[left..right].split_at_mut(middle - left);
                    let pair = std::thread::scope(|scope| -> Option<Result<()>> {
                        let worker = std::thread::Builder::new().name("rpool-verified-next".into())
                            .spawn_scoped(scope, move || self.read_shard(req, b, 0, second, None)).ok()?;
                        let current = self.read_shard(req, a, start - a.offset, first, None);
                        let next = worker.join().unwrap_or_else(|_| Err(anyhow!("verified read worker panicked")));
                        Some(current.and(next))
                    });
                    if let Some(done) = pair {
                        done?;
                        i += 2;
                        continue;
                    }
                    // Thread creation failed before either slice was touched.
                }
            }
            self.read_shard(req, a, start - a.offset, &mut out[left..middle], None)?;
            i += 1;
        }
        Ok(())
    }

    /// Start all immediately useful work before speculative work. When the
    /// range straddles a boundary, arm the next window as soon as the tail
    /// fits the demand pipeline, not after copying every preceding shard.
    fn shared(
        self: &Arc<Self>,
        req: &Request<'_>,
        range: &[&Shard],
        offset: u64,
        out: &mut [u8],
        following: &[&Shard],
        width: usize,
    ) -> Result<()> {
        let end = offset + out.len() as u64;
        let mut planned = false;
        // At most workers - 1 handles. Preserve even fast failures until the
        // caller reaches that slice, rather than reissuing a retired demand.
        let mut scheduled = BTreeMap::new();
        for (i, &s) in range.iter().enumerate() {
            let start = offset.max(s.offset);
            let within = start - s.offset;
            let current = if let Some(flight) = scheduled.remove(&i) {
                Some(flight)
            } else if req.interactive && self.seek_only(within) {
                None
            } else {
                self.start(req, s, Priority::Now)?
            };
            let mut bytes = s.size;
            let mut through = i + 1;
            for &next in range[i + 1..].iter().take(req.workers - 1) {
                bytes = bytes.saturating_add(next.size);
                if bytes > self.limit / 2 {
                    break;
                }
                if let std::collections::btree_map::Entry::Vacant(slot) = scheduled.entry(through) {
                    if let Some(flight) = self.start(req, next, Priority::Next)? {
                        slot.insert(flight);
                    }
                }
                through += 1;
            }
            if !planned && width > 0 && through == range.len() {
                // If the demand pipeline still occupies every slot, try
                // again after copying the current part of this same read.
                let room = {
                    let st = self.lock()?;
                    st.flights.len().saturating_sub(st.prefetching) < req.workers
                };
                planned = room;
                let count = if room { width } else { 0 };
                for next in prefetch::window(following, count, self.limit / PREFETCH_SHARE) {
                    if self.start(req, next, Priority::Ahead).is_err() {
                        break;
                    }
                }
            }
            let left = (start - offset) as usize;
            let right = (end.min(s.offset + s.size) - offset) as usize;
            self.read_shard(req, s, within, &mut out[left..right], current)?;
        }
        Ok(())
    }

    /// Bound demand and speculative work separately. No deferred thread or
    /// shard clone is created to wait on an unavailable speculative slot.
    fn start(
        self: &Arc<Self>,
        req: &Request<'_>,
        s: &Shard,
        priority: Priority,
    ) -> Result<Option<Arc<Flight>>> {
        check_name(s)?;
        let context = req.source.reader().operation_context();
        let name = entry_name(s);
        let mode = if priority == Priority::Ahead { Admission::Prefetch } else { Admission::Demand };
        let deadline = Instant::now() + SPACE_WAIT;
        let mut st = self.lock()?;
        let mut prepared = None;
        let job = loop {
            check_read_context(context)?;
            if let Some(flight) = st.flights.get(&name) {
                return Ok(Some(Arc::clone(flight)));
            }
            if st.index.contains(&name) {
                return Ok(None);
            }
            let demand = st.flights.len().saturating_sub(st.prefetching);
            if priority != Priority::Now && (st.waiting != 0 || st.recovering) {
                return Ok(None);
            }
            if mode == Admission::Prefetch {
                let bytes = st.flights.values().filter(|f| f.mode == Admission::Prefetch)
                    .fold(s.size, |n, f| n.saturating_add(f.size));
                if st.prefetching >= req.workers.min(MAX_PREFETCH)
                    || bytes > self.limit / PREFETCH_SHARE || demand >= req.workers
                {
                    return Ok(None);
                }
            } else if demand >= req.workers {
                if priority != Priority::Now {
                    return Ok(None);
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    bail!("cache download slots busy");
                }
                st = self.wait_for_change(st, left)?;
                continue;
            }
            if let Some(job) = prepared.take() {
                break job;
            }
            // Group manifest construction can hash and allocate. Recheck
            // admission after preparing it outside the state mutex.
            drop(st);
            prepared = Some(Job::new(req.manifest, s, mode, req.workers, req.retries)?);
            st = self.lock()?;
        };
        let flight = Arc::new(Flight::new(mode, s.size));
        st.flights.insert(name, Arc::clone(&flight));
        if mode == Admission::Prefetch {
            st.prefetching += 1;
        }
        drop(st);
        match req.source {
            Source::Inline(reader) => self.run(reader, &job, &flight)?,
            Source::Shared(reader) => {
                let (inner, reader, running) = (Arc::clone(self), Arc::clone(reader), Arc::clone(&flight));
                let spawned = std::thread::Builder::new().name("rpool-shard-fetch".into())
                    .spawn(move || { let _ = inner.run(&reader, &job, &running); });
                if let Err(error) = spawned {
                    self.retire(s, &flight, Outcome::Failed {
                        message: format!("{error:#}"), retry: mode == Admission::Prefetch,
                    });
                    return Err(error.into());
                }
            }
        }
        Ok(Some(flight))
    }

    fn read_shard(
        self: &Arc<Self>,
        req: &Request<'_>,
        s: &Shard,
        within: u64,
        out: &mut [u8],
        mut current: Option<Arc<Flight>>,
    ) -> Result<()> {
        enum Step {
            Cached,
            Join(Arc<Flight>),
            Missing,
        }
        let name = entry_name(s);
        let context = req.source.reader().operation_context();
        let end = within + out.len() as u64;
        let mut allow_range = req.interactive;
        for _ in 0..8 {
            check_read_context(context)?;
            let step = if let Some(flight) = current.take() {
                Step::Join(flight)
            } else {
                let mut st = self.lock()?;
                if let Some(flight) = st.flights.get(&name) {
                    Step::Join(Arc::clone(flight))
                } else if st.index.pin(&name) {
                    Step::Cached
                } else {
                    Step::Missing
                }
            };
            match step {
                Step::Cached => {
                    let copied = self.copy_cached(s, within, out);
                    let accessed = matches!(copied, Ok(true)).then(SystemTime::now);
                    let mut st = self.state();
                    st.index.unpin(&name, accessed);
                    if matches!(copied, Ok(false)) {
                        st.index.forget(&name);
                    }
                    drop(st);
                    self.space.notify_all();
                    if copied? {
                        return Ok(());
                    }
                }
                Step::Missing => {
                    if let Source::Shared(reader) = req.source {
                        if allow_range && self.seek_only(within) {
                            if self.windows.read(reader, &name, s, within, out, req.retries, req.chunks, None)? {
                                return Ok(());
                            }
                            // Never repeat a failed range in the Join branch.
                            allow_range = false;
                        }
                    }
                    current = self.start(req, s, Priority::Now)?;
                }
                Step::Join(flight) => {
                    if let Source::Shared(reader) = req.source {
                        if allow_range && within >= flight.written().saturating_add(ranged::NEAR) {
                            if self.windows.read(reader, &name, s, within, out, req.retries, req.chunks, Some(&flight))? {
                                flight.mark_served();
                                return Ok(());
                            }
                            allow_range = false;
                        }
                    }
                    match flight.wait(end, req.interactive && allow_range && end < s.size, context)? {
                        Ready::Prefix(file) => {
                            crate::utils::read_exact_at(&file, out, within)?;
                            return Ok(());
                        }
                        Ready::Done(Outcome::Published) => {}
                        Ready::Done(Outcome::Failed { retry: true, .. }) => allow_range = false,
                        Ready::Done(Outcome::Failed { message, .. }) => bail!("{message}"),
                    }
                }
            }
        }
        bail!("cache entry of shard {} kept changing during the read", s.object)
    }
}
