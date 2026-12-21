//! Foreground admission and bounded overlap for verified and interactive reads.
use super::fetch::Job;
use super::flight::{Outcome, Ready};
use super::ranged::RangeRead;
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

#[derive(Clone, Copy)]
struct Request<'a> {
    source: Source<'a>,
    manifest: &'a Manifest,
    workers: usize,
    retries: u32,
    /// Never enabled for a borrowed/verified reader.
    interactive: bool,
    chunks: usize,
    /// Only speculative work depends on the cursor still being current.
    ticket: &'a prefetch::Ticket,
}

/// Remember misses even if admission was deferred or another reader
/// published the shard between our first lookup and the copy.
#[derive(Default)]
struct Demand {
    flight: Option<Arc<Flight>>,
    missed: bool,
}

impl Demand {
    fn missed() -> Self {
        Self { flight: None, missed: true }
    }

    fn record(self, reader: &StorageReader, name: &str, verified: bool) {
        if let Some(meter) = reader.performance() {
            meter.cache(verified && !self.missed);
            if verified {
                meter.consumed(name);
            }
        }
    }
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
        let request = Request {
            source, manifest: m, workers: workers.clamp(1, MAX_DEMAND), retries,
            interactive: false, chunks: 0, ticket: &prefetch::Ticket::default(),
        };
        match source {
            Source::Inline(reader) => {
                if let Some(meter) = reader.performance() {
                    meter.window(0, 0);
                }
                self.inner.inline(&request, range, offset, &mut result)?;
            }
            Source::Shared(reader) => {
                // VirtualDrive supplies archive offsets, not the PackSlice or
                // member id. A pack prefix can only restrict speculation; it
                // never authorizes a read or changes physical cache identity.
                let pack = m.archive_id.starts_with("virtual-pack-");
                let key = prefetch::stream_key(m);
                let policy = if pack { Ahead::Off } else {
                    self.ahead.get(&key).copied().unwrap_or_default()
                };
                let interactive = self.inner.serve_prefix && (!pack
                    || self.inner.ranged_only.load(std::sync::atomic::Ordering::Relaxed));
                let smart = reader.performance().is_some_and(|meter| meter.smart());
                let (window, ticket) = if policy != Ahead::Off {
                    let tail = data[last - 1]; // nonempty coverage checked above
                    let remaining = tail.offset + tail.size - end;
                    let mut st = self.inner.lock()?;
                    let (mut window, ticket) = st.sequential.plan(&key, offset, end, last, smart, remaining);
                    if st.waiting != 0 || st.recovering {
                        if window.due {
                            st.sequential.deferred(&key, offset, end);
                        }
                        window = prefetch::Window::default();
                    }
                    (window, ticket)
                } else {
                    Default::default()
                };
                let chunks = if policy == Ahead::Normal { window.chunks.min(request.workers) } else { 0 };
                let request = Request { interactive, chunks, ticket: &ticket, ..request };
                let cap = if policy == Ahead::One { 1 } else { request.workers.min(MAX_PREFETCH) };
                let following = &data[last..];
                let width = prefetch::window(following, window.shards.min(cap),
                    self.inner.limit / PREFETCH_SHARE).count();
                self.inner.shared(&request, range, offset, &mut result, &following[..width], window.due)?;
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
            || st.flights.len() >= workers
            || st.index.kept().saturating_add(st.index.reserved()) > self.limit / 2
            || st.index.contains(&entry_name(b))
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
        let mut pending = Demand::default();
        while i < range.len() {
            let a = range[i];
            let start = offset.max(a.offset);
            let left = (start - offset) as usize;
            let middle = (end.min(a.offset + a.size) - offset) as usize;
            let mut following = Demand::default();
            if let Some(&b) = range.get(i + 1) {
                if let Some(_permit) = self.helper(a, b, req.workers) {
                    // The permit already observed b absent from the index.
                    // A racing publication before the worker runs is a miss.
                    let right = (end.min(b.offset + b.size) - offset) as usize;
                    let (first, second) = out[left..right].split_at_mut(middle - left);
                    let pair = std::thread::scope(|scope| -> Option<Result<()>> {
                        let worker = std::thread::Builder::new().name("rpool-verified-next".into())
                            .spawn_scoped(scope, move || self.read_shard(req, b, 0, second, Demand::missed())).ok()?;
                        let current = self.read_shard(req, a, start - a.offset, first, std::mem::take(&mut pending));
                        let next = worker.join().unwrap_or_else(|_| Err(anyhow!("verified read worker panicked")));
                        Some(current.and(next))
                    });
                    if let Some(done) = pair {
                        done?;
                        i += 2;
                        continue;
                    }
                    // Thread creation failed before either slice was touched.
                    following = Demand::missed();
                }
            }
            self.read_shard(req, a, start - a.offset, &mut out[left..middle], pending)?;
            pending = following;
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
        due: bool,
    ) -> Result<()> {
        let end = offset + out.len() as u64;
        let mut planned = !due || following.is_empty();
        let reader = req.source.reader();
        // At most workers - 1 handles. Preserve even fast failures until the
        // caller reaches that slice, rather than reissuing a retired demand.
        let mut scheduled = BTreeMap::<usize, Demand>::new();
        for (i, &s) in range.iter().enumerate() {
            let start = offset.max(s.offset);
            let within = start - s.offset;
            // Check the requested shard, not the owner of a shared flight.
            let mut slice = *req;
            slice.interactive = req.interactive && !reader.smart_equivalents(req.manifest, s);
            if i == 0 {
                if let Some(meter) = reader.performance() {
                    // Only the first slice can begin far enough into a shard
                    // to use ranged reads. Report width, not replan pulses.
                    let chunks = if slice.interactive && within >= ranged::NEAR {
                        ranged::ahead_width(s.size, end - s.offset, slice.chunks)
                    } else { 0 };
                    meter.window(following.len(), chunks);
                }
            }
            let mut current = scheduled.remove(&i).unwrap_or_default();
            if !(slice.interactive && self.seek_only(within)) {
                self.start(&slice, s, Priority::Now, &mut current)?;
            }
            let mut bytes = s.size;
            let mut through = i + 1;
            for &next in range[i + 1..].iter().take(req.workers - 1) {
                bytes = bytes.saturating_add(next.size);
                if bytes > self.limit / 2 {
                    break;
                }
                self.start(req, next, Priority::Next, scheduled.entry(through).or_default())?;
                through += 1;
            }
            if !planned && through == range.len() {
                // If the demand pipeline still occupies every slot, try
                // again after copying the current part of this same read.
                let room = {
                    let st = self.lock()?;
                    st.waiting == 0 && !st.recovering && st.prefetching < req.workers.min(MAX_PREFETCH)
                        && st.flights.len().saturating_sub(st.prefetching) < req.workers
                };
                planned = room;
                if room {
                    for &next in following {
                        if self.start(req, next, Priority::Ahead, &mut Demand::default()).is_err() {
                            break;
                        }
                    }
                }
            }
            let left = (start - offset) as usize;
            let right = (end.min(s.offset + s.size) - offset) as usize;
            self.read_shard(&slice, s, within, &mut out[left..right], current)?;
        }
        if !planned && req.ticket.current() {
            let key = prefetch::stream_key(req.manifest);
            self.lock()?.sequential.deferred(&key, offset, end);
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
        pending: &mut Demand,
    ) -> Result<()> {
        if pending.flight.is_some() {
            return Ok(());
        }
        check_name(s)?;
        let context = req.source.reader().operation_context();
        let name = entry_name(s);
        let mode = if priority == Priority::Ahead { Admission::Prefetch } else { Admission::Demand };
        if mode == Admission::Prefetch && req.source.reader().performance().is_some_and(|m| m.cooling(s)) {
            return Ok(());
        }
        let deadline = Instant::now() + SPACE_WAIT;
        let mut st = self.lock()?;
        let mut prepared = None;
        let (job, source) = loop {
            check_read_context(context)?;
            if let Some(flight) = st.flights.get(&name) {
                pending.missed = true;
                pending.flight = Some(Arc::clone(flight));
                return Ok(());
            }
            if st.index.contains(&name) {
                return Ok(());
            }
            pending.missed = true;
            let demand = st.flights.len().saturating_sub(st.prefetching);
            if priority != Priority::Now && (st.waiting != 0 || st.recovering) {
                return Ok(());
            }
            if mode == Admission::Prefetch {
                let bytes = st.flights.values().filter(|f| f.mode == Admission::Prefetch)
                    .fold(s.size, |n, f| n.saturating_add(f.size));
                if !req.ticket.current() || st.prefetching >= req.workers.min(MAX_PREFETCH)
                    || bytes > self.limit / PREFETCH_SHARE || demand >= req.workers
                {
                    return Ok(());
                }
            } else if demand >= req.workers {
                if priority != Priority::Now {
                    return Ok(());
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
            let job = Job::new(req.manifest, s, mode, req.workers, req.retries, req.source.reader())?;
            prepared = Some((job, ranged::source_id(req.manifest, s)));
            st = self.lock()?;
        };
        let flight = Arc::new(Flight::new(mode, s.size, source));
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
                        cause: None,
                        message: format!("{error:#}"), retry: mode == Admission::Prefetch,
                    });
                    return Err(error.into());
                }
            }
        }
        pending.flight = Some(flight);
        Ok(())
    }

    fn read_shard(
        self: &Arc<Self>,
        req: &Request<'_>,
        s: &Shard,
        within: u64,
        out: &mut [u8],
        mut current: Demand,
    ) -> Result<()> {
        enum Step {
            Cached,
            Join(Arc<Flight>),
            Missing,
        }
        let name = entry_name(s);
        let reader = req.source.reader();
        let context = reader.operation_context();
        let end = within + out.len() as u64;
        let mut allow_range = req.interactive;
        for _ in 0..8 {
            check_read_context(context)?;
            let step = if let Some(flight) = current.flight.take() {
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
                        current.record(reader, &name, true);
                        return Ok(());
                    }
                    current.missed = true;
                }
                Step::Missing => {
                    current.missed = true;
                    if let Source::Shared(reader) = req.source {
                        if allow_range && self.seek_only(within) {
                            let source = ranged::source_id(req.manifest, s);
                            if let RangeRead::Ready(()) = self.windows.read(
                                reader, &name, source, s, within, out, req.retries, (req.chunks, req.ticket), None,
                            )? {
                                current.record(reader, &name, false);
                                return Ok(());
                            }
                            // Never repeat a failed range in the Join branch.
                            allow_range = false;
                        }
                    }
                    self.start(req, s, Priority::Now, &mut current)?;
                }
                Step::Join(flight) => {
                    current.missed = true;
                    // A content-addressed flight can serve a different revision
                    // only after verification. Never mix its private prefix or
                    // range windows into the other revision's response.
                    let compatible = allow_range && flight.source == ranged::source_id(req.manifest, s);
                    if let Source::Shared(reader) = req.source {
                        if compatible && within >= ranged::NEAR {
                            let written = flight.written();
                            // A warm chunk can bridge a short gap without a new
                            // request. Near reads ending at EOF still verify.
                            if written < end && (end < s.size || within >= written.saturating_add(ranged::NEAR)) {
                                match self.windows.read(
                                    reader, &name, flight.source, s, within, out, req.retries,
                                    (req.chunks, req.ticket), Some(&flight),
                                )? {
                                    RangeRead::Ready(()) => {
                                        current.record(reader, &name, false);
                                        return Ok(());
                                    }
                                    RangeRead::Near => {}
                                    RangeRead::Fallback => allow_range = false,
                                }
                            }
                        }
                    }
                    match flight.wait(end, compatible && allow_range && end < s.size, context)? {
                        Ready::Prefix(file) => {
                            crate::utils::read_exact_at(&file, out, within)?;
                            current.record(reader, &name, false);
                            return Ok(());
                        }
                        Ready::Done(Outcome::Published) => {}
                        Ready::Done(Outcome::Failed { retry: true, .. }) => allow_range = false,
                        Ready::Done(Outcome::Failed { cause: Some(error), message, .. }) => {
                            if message == error.to_string() { return Err(error.into()); }
                            return Err(anyhow::Error::from(error).context(message));
                        }
                        Ready::Done(Outcome::Failed { message, .. }) => bail!("{message}"),
                    }
                }
            }
        }
        bail!("cache entry of shard {} kept changing during the read", s.object)
    }
}
