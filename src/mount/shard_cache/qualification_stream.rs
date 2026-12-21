//! Bounded, deterministic qualification of interactive shard-cache reads:
//! sequential streaming, discontinuous seeks, mixed bursts and a sequential
//! reader racing a seeking reader. The backend is an in-process synthetic
//! store with a fixed first-byte delay and a fixed rate; there is no cloud,
//! no rclone, no network and no personal data.
//!
//! Only the surface shared by 2.31 and 2.33 is used (`ShardCache::new`,
//! `set_seek_ranged_only`, `read_shared`, `path`), so the same file builds
//! unchanged on both and the numbers can be compared. Data identity is a hard
//! check on every foreground read and on every shard published to disk.
//! Timing and request counts are only reported, never asserted.
//!
//! Run (output lines start with `QSTART`, `QCNT` or `QLAT`):
//! `cargo test --lib mount::shard_cache::qualification_stream::qualification_stream_measurement -- --ignored --nocapture --test-threads=1`
//! Optional: `RPOOL_QUALIFY_ROUNDS` (1..=10, default 3) and
//! `RPOOL_QUALIFY_OUT` (file the metric lines are also appended to).
use super::*;
use crate::storage::capabilities::BackendCapabilities;
use crate::storage::error::StorageError;
use crate::storage::memory::MemoryBackend;
use crate::storage::reference::{BackendId, ObjectKey, ObjectRef};
use crate::storage::registry::BackendRegistry;
use crate::storage::traits::*;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;
const SHARD: u64 = 8 * MIB;
const SHARDS: usize = 6;
/// The last shard is short and not aligned, to exercise the end of the file.
const TAIL: u64 = 3 * MIB + 123;
const TOTAL: u64 = SHARD * (SHARDS as u64 - 1) + TAIL;

/// Synthetic backend: fixed first-byte delay, then one piece per interval.
const FIRST_BYTE: Duration = Duration::from_millis(5);
const PIECE: usize = 256 << 10;
const PER_PIECE: Duration = Duration::from_millis(2);
/// Caller pause between foreground reads (a consumer is never infinitely fast).
const THINK: Duration = Duration::from_micros(250);
/// Typical kernel-sized interactive read.
const STEP: u64 = 128 << 10;
const WORKERS: usize = 4;
const RETRIES: u32 = 1;
const SEEKS: usize = 40;

struct Corpus {
    bytes: Vec<u8>,
    hashes: Vec<String>,
    memory: Arc<MemoryBackend>,
    id: BackendId,
}

impl Corpus {
    fn span(index: usize) -> (usize, usize) {
        let start = SHARD as usize * index;
        let end = if index + 1 == SHARDS { TOTAL as usize } else { start + SHARD as usize };
        (start, end)
    }
}

fn splitmix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn corpus() -> &'static Corpus {
    static CORPUS: OnceLock<Corpus> = OnceLock::new();
    CORPUS.get_or_init(|| {
        let mut bytes = Vec::with_capacity(TOTAL as usize + 8);
        let mut block = 0u64;
        while (bytes.len() as u64) < TOTAL {
            bytes.extend_from_slice(&splitmix(block ^ 0x5151_2026).to_le_bytes());
            block += 1;
        }
        bytes.truncate(TOTAL as usize);
        let id = BackendId::new("qualify").unwrap();
        let memory = Arc::new(MemoryBackend::new(id.clone()));
        let mut hashes = vec![];
        for index in 0..SHARDS {
            let (start, end) = Corpus::span(index);
            let key = ObjectKey::new(format!("q{index}")).unwrap();
            memory
                .write(
                    &OperationContext::none(),
                    &key,
                    &mut std::io::Cursor::new(&bytes[start..end]),
                    &WriteOptions::default(),
                )
                .unwrap();
            hashes.push(blake3::hash(&bytes[start..end]).to_hex().to_string());
        }
        Corpus { bytes, hashes, memory, id }
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Snap {
    requests: u64,
    ranged: u64,
    bytes: u64,
    peak: usize,
}

/// Counts every request and every byte accepted by the sink.
struct Synthetic {
    inner: Arc<MemoryBackend>,
    requests: AtomicU64,
    ranged: AtomicU64,
    bytes: AtomicU64,
    active: AtomicUsize,
    peak: AtomicUsize,
}

struct Active<'a>(&'a Synthetic);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Synthetic {
    fn new() -> Self {
        Self {
            inner: Arc::clone(&corpus().memory),
            requests: AtomicU64::new(0),
            ranged: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        }
    }
    fn snap(&self) -> Snap {
        Snap {
            requests: self.requests.load(Ordering::SeqCst),
            ranged: self.ranged.load(Ordering::SeqCst),
            bytes: self.bytes.load(Ordering::SeqCst),
            peak: self.peak.load(Ordering::SeqCst),
        }
    }
}

impl StorageBackend for Synthetic {
    fn id(&self) -> BackendId {
        self.inner.id()
    }
    fn capabilities(&self) -> BackendCapabilities {
        self.inner.capabilities()
    }
    fn stat(
        &self,
        ctx: &OperationContext,
        key: &ObjectKey,
    ) -> Result<ObjectMetadata, StorageError> {
        self.inner.stat(ctx, key)
    }
    fn read(
        &self,
        _ctx: &OperationContext,
        key: &ObjectKey,
        range: &ReadRange,
        sink: &mut dyn Write,
    ) -> Result<ReadReceipt, StorageError> {
        let index: usize = key
            .as_str()
            .strip_prefix('q')
            .and_then(|n| n.parse().ok())
            .filter(|n| *n < SHARDS)
            .ok_or_else(|| StorageError::Other { detail: format!("unknown key {}", key.as_str()) })?;
        let (base, end) = Corpus::span(index);
        let size = end - base;
        let from = (range.offset() as usize).min(size);
        let to = (range.end() as usize).min(size);
        self.requests.fetch_add(1, Ordering::SeqCst);
        if from != 0 || to < size {
            self.ranged.fetch_add(1, Ordering::SeqCst);
        }
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        let _active = Active(self);
        std::thread::sleep(FIRST_BYTE);
        let io = |e: std::io::Error| StorageError::Other { detail: e.to_string() };
        let data = &corpus().bytes[base + from..base + to];
        for (i, piece) in data.chunks(PIECE).enumerate() {
            if i > 0 {
                std::thread::sleep(PER_PIECE);
            }
            sink.write_all(piece).map_err(io)?;
            self.bytes.fetch_add(piece.len() as u64, Ordering::SeqCst);
        }
        Ok(ReadReceipt { bytes_read: data.len() as u64, version: None })
    }
    fn read_all(
        &self,
        ctx: &OperationContext,
        key: &ObjectKey,
        limit: Option<usize>,
    ) -> Result<Vec<u8>, StorageError> {
        self.inner.read_all(ctx, key, limit)
    }
    fn write(
        &self,
        ctx: &OperationContext,
        key: &ObjectKey,
        source: &mut dyn Read,
        options: &WriteOptions,
    ) -> Result<WriteReceipt, StorageError> {
        self.inner.write(ctx, key, source, options)
    }
    fn delete(&self, ctx: &OperationContext, key: &ObjectKey) -> Result<(), StorageError> {
        self.inner.delete(ctx, key)
    }
    fn list(
        &self,
        ctx: &OperationContext,
        prefix: &str,
        page: Option<&str>,
    ) -> Result<ListPage, StorageError> {
        self.inner.list(ctx, prefix, page)
    }
    fn copy(
        &self,
        ctx: &OperationContext,
        source: &ObjectKey,
        destination: &ObjectKey,
    ) -> Result<CopyReceipt, StorageError> {
        self.inner.copy(ctx, source, destination)
    }
    fn rename(
        &self,
        ctx: &OperationContext,
        source: &ObjectKey,
        destination: &ObjectKey,
    ) -> Result<(), StorageError> {
        self.inner.rename(ctx, source, destination)
    }
}

/// Foreground latencies (microseconds) of one reader.
#[derive(Default)]
struct Lat {
    micros: Vec<u64>,
    bytes: u64,
}

impl Lat {
    fn line(&self) -> String {
        assert!(!self.micros.is_empty(), "scenario performed no reads");
        let mut sorted = self.micros.clone();
        sorted.sort_unstable();
        let n = sorted.len();
        let at = |q: usize| sorted[(n * q).div_ceil(100).saturating_sub(1).min(n - 1)];
        let total: u64 = self.micros.iter().sum();
        format!(
            "reads={n} served={} first_us={} p50_us={} p95_us={} max_us={} mean_us={} sum_us={total}",
            self.bytes,
            self.micros[0],
            at(50),
            at(95),
            sorted[n - 1],
            total / n as u64,
        )
    }
}

struct Rig {
    backend: Arc<Synthetic>,
    manifest: Manifest,
    reader: Arc<StorageReader>,
    cache: ShardCache,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn new(limit: u64, ranged_only: bool) -> Self {
        let corpus = corpus();
        let backend = Arc::new(Synthetic::new());
        let mut bindings = BTreeMap::new();
        let mut shards = vec![];
        for index in 0..SHARDS {
            let (start, end) = Corpus::span(index);
            let object = format!("acct{index}:archive/{index}");
            bindings.insert(
                object.clone(),
                ObjectRef::new(corpus.id.clone(), ObjectKey::new(format!("q{index}")).unwrap()),
            );
            shards.push(Shard {
                index: index as u32,
                offset: start as u64,
                size: (end - start) as u64,
                remote: format!("acct{index}:"),
                object,
                blake3: corpus.hashes[index].clone(),
                kind: ShardKind::Data,
                group: 0,
                slot: 0,
            });
        }
        let manifest = Manifest {
            shared: None,
            version: 1,
            archive_id: "qualify".into(),
            original_name: "input".into(),
            original_size: TOTAL,
            shard_size: SHARD,
            created_unix: 0,
            content_root_blake3: crate::manifest::content_root_v1(&shards),
            coding: None,
            shards,
        };
        crate::manifest::validate_manifest(&manifest).unwrap();
        let mut registry = BackendRegistry::new();
        let dynamic: Arc<dyn StorageBackend> = backend.clone();
        registry.register(dynamic).unwrap();
        let reader = Arc::new(StorageReader::from_registry(
            registry,
            bindings,
            OperationContext::none(),
        ));
        let dir = tempfile::tempdir().unwrap();
        let cache = ShardCache::new(dir.path().to_owned(), limit).unwrap();
        cache.set_seek_ranged_only(ranged_only);
        Self { backend, manifest, reader, cache, _dir: dir }
    }

    /// One timed foreground read; content must match the corpus exactly.
    fn read(&self, lat: &mut Lat, offset: u64, len: usize) {
        assert!(len > 0 && offset + len as u64 <= TOTAL, "bad request {offset}+{len}");
        let started = Instant::now();
        let got = self
            .cache
            .read_shared(&self.reader, &self.manifest, offset, len, WORKERS, RETRIES)
            .unwrap_or_else(|e| panic!("read offset={offset} len={len} failed: {e:#}"));
        let took = started.elapsed();
        let want = &corpus().bytes[offset as usize..offset as usize + len];
        assert_eq!(got.len(), len, "length mismatch at offset={offset}");
        if got != want {
            let at = got.iter().zip(want).position(|(a, b)| a != b).unwrap_or(0);
            panic!("content mismatch: request offset={offset} len={len}, first diff at +{at}");
        }
        lat.micros.push(took.as_micros() as u64);
        lat.bytes += len as u64;
        std::thread::sleep(THINK);
    }

    /// Contiguous `STEP` reads from `from`, at most `reads`, clamped to EOF.
    fn stream(&self, lat: &mut Lat, from: u64, reads: usize) {
        let mut at = from;
        for _ in 0..reads {
            if at >= TOTAL {
                break;
            }
            let len = STEP.min(TOTAL - at) as usize;
            self.read(lat, at, len);
            at += len as u64;
        }
    }

    fn jump(&self, lat: &mut Lat, requests: &[(u64, usize)]) {
        for &(offset, len) in requests {
            self.read(lat, offset, len);
        }
    }

    /// True once the backend has been quiet (nothing active, no new request or
    /// byte) for 150 ms; gives up after 3 s.
    fn settle(&self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut last = self.backend.snap();
        let mut since = Instant::now();
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            let now = self.backend.snap();
            if now != last {
                last = now;
                since = Instant::now();
            } else if self.backend.active.load(Ordering::SeqCst) == 0
                && since.elapsed() >= Duration::from_millis(150)
            {
                return true;
            }
        }
        false
    }

    /// Every published shard must be byte-identical to the corpus. Returns
    /// (published entries, published bytes, leftover partial files).
    fn audit(&self) -> (usize, u64, usize) {
        let (mut entries, mut bytes) = (0, 0u64);
        for (index, shard) in self.manifest.shards.iter().enumerate() {
            match std::fs::read(self.cache.path(shard)) {
                Ok(data) => {
                    let (start, end) = Corpus::span(index);
                    assert!(
                        data == corpus().bytes[start..end],
                        "published cache entry {index} differs from the corpus"
                    );
                    entries += 1;
                    bytes += data.len() as u64;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => panic!("cannot read cache entry {index}: {e}"),
            }
        }
        let partial = std::fs::read_dir(self._dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".rpool-partial-")
            })
            .count();
        (entries, bytes, partial)
    }
}

/// Deterministic discontinuous requests: fixed edge cases, pseudo-random
/// positions of mixed sizes, and a repeat of an earlier region.
fn seeks(seed: u64, count: usize) -> Vec<(u64, usize)> {
    const SIZES: [usize; 5] = [4096, 65536, 1, 300_000, 131_072];
    let mut x = seed;
    let mut list = vec![
        (0, 1),
        (SHARD - 5, 10),
        (TOTAL - 1, 1),
        (TOTAL - 4096, 4096),
    ];
    for i in 0..count {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let len = SIZES[i % SIZES.len()];
        list.push(((x >> 11) % (TOTAL - len as u64), len));
    }
    list.push(list[4]);
    list
}

fn emit(line: String) {
    println!("{line}");
    if let Some(path) = std::env::var_os("RPOOL_QUALIFY_OUT") {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open RPOOL_QUALIFY_OUT");
        writeln!(file, "{line}").expect("write RPOOL_QUALIFY_OUT");
    }
}

fn scenario(
    round: usize,
    mode: &str,
    ranged_only: bool,
    name: &str,
    limit: u64,
    body: impl FnOnce(&Rig) -> Vec<(&'static str, Lat)>,
) {
    let rig = Rig::new(limit, ranged_only);
    let started = Instant::now();
    let parts = body(&rig);
    let wall = started.elapsed();
    let done = rig.backend.snap();
    let settled = rig.settle();
    let end = rig.backend.snap();
    let (entries, cached, partial) = rig.audit();
    assert!(done.requests > 0, "a cold cache must reach the backend");
    let label = format!("round={round} mode={mode} scn={name}");
    emit(format!(
        "QCNT {label} wall_ms={} req_done={} ranged_done={} bytes_done={} req_end={} ranged_end={} bytes_end={} peak_active={} settled={} cache_entries={entries} cache_bytes={cached} partial_left={partial}",
        wall.as_millis(),
        done.requests, done.ranged, done.bytes,
        end.requests, end.ranged, end.bytes,
        end.peak,
        u8::from(settled),
    ));
    for (part, lat) in parts {
        emit(format!("QLAT {label} part={part} {}", lat.line()));
    }
}

/// Exact name: `mount::shard_cache::qualification_stream::qualification_stream_measurement`.
#[test]
#[ignore = "bounded synthetic measurement (about 1 min); run explicitly with --ignored --nocapture"]
fn qualification_stream_measurement() {
    let rounds = std::env::var("RPOOL_QUALIFY_ROUNDS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(3)
        .clamp(1, 10);
    // Four shards: eviction is exercised. The race gets headroom so that two
    // demand readers plus readahead can never starve each other of space.
    let tight = 4 * SHARD;
    let roomy = 6 * SHARD;
    corpus();
    emit(format!(
        "QSTART v=1 corpus_b={TOTAL} shards={SHARDS} shard_b={SHARD} workers={WORKERS} step_b={STEP} think_us={} first_byte_ms={} piece_kib={} piece_ms={} rounds={rounds}",
        THINK.as_micros(),
        FIRST_BYTE.as_millis(),
        PIECE >> 10,
        PER_PIECE.as_millis(),
    ));
    for round in 1..=rounds {
        // `full`: legacy prefix/full-shard policy. `ranged`: seeks use range windows.
        for (mode, ranged_only) in [("full", false), ("ranged", true)] {
            scenario(round, mode, ranged_only, "seq", tight, |rig| {
                let mut lat = Lat::default();
                rig.stream(&mut lat, 0, usize::MAX);
                vec![("fg", lat)]
            });
            scenario(round, mode, ranged_only, "seek", tight, |rig| {
                let mut lat = Lat::default();
                rig.jump(&mut lat, &seeks(0x2331, SEEKS));
                vec![("fg", lat)]
            });
            scenario(round, mode, ranged_only, "mixed", tight, |rig| {
                let mut lat = Lat::default();
                // Bursts of sequential reads separated by jumps: far into a
                // shard, across a shard boundary, back near the start, and
                // into the short tail shard.
                for (start, reads) in [
                    (0, 16),
                    (25 * MIB + 4096, 12),
                    (16 * MIB - 64 * 1024, 12),
                    (2 * MIB, 12),
                    (41 * MIB, 12),
                ] {
                    rig.stream(&mut lat, start, reads);
                }
                vec![("fg", lat)]
            });
            scenario(round, mode, ranged_only, "race", roomy, |rig| {
                let start = std::sync::Barrier::new(2);
                let plan = seeks(0x7A11, SEEKS);
                std::thread::scope(|scope| {
                    let sequential = scope.spawn(|| {
                        let mut lat = Lat::default();
                        start.wait();
                        rig.stream(&mut lat, 0, usize::MAX);
                        lat
                    });
                    let seeking = scope.spawn(|| {
                        let mut lat = Lat::default();
                        start.wait();
                        rig.jump(&mut lat, &plan);
                        lat
                    });
                    vec![
                        ("seq", sequential.join().unwrap()),
                        ("seek", seeking.join().unwrap()),
                    ]
                })
            });
        }
    }
}
