//! Verified resumable preparation. A part is a standalone data shard or an
//! exact pack member. A receipt becomes visible only after whole-file checks.
use super::local::{self, Store, Target};
use super::source::{Range, Source};
use super::{logical, receipt_name, report, sum, Entry, Part, Selection, Snapshot};
use crate::models::Shard;
use crate::mount::shard_cache::disk::DISK_FLOOR;
use crate::storage::reader::StorageReader;
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

/// Streaming buffer and maximum remote pack window, in bytes.
const BLOCK: usize = 1024 * 1024;
/// Conservative filesystem allowance per new entry, in bytes.
const OVERHEAD: u64 = 64 * 1024;

/// Hash exactly one file and optionally feed the whole-file digest.
fn digest(f: &mut File, size: u64, mut whole: Option<&mut blake3::Hasher>) -> Result<String> {
    ensure!(f.metadata()?.len() == size, "unexpected local file length");
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; size.clamp(1, BLOCK as u64) as usize];
    let mut left = size;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        f.read_exact(&mut buf[..n])?;
        h.update(&buf[..n]);
        if let Some(all) = &mut whole {
            all.update(&buf[..n]);
        }
        left -= n as u64;
    }
    ensure!(
        f.read(&mut buf[..1])? == 0,
        "local file changed during verification"
    );
    Ok(h.finalize().to_hex().to_string())
}

/// Verify the ordered reconstruction before optionally retaining handles.
fn check_entry(store: &Store, entry: &Entry, retain: bool) -> Result<Vec<File>> {
    let mut whole = blake3::Hasher::new();
    let mut handles = Vec::new();
    for part in &entry.parts {
        let mut f = store.get(&part.name())?.context("missing pinned part")?;
        ensure!(
            digest(&mut f, part.size, Some(&mut whole))? == part.hash,
            "pinned part hash mismatch"
        );
        if retain {
            f.rewind()?;
            handles.push(f);
        }
    }
    ensure!(
        whole.finalize().to_hex().as_str() == entry.hash,
        "whole-file hash mismatch"
    );
    Ok(handles)
}

/// Verify every selected path, not just the unique parts.
pub(super) fn verify(store: &Store, snap: &Snapshot) -> Result<()> {
    for entry in snap.files.values() {
        check_entry(store, entry, false)?;
    }
    Ok(())
}

/// Never emit a verified prefix of an otherwise bad file. Keep the exact
/// read-only handles through output instead of reopening paths by name.
pub(super) fn open(store: &Store, entry: &Entry, out: &mut dyn Write) -> Result<()> {
    let handles = check_entry(store, entry, true)?;
    for (f, part) in handles.into_iter().zip(&entry.parts) {
        ensure!(
            io::copy(&mut f.take(part.size), out)? == part.size,
            "short local read"
        );
    }
    Ok(out.flush()?)
}

/// Existing clean-cache convention, after validating the shard hash.
fn cache_name(shard: &Shard) -> String {
    format!("{}-{}", shard.blake3, shard.size)
}

/// One instantaneous, local-only observation of the two storage tiers.
struct Plan {
    /// Rehashed workspace cache leaves.
    cached: BTreeSet<String>,
    /// Missing persisted part to uncached logical bytes.
    missing: BTreeMap<Part, u64>,
    /// Unique missing transfer bytes (before provider overhead).
    network: u64,
    /// Incremental local disk budget, excluding the free-space floor.
    additional: u64,
    /// The identical receipt already exists.
    published: bool,
}

impl Plan {
    /// Verify local candidates and distinguish an absent part from damage.
    fn inspect(src: &Source, store: Option<&Store>, id: &str, receipt: &[u8]) -> Result<Self> {
        let mut checked = BTreeMap::new();
        let mut missing = BTreeMap::new();
        let mut published = false;
        if let Some(store) = store {
            if let Some(f) = store.get(&receipt_name(id)?)? {
                ensure!(
                    local::read(f, super::MAX_RECEIPT)? == receipt,
                    "existing receipt is damaged; not replacing it"
                );
                published = true;
            }
        }
        for (part, ranges) in &src.jobs {
            if let Some(store) = store {
                if let Some(mut f) = store.get(&part.name())? {
                    ensure!(
                        digest(&mut f, part.size, None)? == part.hash,
                        "stored part is damaged; not replacing it"
                    );
                    continue;
                }
            }
            let mut remote = 0u64;
            for range in ranges {
                let s = &range.shard;
                let key = cache_name(s);
                let ok = if let Some(ok) = checked.get(&key) {
                    *ok
                } else {
                    let ok = match local::file(&src.cache, &key)? {
                        Some(mut f) if f.metadata()?.len() == s.size => {
                            digest(&mut f, s.size, None)? == s.blake3
                        }
                        _ => false,
                    };
                    checked.insert(key, ok);
                    ok
                };
                if !ok {
                    remote = sum([remote, range.len])?;
                }
            }
            missing.insert(part.clone(), remote);
        }
        if let Some(store) = store {
            for entry in src.snapshot.files.values() {
                if entry.parts.iter().all(|p| !missing.contains_key(p)) {
                    check_entry(store, entry, false)?;
                }
            }
        }
        let network = sum(missing.values().copied())?;
        let bytes = sum(missing.keys().map(|p| p.size))?;
        let count = missing.len() as u64 + u64::from(!published) + u64::from(store.is_none()) * 2;
        let extra = count
            .checked_mul(OVERHEAD)
            .context("storage overhead overflow")?;
        let additional = sum([
            bytes,
            extra,
            if published { 0 } else { receipt.len() as u64 },
        ])?;
        let cached = checked
            .into_iter()
            .filter_map(|(name, ok)| ok.then_some(name))
            .collect();
        Ok(Self {
            cached,
            missing,
            network,
            additional,
            published,
        })
    }

    /// Per-file logical accounting and deduplicated selection totals.
    fn status(&self, snap: &Snapshot, id: &str, free: u64) -> Result<()> {
        let mut rows = Vec::new();
        for (path, e) in &snap.files {
            let missing = sum(e
                .parts
                .iter()
                .filter(|p| self.missing.contains_key(*p))
                .map(|p| p.size))?;
            let network = sum(e.parts.iter().filter_map(|p| self.missing.get(p).copied()))?;
            rows.push(
                serde_json::json!({"path": path, "revision": e.revision, "size": e.size,
                "stored_bytes": e.size - missing, "verified_cache_bytes": missing - network,
                "missing_bytes": missing, "uncached_bytes": network,
                "ready": self.published && missing == 0}),
            );
        }
        let required = if self.additional == 0 {
            0
        } else {
            sum([DISK_FLOOR, self.additional])?
        };
        report(
            serde_json::json!({"snapshot": id, "scope": snap.scope, "selection": snap.selection,
            "published": self.published, "ready": self.published && self.missing.is_empty(),
            "files": rows, "folders": snap.folders, "logical_bytes": sum(snap.files.values().map(|e| e.size))?,
            "missing_unique_bytes": sum(self.missing.keys().map(|p| p.size))?,
            "network_payload_bytes": self.network, "additional_disk_budget": self.additional,
            "free_bytes": free, "disk_floor": DISK_FLOOR, "shortfall_bytes": required.saturating_sub(free)}),
        )
    }
}

/// Always bound writes to the expected plaintext length, including during
/// backend failures. Check the disk floor again throughout a long transfer.
struct Sink<'a> {
    /// Volume to guard.
    store: &'a Store,
    /// Private staging descriptor.
    file: &'a mut File,
    /// Digest of bytes actually written.
    hash: blake3::Hasher,
    /// Remaining bytes authorized by this part.
    left: u64,
    /// Remaining write budget until the next space check.
    until_check: u64,
}

impl Write for Sink<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() as u64 > self.left {
            return Err(io::Error::other("oversized offline data"));
        }
        if self.until_check < buf.len() as u64 {
            self.store
                .space(self.left.saturating_add(OVERHEAD))
                .map_err(io::Error::other)?;
            self.until_check = (8 << 20).max(buf.len() as u64);
        }
        let n = self.file.write(buf)?;
        self.hash.update(&buf[..n]);
        self.left -= n as u64;
        self.until_check -= n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Stream a cache hit, a verified whole shard, or a bounded pack window.
fn fetch(
    src: &Source,
    cached: &BTreeSet<String>,
    range: &Range,
    reader: Option<&StorageReader>,
    sink: &mut Sink<'_>,
) -> Result<()> {
    let key = cache_name(&range.shard);
    if cached.contains(&key) {
        let mut f = local::file(&src.cache, &key)?.context("verified cache source disappeared")?;
        f.seek(SeekFrom::Start(range.start))?;
        ensure!(
            io::copy(&mut f.take(range.len), sink)? == range.len,
            "short cache read"
        );
    } else {
        let reader = reader.context("network access disabled")?;
        if range.start == 0 && range.len == range.shard.size {
            reader.verified_read(&range.shard, sink)?;
        } else {
            // A member may cross shards. Range reads are not trusted until the
            // complete member hash matches; no unselected bytes are installed.
            let mut n = 0;
            while n < range.len {
                let count = (range.len - n).min(BLOCK as u64);
                let bytes = reader.read_range(&range.shard, range.start + n, count, 1)?;
                ensure!(bytes.len() as u64 == count, "short pack read");
                sink.write_all(&bytes)?;
                n += count;
            }
        }
    }
    Ok(())
}

/// `None` is read-only inspection. Otherwise check the expected ID before
/// any side effect and optionally authorize network reads for missing data.
pub(super) fn prepare(selection: Selection, consent: Option<(&str, Option<&str>)>) -> Result<()> {
    if selection.path != "/" {
        logical(&selection.path)?;
    }
    let src = Source::load(&selection.workspace, &selection.path)?;
    let (id, receipt) = src.snapshot.encode()?;
    if let Some((expected, _)) = consent {
        ensure!(
            expected == id,
            "workspace selection changed; run offline status again and review the new ID"
        );
    }
    let target = Target::inspect(&selection.store, Some(src.root.path()))?;
    let plan = Plan::inspect(&src, target.store.as_ref(), &id, &receipt)?;
    let free = target.free()?;
    let Some((_, network)) = consent else {
        return plan.status(&src.snapshot, &id, free);
    };
    ensure!(
        plan.network == 0 || network.is_some(),
        "missing {} bytes; explicitly opt in with --allow-network",
        plan.network
    );
    if plan.additional > 0 {
        ensure!(
            free.checked_sub(plan.additional)
                .is_some_and(|n| n >= DISK_FLOOR),
            "insufficient space including preserved floor; run offline status"
        );
        let _locations = (plan.network > 0)
            .then(|| src.network_lease())
            .transpose()?;
        let store = target.create()?;
        let _writer = store.lock_writer()?;
        store.space(plan.additional)?;
        let reader = network
            .filter(|_| plan.network > 0)
            .map(StorageReader::rclone);
        for part in plan.missing.keys() {
            let ranges = src
                .jobs
                .get(part)
                .context("missing immutable source recipe")?;
            store.space(sum([part.size, OVERHEAD])?)?;
            store.install(&part.name(), |file| {
                let mut sink = Sink {
                    store: &store,
                    file,
                    hash: blake3::Hasher::new(),
                    left: part.size,
                    until_check: 0,
                };
                for range in ranges {
                    fetch(&src, &plan.cached, range, reader.as_ref(), &mut sink)?;
                }
                ensure!(
                    sink.left == 0 && sink.hash.finalize().to_hex().as_str() == part.hash,
                    "downloaded bytes did not match the pinned hash"
                );
                Ok(())
            })?;
        }
        verify(&store, &src.snapshot)?;
        if !plan.published {
            store.space(sum([receipt.len() as u64, OVERHEAD])?)?;
            store.install(&receipt_name(&id)?, |f| Ok(f.write_all(&receipt)?))?;
        }
        Snapshot::read(&store, &id)?;
    }
    report(
        serde_json::json!({"snapshot": id, "ready": true, "files": src.snapshot.files.len(),
        "network_payload_bytes": plan.network, "new_parts": plan.missing.len(), "reused": plan.additional == 0}),
    )
}
