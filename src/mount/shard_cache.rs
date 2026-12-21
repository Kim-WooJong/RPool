//! Immutable clean cache. A shard is published only after exact-size and
//! BLAKE3 verification. `read` always waits for verification. `read_shared`
//! retains the legacy interactive prefix/seek trade-off: crypt authentication
//! does not prove the object matches its manifest. No range or prefix is ever
//! a proof for disk admission. Generated packs normally wait for verification
//! and do not speculate across member boundaries; explicit ranged-only mode
//! still permits a seek into a pack without caching the entire shard.
//!
//! `dispatch` owns read scheduling and single-flight registration. The short
//! state lock covers the LRU, pins, reservations and flight/worker accounting,
//! not downloads, hashing, output copies or thread joins.
use crate::prelude::*;
use crate::storage::reader::{check_read_context, StorageReader};
use crate::storage::traits::OperationContext;
use std::collections::HashMap;
use std::sync::Condvar;
use std::time::{Duration, Instant};

pub(crate) mod disk;
mod dispatch;
mod fetch;
mod flight;
mod index;
mod policy;
mod prefetch;
mod ranged;

#[cfg(test)]
mod concurrency_tests;
#[cfg(test)]
mod m7_smart_tests;

use flight::Flight;
use index::{Admission, Index};
use policy::{Ahead, Plan, Protection};

pub(crate) use disk::DISK_FLOOR;

const PARTIAL_PREFIX: &str = ".rpool-partial-";
const SPACE_WAIT: Duration = Duration::from_secs(120);
const CHECK_INTERVAL: Duration = Duration::from_millis(100);
const PREFETCH_SHARE: u64 = 4;
const MAX_DEMAND: usize = 16;
const MAX_PREFETCH: usize = 4;

fn entry_name(s: &Shard) -> String {
    format!("{}-{}", s.blake3, s.size)
}

/// Content-root validation alone does not constrain a string to one path
/// component. Never derive a cache path from an unchecked shard hash.
fn check_name(s: &Shard) -> Result<()> {
    if s.blake3.len() != 64 || !s.blake3.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid cache shard digest");
    }
    Ok(())
}

struct State {
    index: Index,
    flights: HashMap<String, Arc<Flight>>,
    sequential: prefetch::Sequential,
    prefetching: usize,
    /// Foreground jobs blocked on a slot or a disk reservation.
    waiting: usize,
    /// Scoped helpers for verified inline copies. No detached borrowed jobs.
    helpers: usize,
    /// At most one nested RS worker pool per cache, not one per stalled read.
    recovering: bool,
}

struct Inner {
    root: PathBuf,
    limit: u64,
    disk_floor: u64,
    guard_floor: bool,
    serve_prefix: bool,
    windows: Arc<ranged::Windows>,
    ranged_only: std::sync::atomic::AtomicBool,
    state: Mutex<State>,
    space: Condvar,
    verified: Mutex<BTreeMap<PathBuf, (u64, SystemTime)>>,
}

struct Reservation<'a> {
    inner: &'a Inner,
    bytes: u64,
}
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.inner.state().index.release(self.bytes);
        self.inner.space.notify_all();
    }
}

pub(crate) struct ShardCache {
    /// One immutable mount session. Offline and repair caches have none.
    pub(in crate::mount) mounted: Option<Arc<StorageReader>>,
    ahead: HashMap<String, Ahead>,
    pub(crate) startup_removed_bytes: u64,
    inner: Arc<Inner>,
}

impl ShardCache {
    pub(crate) fn new(root: PathBuf, limit: u64) -> Result<Self> {
        Self::with_plan(root, limit, Plan::default())
    }

    fn with_plan(root: PathBuf, limit: u64, plan: Plan) -> Result<Self> {
        fs::create_dir_all(&root)?;
        let partial_bytes = remove_partials(&root)?;
        let guard_floor = plan.protection.values().any(|p| *p == Protection::Keep);
        let inner = Inner {
            state: Mutex::new(State {
                index: Index::scan(&root, plan.protection)?,
                flights: HashMap::new(),
                sequential: prefetch::Sequential::default(),
                prefetching: 0,
                waiting: 0,
                helpers: 0,
                recovering: false,
            }),
            root,
            limit,
            disk_floor: DISK_FLOOR,
            guard_floor,
            serve_prefix: true,
            windows: Arc::new(ranged::Windows::default()),
            ranged_only: std::sync::atomic::AtomicBool::new(false),
            space: Condvar::new(),
            verified: Mutex::new(BTreeMap::new()),
        };
        let removed = inner.trim()?;
        Ok(Self {
            mounted: None,
            ahead: plan.ahead,
            startup_removed_bytes: removed.saturating_add(partial_bytes),
            inner: Arc::new(inner),
        })
    }

    #[cfg(test)]
    pub(in crate::mount) fn path(&self, s: &Shard) -> PathBuf {
        self.inner.path(s)
    }

    pub(crate) fn set_seek_ranged_only(&self, on: bool) {
        self.inner.ranged_only.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Verified-only reads can overlap two adjacent demanded shards without
    /// extending the lifetime of a borrowed reader or fetching past `count`.
    pub(crate) fn read(
        &self,
        reader: &StorageReader,
        m: &Manifest,
        offset: u64,
        count: usize,
        workers: usize,
        retries: u32,
    ) -> Result<Vec<u8>> {
        self.read_with(dispatch::Source::Inline(reader), m, offset, count, workers, retries)
    }

    /// File preparation requires verified bytes, even when the same session
    /// has opted into an interactive prefix policy for ordinary VFS reads.
    pub(crate) fn read_for_explorer(
        &self, m: &Manifest, offset: u64, count: usize, workers: usize, retries: u32,
    ) -> Result<Vec<u8>> {
        let reader = self.mounted.as_deref().context("missing Explorer workspace reader")?;
        self.read(reader, m, offset, count, workers, retries)
    }

    pub(crate) fn read_shared(
        &self,
        reader: &Arc<StorageReader>,
        m: &Manifest,
        offset: u64,
        count: usize,
        workers: usize,
        retries: u32,
    ) -> Result<Vec<u8>> {
        self.read_with(dispatch::Source::Shared(reader), m, offset, count, workers, retries)
    }

    pub(crate) fn cleanup(&self) -> Result<u64> {
        self.inner.trim()
    }

    pub(crate) fn relieve_disk(&self, incoming: u64) -> Result<u64> {
        let mut st = self.inner.lock()?;
        self.inner.relieve_locked(&mut st, incoming, Admission::Prefetch)
    }
}

fn remove_partials(root: &Path) -> Result<u64> {
    let mut removed = 0u64;
    for item in fs::read_dir(root)? {
        let item = item?;
        if !item.file_name().to_string_lossy().starts_with(PARTIAL_PREFIX) {
            continue;
        }
        let m = fs::symlink_metadata(item.path())?;
        if m.is_file() && !m.file_type().is_symlink() {
            fs::remove_file(item.path())?;
            removed = removed.saturating_add(m.len());
        }
    }
    Ok(removed)
}

impl Inner {
    fn seek_only(&self, within: u64) -> bool {
        self.serve_prefix && within >= ranged::NEAR
            && self.ranged_only.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn path(&self, s: &Shard) -> PathBuf {
        self.root.join(entry_name(s))
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.state.lock().map_err(|_| anyhow!("cache lock poisoned"))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Recheck the caller's own deadline/cancellation on bounded wakeups,
    /// including while some other reader owns a download or a pinned entry.
    fn wait_for_change<'a>(
        &self,
        mut st: std::sync::MutexGuard<'a, State>,
        left: Duration,
    ) -> Result<std::sync::MutexGuard<'a, State>> {
        st.waiting += 1;
        let (mut st, _) = self.space.wait_timeout(st, left.min(CHECK_INTERVAL))
            .map_err(|_| anyhow!("cache lock poisoned"))?;
        st.waiting -= 1;
        Ok(st)
    }

    fn verified(&self) -> std::sync::MutexGuard<'_, BTreeMap<PathBuf, (u64, SystemTime)>> {
        self.verified.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn valid(&self, s: &Shard) -> Result<bool> {
        check_name(s)?;
        let path = self.path(s);
        let m = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            other => other?,
        };
        if !m.is_file() || m.file_type().is_symlink() {
            bail!("invalid cache entry");
        }
        let fingerprint = (m.len(), m.modified()?);
        if m.len() != s.size {
            return Ok(false);
        }
        if self.verified().get(&path) == Some(&fingerprint) {
            return Ok(true);
        }
        let valid = crate::utils::hash_file_range(&path, 0, s.size)? == s.blake3;
        if valid {
            self.verified().insert(path, fingerprint);
        }
        Ok(valid)
    }

    fn remember_verified(&self, shard: &Shard) -> Result<()> {
        let path = self.path(shard);
        let metadata = fs::metadata(&path)?;
        self.verified().insert(path, (metadata.len(), metadata.modified()?));
        Ok(())
    }

    fn admit_entry(&self, s: &Shard) -> Result<()> {
        let accessed = fs::metadata(self.path(s))?.accessed()
            .unwrap_or_else(|_| SystemTime::now()).max(SystemTime::now());
        self.lock()?.index.insert(entry_name(s), s.size, accessed);
        self.space.notify_all();
        Ok(())
    }

    fn evict_one(&self, st: &mut State, mode: Admission) -> Result<Option<u64>> {
        let evicted = st.index.evict_one(&self.root, mode, SystemTime::now())?;
        Ok(evicted.map(|(path, size)| {
            self.verified().remove(&path);
            size
        }))
    }

    fn trim(&self) -> Result<u64> {
        let mut st = self.lock()?;
        let mut removed = 0u64;
        while st.index.used() > self.limit {
            match self.evict_one(&mut st, Admission::Demand)? {
                Some(size) => removed += size,
                None => break,
            }
        }
        Ok(removed)
    }

    fn relieve_locked(&self, st: &mut State, incoming: u64, mode: Admission) -> Result<u64> {
        let Some(mut free) = disk::available(&self.root) else {
            return Ok(0);
        };
        let want = incoming.saturating_add(self.disk_floor);
        let mut removed = 0u64;
        while free < want {
            match self.evict_one(st, mode)? {
                Some(size) => {
                    free = free.saturating_add(size);
                    removed += size;
                }
                None => break,
            }
        }
        Ok(removed)
    }

    #[cfg(test)]
    fn reserve(&self, need: u64, mode: Admission) -> Result<Reservation<'_>> {
        self.reserve_for(need, mode, &OperationContext::none())
    }

    /// Speculation may evict only idle entries. It never waits for space,
    /// bypasses a foreground waiter, or knowingly consumes the disk floor.
    fn reserve_for(
        &self,
        need: u64,
        mode: Admission,
        context: &OperationContext,
    ) -> Result<Reservation<'_>> {
        if need > self.limit {
            bail!(
                "cache limit {} bytes is smaller than required working set {need} bytes",
                self.limit
            );
        }
        let remaining = self.limit - need;
        let deadline = Instant::now() + SPACE_WAIT;
        let mut st = self.lock()?;
        loop {
            check_read_context(context)?;
            if st.index.kept() > remaining {
                bail!(
                    "cache limit {} bytes includes {} keep bytes; cannot reserve {need} bytes",
                    self.limit, st.index.kept()
                );
            }
            let speculative = mode == Admission::Prefetch;
            if speculative && (st.waiting > 0 || st.recovering
                || st.index.kept().saturating_add(st.index.reserved())
                    .saturating_add(need) > remaining)
            {
                bail!("readahead yielded to foreground cache pressure");
            }
            while st.index.used() > remaining {
                if self.evict_one(&mut st, mode)?.is_none() {
                    break;
                }
            }
            if st.index.used() <= remaining {
                let incoming = if self.guard_floor || speculative {
                    need + st.index.reserved()
                } else {
                    need
                };
                self.relieve_locked(&mut st, incoming, mode)?;
                if self.guard_floor || speculative {
                    let free = disk::available(&self.root).context("cannot check cache disk floor")?;
                    if free.saturating_sub(self.disk_floor) < incoming {
                        bail!("insufficient free space above cache disk floor");
                    }
                }
                st.index.reserve(need);
                return Ok(Reservation { inner: self, bytes: need });
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if speculative || left.is_zero() {
                bail!(
                    "cache limit {} bytes is held by reads in progress; required working set {need} bytes",
                    self.limit
                );
            }
            st = self.wait_for_change(st, left)?;
        }
    }

    /// Copy from a pinned, validated entry directly into the final buffer.
    fn copy_cached(&self, s: &Shard, within: u64, out: &mut [u8]) -> Result<bool> {
        if !self.valid(s)? {
            return Ok(false);
        }
        let f = match OpenOptions::new().read(true).write(true).open(self.path(s)) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        crate::utils::read_exact_at(&f, out, within)?;
        f.set_times(std::fs::FileTimes::new().set_accessed(SystemTime::now()))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{content_root_v1, content_root_v2, validate_manifest};
    use crate::storage::memory::faults::{FaultBackend, Rule};
    use crate::storage::memory::MemoryBackend;
    use crate::storage::reference::{BackendId, ObjectKey, ObjectRef};
    use crate::storage::registry::BackendRegistry;
    use crate::storage::traits::{OperationContext, StorageBackend, WriteOptions};
    use std::time::Duration;
    struct Fixture {
        memory: Arc<MemoryBackend>,
        manifest: Manifest,
        bindings: BTreeMap<String, ObjectRef>,
    }
    fn native(index: u32) -> ObjectKey {
        ObjectKey::new(format!("native/{index}")).unwrap()
    }
    fn put(memory: &MemoryBackend, key: &ObjectKey, bytes: &[u8]) {
        memory
            .write(
                &OperationContext::none(),
                key,
                &mut std::io::Cursor::new(bytes),
                &WriteOptions::default(),
            )
            .unwrap();
    }
    impl Fixture {
        fn new(coded: bool) -> Self {
            let id = BackendId::new("synthetic-only").unwrap();
            let memory = Arc::new(MemoryBackend::new(id.clone()));
            let coding = if coded {
                Some(Coding {
                    algorithm: RS_ALGORITHM.into(),
                    data_shards: 2,
                    parity_shards: 2,
                    stripe_size: 2,
                })
            } else {
                None
            };
            let payloads = vec![b"ABCD".to_vec(), b"EFGH".to_vec(), b"I".to_vec()];
            let mut objects = payloads.clone();
            if coded {
                let rs = ReedSolomon::new(2, 2).unwrap();
                for group in 0..2 {
                    let mut blocks = vec![vec![0u8; 4]; 4];
                    for (slot, block) in blocks.iter_mut().enumerate().take(2) {
                        if let Some(bytes) = payloads.get(group * 2 + slot) {
                            block[..bytes.len()].copy_from_slice(bytes);
                        }
                    }
                    rs.encode(&mut blocks).unwrap();
                    objects.extend_from_slice(&blocks[2..]);
                }
            }
            let mut bindings = BTreeMap::new();
            let mut shards = Vec::new();
            for (index, bytes) in objects.iter().enumerate() {
                let data = index < 3;
                let group = if data { index / 2 } else { (index - 3) / 2 };
                let slot = if data { index % 2 } else { 2 + (index - 3) % 2 };
                let object = format!("legacy:자료\\part:{index}%20");
                shards.push(Shard {
                    index: index as u32,
                    offset: if data { (index * 4) as u64 } else { 0 },
                    size: bytes.len() as u64,
                    remote: "legacy:".into(),
                    object: object.clone(),
                    blake3: blake3::hash(bytes).to_hex().to_string(),
                    kind: if data {
                        ShardKind::Data
                    } else {
                        ShardKind::Parity
                    },
                    group: group as u32,
                    slot: slot as u16,
                });
                put(&memory, &native(index as u32), bytes);
                bindings.insert(object, ObjectRef::new(id.clone(), native(index as u32)));
            }
            let root = if coded {
                content_root_v2(9, 4, &coding, &shards)
            } else {
                content_root_v1(&shards)
            };
            let manifest = Manifest {
                shared: None,
                version: if coded { 2 } else { 1 },
                archive_id: "fixture".into(),
                original_name: "input".into(),
                original_size: 9,
                shard_size: 4,
                created_unix: 0,
                content_root_blake3: root,
                coding,
                shards,
            };
            validate_manifest(&manifest).unwrap();
            let bytes = serde_json::to_vec(&manifest).unwrap();
            let key = ObjectKey::new("manifest").unwrap();
            put(&memory, &key, &bytes);
            for raw in ["meta:manifest", "legacy:fixture/manifest.json"] {
                bindings.insert(raw.into(), ObjectRef::new(id.clone(), key.clone()));
            }
            Self {
                memory,
                manifest,
                bindings,
            }
        }
        fn reader(&self, rules: Vec<Rule>) -> StorageReader {
            let backend: Arc<dyn StorageBackend> = if rules.is_empty() {
                self.memory.clone()
            } else {
                Arc::new(FaultBackend::new(self.memory.clone(), rules).unwrap())
            };
            let mut registry = BackendRegistry::new();
            registry.register(backend).unwrap();
            StorageReader::from_registry(registry, self.bindings.clone(), OperationContext::none())
        }
        fn delete(&self, index: u32) {
            self.memory.delete(&OperationContext::none(), &native(index)).unwrap();
        }
    }

    #[test]
    fn reads_only_intersecting_shards_and_reuses_verified_cache() {
        let f = Fixture::new(false);
        let temp = tempfile::tempdir().unwrap();
        let cache = ShardCache::new(temp.path().into(), 100).unwrap();
        f.delete(0);
        f.delete(2);
        assert_eq!(cache.read(&f.reader(vec![]), &f.manifest, 5, 2, 2, 0).unwrap(), b"FG");
        f.delete(1);
        assert_eq!(cache.read(&f.reader(vec![]), &f.manifest, 4, 4, 2, 0).unwrap(), b"EFGH");
        let path = cache.path(&f.manifest.shards[1]);
        let before = fs::metadata(&path).unwrap();
        fs::write(&path, b"xxxx").unwrap();
        // Same-size writes may share a filesystem clock tick.
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_234_567_890);
        OpenOptions::new().write(true).open(&path).unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
        let after = fs::metadata(&path).unwrap();
        assert_eq!(after.len(), before.len());
        assert_ne!(after.modified().unwrap(), before.modified().unwrap());
        assert!(cache.read(&f.reader(vec![]), &f.manifest, 4, 4, 2, 0).is_err());
    }

    #[test]
    fn final_nonzero_group_recovers_without_unrelated_group() {
        let f = Fixture::new(true);
        let temp = tempfile::tempdir().unwrap();
        let cache = ShardCache::new(temp.path().into(), 20000).unwrap();
        for index in [0, 1, 2, 3, 4] {
            f.delete(index);
        }
        assert_eq!(cache.read(&f.reader(vec![]), &f.manifest, 8, 1, 4, 0).unwrap(), b"I");
        assert!(cache.read(&f.reader(vec![]), &f.manifest, 0, 1, 4, 0).is_err());
    }

    #[test]
    fn access_recency_survives_reopen_and_evicted_bytes_redownload() {
        let f = Fixture::new(false);
        let temp = tempfile::tempdir().unwrap();
        let cache = ShardCache::new(temp.path().into(), 8).unwrap();
        let reader = f.reader(vec![]);
        cache.read(&reader, &f.manifest, 0, 8, 2, 0).unwrap();
        let first = cache.path(&f.manifest.shards[0]);
        let second = cache.path(&f.manifest.shards[1]);
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        OpenOptions::new().read(true).write(true).open(&first).unwrap()
            .set_times(std::fs::FileTimes::new().set_accessed(old)).unwrap();
        OpenOptions::new().read(true).write(true).open(&second).unwrap()
            .set_times(std::fs::FileTimes::new().set_accessed(old + Duration::from_secs(1))).unwrap();
        cache.read(&reader, &f.manifest, 0, 1, 2, 0).unwrap();
        assert!(fs::metadata(&first).unwrap().accessed().unwrap() > old);
        drop(cache);
        let cache = ShardCache::new(temp.path().into(), 8).unwrap();
        cache.read(&reader, &f.manifest, 8, 1, 2, 0).unwrap();
        assert!(first.exists());
        assert!(!second.exists());
        assert_eq!(cache.read(&reader, &f.manifest, 4, 4, 2, 0).unwrap(), b"EFGH");
        let bytes: u64 = fs::read_dir(temp.path()).unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len()).sum();
        assert!(bytes <= 8);
    }

    #[test]
    fn reopening_with_lower_limit_trims_clean_data_without_a_read() {
        let f = Fixture::new(false);
        let temp = tempfile::tempdir().unwrap();
        let cache = ShardCache::new(temp.path().into(), 8).unwrap();
        cache.read(&f.reader(vec![]), &f.manifest, 0, 8, 2, 0).unwrap();
        fs::write(temp.path().join("unknown-dirty"), b"preserve").unwrap();
        drop(cache);
        let cache = ShardCache::new(temp.path().into(), 0).unwrap();
        assert_eq!(cache.startup_removed_bytes, 8);
        assert_eq!(cache.cleanup().unwrap(), 0);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
        assert_eq!(fs::read(temp.path().join("unknown-dirty")).unwrap(), b"preserve");
    }

    #[test]
    fn recovery_rejects_insufficient_working_set_and_zero_read_is_empty() {
        let f = Fixture::new(true);
        let temp = tempfile::tempdir().unwrap();
        let cache = ShardCache::new(temp.path().into(), 4).unwrap();
        f.delete(0);
        let error = cache.read(&f.reader(vec![]), &f.manifest, 0, 1, 2, 0).unwrap_err();
        assert!(error.to_string().contains("required working set"));
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
        let cache = ShardCache::new(temp.path().into(), 0).unwrap();
        assert!(cache.read(&f.reader(vec![]), &f.manifest, 1, 0, 2, 0).unwrap().is_empty());
    }

    #[test]
    fn eviction_removes_only_clean_entries_not_unknown_files() {
        let f = Fixture::new(false);
        let temp = tempfile::tempdir().unwrap();
        let cache = ShardCache::new(temp.path().into(), 0).unwrap();
        fs::write(temp.path().join("dirty-spool"), b"keep").unwrap();
        assert!(cache.read(&f.reader(vec![]), &f.manifest, 0, 2, 2, 0)
            .unwrap_err().to_string().contains("required working set"));
        assert!(!cache.path(&f.manifest.shards[0]).exists());
        assert_eq!(fs::read(temp.path().join("dirty-spool")).unwrap(), b"keep");
    }

    #[test]
    fn verified_pair_is_exact_and_never_accepts_a_corrupt_second_prefix() {
        let f = Fixture::new(false);
        let temp = tempfile::tempdir().unwrap();
        let cache = ShardCache::new(temp.path().into(), 100).unwrap();
        let reader = f.reader(vec![]);
        put(&f.memory, &native(1), b"EFGX");
        assert!(cache.read(&reader, &f.manifest, 2, 4, 2, 1).is_err());
        assert!(!cache.path(&f.manifest.shards[1]).exists());
        assert_eq!(cache.inner.state().helpers, 0);
        put(&f.memory, &native(1), b"EFGH");
        assert_eq!(cache.read(&reader, &f.manifest, 2, 4, 2, 1).unwrap(), b"CDEF");
        assert!(!cache.path(&f.manifest.shards[2]).exists());
        assert_eq!(cache.read(&reader, &f.manifest, 3, 20, 2, 1).unwrap(), b"DEFGHI");
    }

    #[test]
    fn pack_member_reads_do_not_speculate_or_trust_a_prefix() {
        let mut f = Fixture::new(false);
        f.manifest.archive_id = "virtual-pack-fixture".into();
        let temp = tempfile::tempdir().unwrap();
        let cache = ShardCache::new(temp.path().into(), 100).unwrap();
        let reader = Arc::new(f.reader(vec![]));
        for at in [0, 1] {
            assert_eq!(cache.read_shared(&reader, &f.manifest, at, 1, 2, 1).unwrap(),
                &b"AB"[at as usize..at as usize + 1]);
        }
        assert!(cache.inner.state().flights.is_empty());
        assert!(!cache.path(&f.manifest.shards[1]).exists());
        put(&f.memory, &native(1), b"EFGX");
        assert!(cache.read_shared(&reader, &f.manifest, 4, 1, 2, 1).is_err());
    }
}

#[cfg(test)]
mod qualification_stream;
