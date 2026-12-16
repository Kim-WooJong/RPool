//! Exercise the mount's real admission, verification, recovery and health paths.
//! The registry has no legacy resolver. Each numbered store owns a separate
//! memory backend; the trace is independent of the production meter.
use super::*;
use crate::manifest::{content_root_v1, content_root_v2, validate_manifest};
use crate::monitor::performance::{Reason, Route, Snapshot};
use crate::storage::capabilities::BackendCapabilities;
use crate::storage::error::{StorageError, StorageErrorKind};
use crate::storage::memory::faults::{Fault, FaultBackend};
use crate::storage::memory::MemoryBackend;
use crate::storage::reference::{BackendId, ObjectKey, ObjectRef};
use crate::storage::registry::BackendRegistry;
use crate::storage::traits::*;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;

const WATCHDOG: Duration = Duration::from_secs(5);
type Trace = Arc<Mutex<Vec<(usize, bool)>>>;

struct Probe {
    slot: usize,
    inner: FaultBackend,
    trace: Trace,
    pause: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}

impl Probe {
    /// Pause after writing into the real sink, before verification can finish.
    /// Neither a broken read path nor a panic in the controller can strand it.
    fn pause_once(&self) -> (Receiver<()>, Sender<()>) {
        let (notify, reached) = channel();
        let (release, resume) = channel();
        *self.pause.lock().unwrap() = Some((notify, resume));
        (reached, release)
    }
}

impl StorageBackend for Probe {
    fn id(&self) -> BackendId {
        self.inner.id()
    }
    fn capabilities(&self) -> BackendCapabilities {
        self.inner.capabilities()
    }
    fn read(
        &self,
        ctx: &OperationContext,
        key: &ObjectKey,
        range: &ReadRange,
        sink: &mut dyn Write,
    ) -> Result<ReadReceipt, StorageError> {
        self.trace.lock().unwrap().push((self.slot, true));
        let pause = self.pause.lock().unwrap().take();
        let result = self.inner.read(ctx, key, range, sink);
        if let Some((notify, resume)) = pause {
            notify.send(()).unwrap();
            resume.recv_timeout(WATCHDOG).expect("probe not released");
        }
        self.trace.lock().unwrap().push((self.slot, false));
        result
    }
    fn stat(&self, ctx: &OperationContext, key: &ObjectKey) -> Result<ObjectMetadata, StorageError> {
        self.inner.stat(ctx, key)
    }
    fn read_all(
        &self, ctx: &OperationContext, key: &ObjectKey, limit: Option<usize>,
    ) -> Result<Vec<u8>, StorageError> {
        self.inner.read_all(ctx, key, limit)
    }
    fn write(
        &self, ctx: &OperationContext, key: &ObjectKey, source: &mut dyn Read, opts: &WriteOptions,
    ) -> Result<WriteReceipt, StorageError> {
        self.inner.write(ctx, key, source, opts)
    }
    fn delete(&self, ctx: &OperationContext, key: &ObjectKey) -> Result<(), StorageError> {
        self.inner.delete(ctx, key)
    }
    fn list(
        &self, ctx: &OperationContext, prefix: &str, page: Option<&str>,
    ) -> Result<ListPage, StorageError> {
        self.inner.list(ctx, prefix, page)
    }
    fn copy(
        &self, ctx: &OperationContext, src: &ObjectKey, dst: &ObjectKey,
    ) -> Result<CopyReceipt, StorageError> {
        self.inner.copy(ctx, src, dst)
    }
    fn rename(
        &self, ctx: &OperationContext, src: &ObjectKey, dst: &ObjectKey,
    ) -> Result<(), StorageError> {
        self.inner.rename(ctx, src, dst)
    }
}

fn seal(m: &mut Manifest) {
    m.content_root_blake3 = match m.version {
        1 => content_root_v1(&m.shards),
        2 => content_root_v2(m.original_size, m.shard_size, &m.coding, &m.shards),
        _ => unreachable!(),
    };
    validate_manifest(m).unwrap();
}

fn missing() -> Fault {
    Fault::Error(StorageError::not_found("synthetic"))
}

fn limited() -> Fault {
    Fault::Error(StorageError::RateLimited {
        retry_after: Some(Duration::from_secs(90)),
        detail: "synthetic".into(),
    })
}

struct Fixture {
    m: Manifest,
    probes: Vec<Arc<Probe>>,
    trace: Trace,
    reader: Arc<StorageReader>,
    cache: ShardCache,
    _tmp: tempfile::TempDir,
}

impl Fixture {
    fn plain(objects: &[&[u8]], smart: bool, faults: Vec<(usize, Fault)>) -> Self {
        Self::new(objects, None, smart, faults)
    }

    fn rs(smart: bool, faults: Vec<(usize, Fault)>) -> Self {
        let mut blocks = [*b"ABCD", *b"EFGH", [0; 4], [0; 4]];
        ReedSolomon::new(2, 2).unwrap().encode(&mut blocks).unwrap();
        let coding = Coding {
            algorithm: RS_ALGORITHM.into(),
            data_shards: 2,
            parity_shards: 2,
            stripe_size: 2,
        };
        Self::new(&blocks.each_ref().map(|b| b.as_slice()), Some(coding), smart, faults)
    }

    fn new(objects: &[&[u8]], coding: Option<Coding>, smart: bool, faults: Vec<(usize, Fault)>) -> Self {
        let data = objects.len() - coding.as_ref().map_or(0, |c| c.parity_shards);
        let mut rules = BTreeMap::<usize, Vec<(ObjectKey, Fault)>>::new();
        let key = ObjectKey::new("native/part").unwrap();
        for (slot, fault) in faults {
            rules.entry(slot).or_default().push((key.clone(), fault));
        }
        let mut registry = BackendRegistry::new();
        let mut bindings = BTreeMap::new();
        let mut shards = vec![];
        let mut remotes = vec![];
        let mut probes = vec![];
        let trace = Trace::default();
        let mut offset = 0;
        for (i, &bytes) in objects.iter().enumerate() {
            let id = BackendId::new(format!("m7-{i}")).unwrap();
            let backend = Arc::new(MemoryBackend::new(id.clone()));
            backend.write(&OperationContext::none(), &key, &mut std::io::Cursor::new(bytes),
                &WriteOptions::default()).unwrap();
            let probe = Arc::new(Probe {
                slot: i,
                inner: FaultBackend::keyed_reads(backend, rules.remove(&i).unwrap_or_default()),
                trace: Arc::clone(&trace),
                pause: Mutex::default(),
            });
            registry.register(probe.clone()).unwrap();
            probes.push(probe);
            let remote = format!("store{i}:pool");
            let object = format!("{remote}/archive/part-{i}");
            bindings.insert(object.clone(), ObjectRef::new(id, key.clone()));
            remotes.push(remote.clone());
            let size = bytes.len() as u64;
            shards.push(Shard {
                index: i as u32,
                offset: if i < data { offset } else { 0 },
                size,
                remote,
                object,
                blake3: blake3::hash(bytes).to_hex().to_string(),
                kind: if i < data { ShardKind::Data } else { ShardKind::Parity },
                group: 0,
                slot: i as u16,
            });
            if i < data {
                offset += size;
            }
        }
        assert!(rules.is_empty());
        let mut m = Manifest {
            version: 2,
            archive_id: "m7-smart".into(),
            original_name: "input".into(),
            original_size: offset,
            shard_size: shards[0].size,
            created_unix: 0,
            content_root_blake3: String::new(),
            coding,
            shards,
            shared: None,
        };
        seal(&mut m);
        let reader = StorageReader::from_registry(registry, bindings, OperationContext::none())
            .with_test_meter(&remotes, smart);
        let tmp = tempfile::tempdir().unwrap();
        let cache = ShardCache::new(tmp.path().to_owned(), 32 << 20).unwrap();
        Self { m, probes, trace, reader: Arc::new(reader), cache, _tmp: tmp }
    }

    fn read(&self, offset: u64, count: usize) -> Result<Vec<u8>> {
        // A single worker disables time-driven hedges during RS recovery.
        self.cache.read_shared(&self.reader, &self.m, offset, count, 1, 1)
    }

    fn sample(&self, index: usize) -> Result<()> {
        self.reader.verified_read(&self.m.shards[index], &mut std::io::sink())
    }

    fn snapshot(&self) -> Snapshot {
        self.reader.performance().unwrap().snapshot()
    }

    fn serial(&self, order: &[usize]) {
        let events: Vec<_> = order.iter().flat_map(|&i| [(i, true), (i, false)]).collect();
        assert_eq!(*self.trace.lock().unwrap(), events);
    }

    /// Per-store successes, failures and bytes from verified inputs only.
    fn counts(&self, expected: &[(u64, u64, u64)]) -> Snapshot {
        let s = self.snapshot();
        assert_eq!(s.untracked, 0);
        assert_eq!(s.stores.len(), expected.len());
        for (i, (row, &want)) in s.stores.iter().zip(expected).enumerate() {
            assert_eq!(row.storage, i as u32 + 1);
            assert_eq!(row.active, 0);
            assert_eq!((row.verified, row.failed, row.verified_bytes), want, "store {i}");
            assert_eq!(row.route, (want.0 + want.1 > 0).then_some(Route::Rclone));
        }
        s
    }

    fn error(&self, kind: StorageErrorKind) {
        let err = self.read(0, self.m.shards[0].size as usize).unwrap_err();
        assert_eq!(err.downcast_ref::<StorageError>().unwrap().kind(), kind);
        assert!(!self.cache.path(&self.m.shards[0]).exists());
    }
}

#[test]
fn equivalent_retry_is_serial_and_reuses_verified_content_across_offsets() {
    let f = Fixture::plain(&[b"ABCD", b"ABCD", b"ABCD"], true, vec![(0, missing())]);
    assert_eq!(f.read(0, 4).unwrap(), b"ABCD");
    assert_eq!(f.read(1, 2).unwrap(), b"BC");
    assert_eq!(f.read(8, 4).unwrap(), b"ABCD");
    f.serial(&[0, 1]);
    let s = f.counts(&[(0, 1, 0), (1, 0, 4), (0, 0, 0)]);
    assert_eq!((s.cache_misses, s.cache_hits), (1, 2));
    assert_eq!((s.choices, s.switches), (2, 1));
    let c = s.last_choice.unwrap();
    assert_eq!((c.reason, c.storage, c.candidates, c.parity), (Reason::Retry, 2, 2, false));
    assert_eq!(s.stores[0].cooldown_secs, 0);
}

#[test]
fn failed_alternative_never_cascades_to_a_third_store_or_publishes_bad_bytes() {
    for fault in [Fault::ShortRead(3), Fault::CorruptRead] {
        let f = Fixture::plain(&[b"ABCD", b"ABCD", b"ABCD"], true,
            vec![(0, missing()), (1, fault)]);
        f.error(StorageErrorKind::CorruptData);
        f.serial(&[0, 1]);
        let s = f.counts(&[(0, 1, 0), (0, 1, 0), (0, 0, 0)]);
        assert_eq!((s.choices, s.switches), (2, 1));
        assert_eq!(s.stores[1].cooldown_secs, 0);
    }
}

#[test]
fn fatal_errors_survive_the_flight_without_substitution_or_recovery() {
    for error in [
        StorageError::Authentication { detail: "synthetic".into() },
        StorageError::PermissionDenied { path: "synthetic".into() },
        StorageError::Cancelled { detail: "synthetic".into() },
        StorageError::invalid_input("synthetic"),
        StorageError::unknown_outcome("synthetic"),
        StorageError::Other { detail: "local failure".into() },
    ] {
        let kind = error.kind();
        for coded in [false, true] {
            let faults = vec![(0, Fault::Error(error.clone()))];
            let f = if coded { Fixture::rs(true, faults) }
                else { Fixture::plain(&[b"ABCD", b"ABCD"], true, faults) };
            f.error(kind);
            f.serial(&[0]);
            let s = f.snapshot();
            assert_eq!((s.recoveries, s.recovery_errors, s.switches), (0, 0, 0));
            assert_eq!(s.stores[0].failed, u64::from(kind != StorageErrorKind::Cancelled));
            assert_eq!(s.stores[0].cooldown_secs, 0);
            assert!(s.stores[1..].iter().all(|row| row.route.is_none()));
        }
    }
}

#[test]
fn off_v1_different_content_wrong_size_and_unbound_root_never_substitute() {
    for case in ["off", "v1", "hash", "size", "root"] {
        let other: &[u8] = match case {
            "hash" => b"EFGH",
            "size" => b"ABC",
            _ => b"ABCD",
        };
        let mut f = Fixture::plain(&[b"ABCD", other], case != "off", vec![(0, missing())]);
        match case {
            "v1" => f.m.version = 1,
            // Root-valid metadata with the same digest but a different extent.
            "size" => f.m.shards[1].blake3 = f.m.shards[0].blake3.clone(),
            // The object is still registry-bound but outside the declared pool root.
            "root" => f.m.shards[1].remote = "store1:other".into(),
            _ => {}
        }
        seal(&mut f.m);
        f.error(StorageErrorKind::NotFound);
        f.serial(&[0]);
        let s = f.counts(&[(0, 1, 0), (0, 0, 0)]);
        assert_eq!(s.smart, case != "off");
        assert_eq!((s.choices, s.switches), (0, 0), "{case}");
    }
}

#[test]
fn corrupt_prefix_is_private_until_the_second_source_verifies() {
    let f = Fixture::plain(&[b"ABCD", b"ABCD"], true, vec![(0, Fault::CorruptRead)]);
    let (reached, release) = f.probes[0].pause_once();
    thread::scope(|scope| {
        let request = scope.spawn(|| f.read(0, 1));
        reached.recv_timeout(WATCHDOG).unwrap();
        let name = entry_name(&f.m.shards[0]);
        let written = f.cache.inner.state().flights[&name].written();
        let early = request.is_finished();
        let published = f.cache.path(&f.m.shards[0]).exists();
        let during = f.snapshot();
        release.send(()).unwrap();
        assert_eq!(request.join().unwrap().unwrap(), b"A");
        assert!(!early && !published);
        assert_eq!(written, 0, "unverified bytes entered the interactive stream");
        assert_eq!(during.stores[0].active, 1);
        assert_eq!(during.stores[1].route, None);
        assert_eq!(during.last_choice.unwrap().reason, Reason::Original);
    });
    assert_eq!(f.read(0, 4).unwrap(), b"ABCD");
    f.serial(&[0, 1]);
    f.counts(&[(0, 1, 0), (1, 0, 4)]);
}

#[test]
fn equivalent_seek_cannot_bypass_verification_via_ranged_only_mode() {
    let offset = ranged::NEAR + 17;
    let mut bytes = vec![0; offset as usize + 32];
    bytes[offset as usize] = 0xab;
    let f = Fixture::plain(&[&bytes, &bytes], true, vec![(0, Fault::CorruptRead)]);
    f.cache.set_seek_ranged_only(true);
    // Corruption is outside the requested byte. Returning the right slice
    // alone would therefore not establish that the full input was verified.
    assert_eq!(f.read(offset, 1).unwrap(), [0xab]);
    assert_eq!(f.read(0, 1).unwrap(), [0]);
    f.serial(&[0, 1]);
    let s = f.counts(&[(0, 1, 0), (1, 0, bytes.len() as u64)]);
    assert_eq!((s.cache_misses, s.cache_hits, s.ahead_chunks), (1, 1, 0));
}

#[test]
fn speculative_failure_has_no_alternative_and_a_joiner_cannot_see_its_bad_prefix() {
    const SIZE: usize = 512 << 10;
    let first = vec![1; SIZE];
    let repeated = vec![2; SIZE];
    let f = Fixture::plain(&[&first, &repeated, &repeated], true,
        vec![(1, Fault::CorruptRead), (1, missing())]);
    // Prime only the disk cache, not the sequential detector. The two
    // advancing hits then earn exactly one following shard, with no disk
    // publication or background demand competing for its admission slot.
    assert_eq!(f.cache.read(&f.reader, &f.m, 0, 1, 1, 1).unwrap(), [1]);
    let (reached, release) = f.probes[1].pause_once();
    assert_eq!(f.read(0, 1).unwrap(), [1]);
    assert_eq!(f.read(1, 1).unwrap(), [1]);
    assert_eq!(f.read(2, 300 << 10).unwrap(), first[2..2 + (300 << 10)]);
    reached.recv_timeout(WATCHDOG).unwrap();
    let name = entry_name(&f.m.shards[1]);
    let flight = Arc::clone(&f.cache.inner.state().flights[&name]);
    let owners = Arc::strong_count(&flight);
    let ahead = f.snapshot();
    thread::scope(|scope| {
        let request = scope.spawn(|| f.read(SIZE as u64, 1));
        // The held prefetch cannot retire. Wait for the demand to actually
        // acquire its flight, not just for a thread to be spawned.
        let deadline = Instant::now() + WATCHDOG / 2;
        while Arc::strong_count(&flight) == owners && !request.is_finished()
            && Instant::now() < deadline
        {
            thread::yield_now();
        }
        let joined = Arc::strong_count(&flight) > owners;
        let early = request.is_finished();
        release.send(()).unwrap();
        assert_eq!(request.join().unwrap().unwrap(), [2]);
        assert!(joined && !early);
    });
    assert_eq!((ahead.ahead_shards, ahead.prefetch_started, ahead.choices), (1, 1, 0));
    // Only the new demand may switch: prefetch corrupt -> demand missing
    // -> verified alternate. A speculative switch would skip the second 1.
    f.serial(&[0, 1, 1, 2]);
    let n = SIZE as u64;
    let s = f.counts(&[(1, 0, n), (0, 2, 0), (1, 0, n)]);
    assert_eq!((s.prefetch_started, s.prefetch_failed, s.prefetch_used, s.prefetch_bytes),
        (1, 1, 0, 0));
    assert_eq!((s.choices, s.switches, s.recoveries), (2, 1, 0));
}

#[test]
fn rs_cooling_original_is_not_retried_and_healthy_second_parity_wins() {
    for smart in [false, true] {
        let f = Fixture::rs(smart, vec![(0, limited()), (2, limited())]);
        // Real failed sample for parity 0. The next read of either cooling
        // object would succeed, exposing unnecessary retries in the counts.
        let err = f.sample(2).unwrap_err();
        assert_eq!(err.downcast_ref::<StorageError>().unwrap().kind(), StorageErrorKind::RateLimited);
        assert_eq!(f.read(0, 4).unwrap(), b"ABCD");
        assert_eq!(f.read(0, 8).unwrap(), b"ABCDEFGH");
        let s = if smart {
            f.serial(&[2, 0, 1, 3]);
            let s = f.counts(&[(0, 1, 0), (1, 0, 4), (0, 1, 0), (1, 0, 4)]);
            let c = s.last_choice.unwrap();
            assert_eq!((c.storage, c.candidates, c.reason, c.parity), (4, 2, Reason::Cooling, true));
            assert_eq!((s.choices, s.switches), (1, 1));
            s
        } else {
            f.serial(&[2, 0, 0, 1]);
            let s = f.counts(&[(1, 1, 4), (1, 0, 4), (0, 1, 0), (0, 0, 0)]);
            assert_eq!((s.choices, s.switches), (0, 0));
            assert!(s.last_choice.is_none());
            s
        };
        assert_eq!((s.cache_misses, s.cache_hits), (1, 2));
        assert_eq!((s.recoveries, s.recovery_errors), (1, 0));
        assert!(s.stores[0].cooldown_secs > 0 && s.stores[2].cooldown_secs > 0);
    }
}

#[test]
fn rs_deferred_data_returns_only_after_both_parities_fail_verification() {
    let f = Fixture::rs(true, vec![(0, limited()), (2, Fault::CorruptRead), (3, Fault::ShortRead(3))]);
    assert_eq!(f.read(0, 4).unwrap(), b"ABCD");
    assert_eq!(f.read(0, 8).unwrap(), b"ABCDEFGH");
    f.serial(&[0, 1, 2, 3, 0]);
    let s = f.counts(&[(1, 1, 4), (1, 0, 4), (0, 1, 0), (0, 1, 0)]);
    assert_eq!((s.recoveries, s.recovery_errors, s.choices), (1, 0, 2));
    assert_eq!((s.cache_misses, s.cache_hits), (1, 2));
    let last = s.last_choice.unwrap();
    assert_eq!((last.storage, last.parity, last.reason), (4, true, Reason::Parity));
    assert!(s.stores[0].cooldown_secs > 0);
}

#[test]
fn rs_permission_failure_is_not_a_reason_to_try_another_parity_or_deferred_data() {
    let denied = StorageError::PermissionDenied { path: "synthetic".into() };
    let f = Fixture::rs(true, vec![(0, limited()), (2, Fault::Error(denied))]);
    f.error(StorageErrorKind::PermissionDenied);
    f.serial(&[0, 1, 2]);
    let s = f.counts(&[(0, 1, 0), (1, 0, 4), (0, 1, 0), (0, 0, 0)]);
    assert_eq!((s.recoveries, s.recovery_errors), (0, 1));
    assert!(!f.cache.path(&f.m.shards[1]).exists());
}

#[test]
fn oversized_equivalent_is_not_a_valid_prefix_even_when_the_digest_matches_it() {
    let f = Fixture::plain(&[b"ABCD", b"ABCD"], true, vec![(0, missing())]);
    f.probes[1].write(
        &OperationContext::none(),
        &ObjectKey::new("native/part").unwrap(),
        &mut std::io::Cursor::new(b"ABCD!"),
        &WriteOptions::default(),
    ).unwrap();
    f.error(StorageErrorKind::CorruptData);
    f.serial(&[0, 1]);
    f.counts(&[(0, 1, 0), (0, 1, 0)]);
}

#[test]
fn tied_equivalents_keep_the_requested_store_but_live_load_redirects_the_read() {
    for busy in [false, true] {
        let f = Fixture::plain(&[b"ABCD", b"ABCD"], true, vec![]);
        let s = if busy {
            let (reached, release) = f.probes[1].pause_once();
            thread::scope(|scope| {
                let active = scope.spawn(|| f.sample(1));
                reached.recv_timeout(WATCHDOG).unwrap();
                assert_eq!(f.snapshot().stores[1].active, 1);
                let bytes = f.read(4, 4);
                release.send(()).unwrap();
                active.join().unwrap().unwrap();
                assert_eq!(bytes.unwrap(), b"ABCD");
            });
            assert_eq!(*f.trace.lock().unwrap(), [(1, true), (0, true), (0, false), (1, false)]);
            f.counts(&[(1, 0, 4), (1, 0, 4)])
        } else {
            // Request the second occurrence: stable does not mean store #1.
            assert_eq!(f.read(4, 4).unwrap(), b"ABCD");
            f.serial(&[1]);
            f.counts(&[(0, 0, 0), (1, 0, 4)])
        };
        let c = s.last_choice.unwrap();
        let want = if busy { (Reason::LessBusy, 1) } else { (Reason::Original, 2) };
        assert_eq!((c.reason, c.storage), want);
        assert_eq!((s.choices, s.switches), (1, u64::from(busy)));
    }
}

#[test]
fn three_verified_like_size_samples_favor_the_faster_store() {
    let f = Fixture::plain(&[b"ABCD", b"ABCD"], true, vec![]);
    for _ in 0..3 {
        f.sample(1).unwrap();
        let (reached, release) = f.probes[0].pause_once();
        thread::scope(|scope| {
            let slow = scope.spawn(|| f.sample(0));
            reached.recv_timeout(WATCHDOG).unwrap();
            // An injected lower bound inside the measured transfer; no
            // wall-clock upper bound on the foreground request or test.
            thread::sleep(Duration::from_millis(30));
            release.send(()).unwrap();
            slow.join().unwrap().unwrap();
        });
    }
    let before = f.counts(&[(3, 0, 12), (3, 0, 12)]);
    let slow = before.stores[0].latency.p50_us.unwrap();
    let fast = before.stores[1].latency.p50_us.unwrap();
    assert!(slow >= 30_000 && slow.saturating_sub(fast) >= slow / 5,
        "injected latency separation not observed: slow={slow}, fast={fast}");
    assert_eq!(f.read(0, 4).unwrap(), b"ABCD");
    f.serial(&[1, 0, 1, 0, 1, 0, 1]);
    let s = f.counts(&[(3, 0, 12), (4, 0, 16)]);
    let c = s.last_choice.unwrap();
    assert_eq!((c.reason, c.storage, c.candidates), (Reason::Faster, 2, 2));
    assert_eq!((s.choices, s.switches), (1, 1));
}

#[test]
fn retry_skips_a_cooling_alternative_but_restores_a_displaced_originals_turn() {
    for cooled in [0, 1] {
        let f = Fixture::plain(&[b"ABCD", b"ABCD", b"ABCD"], true,
            vec![(cooled, limited()), (1 - cooled, missing())]);
        assert!(f.sample(cooled).is_err());
        assert_eq!(f.read(0, 4).unwrap(), b"ABCD");
        let s = if cooled == 0 {
            f.serial(&[0, 1, 0]);
            f.counts(&[(1, 1, 4), (0, 1, 0), (0, 0, 0)])
        } else {
            f.serial(&[1, 0, 2]);
            f.counts(&[(0, 1, 0), (0, 1, 0), (1, 0, 4)])
        };
        let c = s.last_choice.unwrap();
        assert_eq!(c.reason, Reason::Retry);
        assert_eq!(c.storage, if cooled == 0 { 1 } else { 3 });
        assert_eq!(s.choices, 2);
    }
}
