//! In-memory LRU index of published clean cache entries. Built by one scan at
//! open, then kept current by publish/evict, so admission never rescans the
//! directory. Only names of the form `<blake3>-<size>` are entries; unknown
//! files (dirty data, foreign files) are never counted or removed.
use super::policy::Protection;
use crate::prelude::*;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

/// Who asks for space. Demand may evict unpinned non-keep entries; readahead
/// may only evict entries idle for at least [`PREFETCH_PROTECT`], so it never
/// displaces data the user is actively reading.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Admission {
    /// A reader needs the bytes now.
    Demand,
    /// Readahead / background relief.
    Prefetch,
}

/// Recently accessed entries readahead must not evict.
pub(super) const PREFETCH_PROTECT: Duration = Duration::from_secs(30);

/// Eviction order within one class: oldest access first, then name.
type Order = BTreeSet<(SystemTime, Arc<str>)>;

/// One published clean cache entry.
struct Entry {
    /// Shared with the map key and the eviction order (one allocation).
    name: Arc<str>,
    /// Resolved at scan/publication time, independent of temporary read pins.
    protection: Option<Protection>,
    /// File size in bytes.
    size: u64,
    /// Last access, the LRU key.
    accessed: SystemTime,
    /// Open reads copying from this entry; a pinned entry is never evicted.
    pins: u32,
}

impl Entry {
    /// Index into [`Index::order`] while this entry may be evicted: 0 ordinary,
    /// 1 working. Pinned and keep entries are in no class.
    fn class(&self) -> Option<usize> {
        if self.pins > 0 {
            return None;
        }
        match self.protection {
            None => Some(0),
            Some(Protection::Working) => Some(1),
            Some(Protection::Keep) => None,
        }
    }
}

/// Adds an entry to its eviction class, if it has one.
fn link(order: &mut [Order; 2], entry: &Entry) {
    if let Some(class) = entry.class() {
        order[class].insert((entry.accessed, Arc::clone(&entry.name)));
    }
}

/// Removes an entry from its eviction class, if it is in one. Must be called
/// before any change of `pins` or `accessed` and followed by [`link`].
fn unlink(order: &mut [Order; 2], entry: &Entry) {
    if let Some(class) = entry.class() {
        order[class].remove(&(entry.accessed, Arc::clone(&entry.name)));
    }
}

/// Accounting of the clean cache, kept under the cache state mutex.
#[derive(Default)]
pub(super) struct Index {
    /// Applies to existing and future publications, including group restores.
    protection: HashMap<String, Protection>,
    /// Published non-evictable bytes, counted once per physical entry.
    kept: u64,
    /// Entries by file name (`<blake3>-<size>`).
    entries: HashMap<Arc<str>, Entry>,
    /// Exactly the unpinned, non-keep entries, per class (ordinary, working),
    /// sorted by (access time, name). The first element of a class is its
    /// victim, so selection is O(log n) and nothing here can be stale: every
    /// pin, unpin, access update, replacement and removal re-links the entry.
    order: [Order; 2],
    /// Sum of published entry sizes.
    total: u64,
    /// Bytes promised to in-flight downloads and restores.
    reserved: u64,
}

/// Whether `name` has the cache entry form `<64 hex>-<size>`.
pub(super) fn is_entry_name(name: &str) -> bool {
    let Some((hash, size)) = name.split_once('-') else {
        return false;
    };
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && size.parse::<u64>().is_ok()
}

impl Index {
    /// Indexes every regular entry-named file in `root` (other files ignored).
    pub(super) fn scan(root: &Path, protection: HashMap<String, Protection>) -> Result<Self> {
        let mut index = Self {
            protection,
            ..Self::default()
        };
        for item in fs::read_dir(root)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            if !is_entry_name(&name) {
                continue;
            }
            let m = fs::symlink_metadata(item.path())?;
            if m.is_file() && !m.file_type().is_symlink() {
                index.insert(name, m.len(), m.accessed()?);
            }
        }
        Ok(index)
    }
    /// Published plus reserved bytes, compared against the cache limit.
    pub(super) fn used(&self) -> u64 {
        self.total.saturating_add(self.reserved)
    }
    /// Space which will not become available on unpin or flight retirement.
    pub(super) fn kept(&self) -> u64 {
        self.kept
    }
    /// Conservative upper bound for concurrent writes still to hit disk.
    pub(super) fn reserved(&self) -> u64 {
        self.reserved
    }
    /// Whether an entry with this name is published.
    pub(super) fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }
    /// Publish or replace an entry (an atomic rename over the same name).
    pub(super) fn insert(&mut self, name: String, size: u64, accessed: SystemTime) {
        let (name, pins) = match self.remove(&name) {
            Some(old) => (old.name, old.pins),
            None => (Arc::from(name), 0),
        };
        let protection = self.protection.get(&*name).copied();
        if protection == Some(Protection::Keep) {
            self.kept += size;
        }
        self.total += size;
        let entry = Entry {
            name: Arc::clone(&name),
            protection,
            size,
            accessed,
            pins,
        };
        link(&mut self.order, &entry);
        self.entries.insert(name, entry);
    }
    /// Forget an entry whose file is gone or invalid. Returns its size.
    pub(super) fn forget(&mut self, name: &str) -> Option<u64> {
        self.remove(name).map(|entry| entry.size)
    }
    /// Forget both accounting charges on invalidation, replacement or eviction.
    fn remove(&mut self, name: &str) -> Option<Entry> {
        let entry = self.entries.remove(name)?;
        unlink(&mut self.order, &entry);
        self.total -= entry.size;
        if entry.protection == Some(Protection::Keep) {
            self.kept -= entry.size;
        }
        Some(entry)
    }
    /// Pins an entry for an open read; false if it is not published.
    pub(super) fn pin(&mut self, name: &str) -> bool {
        match self.entries.get_mut(name) {
            Some(entry) => {
                unlink(&mut self.order, entry);
                entry.pins += 1;
                true
            }
            None => false,
        }
    }
    /// Releases one pin and advances the access time to `accessed`, if given.
    pub(super) fn unpin(&mut self, name: &str, accessed: Option<SystemTime>) {
        if let Some(entry) = self.entries.get_mut(name) {
            unlink(&mut self.order, entry);
            entry.pins = entry.pins.saturating_sub(1);
            if let Some(time) = accessed {
                entry.accessed = entry.accessed.max(time);
            }
            link(&mut self.order, entry);
        }
    }
    /// Adds bytes promised to a download or restore.
    pub(super) fn reserve(&mut self, bytes: u64) {
        self.reserved += bytes;
    }
    /// Returns reserved bytes (saturating).
    pub(super) fn release(&mut self, bytes: u64) {
        self.reserved = self.reserved.saturating_sub(bytes);
    }
    /// Ordinary first, working last, LRU within each class; never keep.
    ///
    /// Idleness is monotone in the access time, so if the oldest entry of a
    /// class is too recent for readahead, every entry of that class is; the
    /// search then moves on to the next class, as the full scan did.
    fn victim(&self, mode: Admission, now: SystemTime) -> Option<Arc<str>> {
        self.order.iter().find_map(|class| {
            let (accessed, name) = class.first()?;
            let allowed = mode == Admission::Demand
                || now
                    .duration_since(*accessed)
                    .is_ok_and(|idle| idle >= PREFETCH_PROTECT);
            allowed.then(|| Arc::clone(name))
        })
    }
    /// Delete one evictable entry. Returns the bytes freed, or `None` when no
    /// entry may be evicted.
    pub(super) fn evict_one(
        &mut self,
        root: &Path,
        mode: Admission,
        now: SystemTime,
    ) -> Result<Option<(PathBuf, u64)>> {
        let Some(name) = self.victim(mode, now) else {
            return Ok(None);
        };
        let path = root.join(&*name);
        match fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let size = self.forget(&name).unwrap_or(0);
        Ok(Some((path, size)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_working_outlasts_newer_ordinary_entries_but_not_keep() {
        let now = SystemTime::now();
        let old = now - Duration::from_secs(3600);
        let mut index = Index::default();
        index.protection.insert("work".into(), Protection::Working);
        index.protection.insert("keep".into(), Protection::Keep);
        index.insert("work".into(), 4, old);
        index.insert("keep".into(), 4, old);
        index.insert("auto".into(), 4, now);
        assert_eq!(
            index.victim(Admission::Demand, now).as_deref(),
            Some("auto")
        );
        index.forget("auto");
        assert_eq!(
            index.victim(Admission::Demand, now).as_deref(),
            Some("work")
        );
        assert!(index.pin("work"));
        assert!(index.victim(Admission::Demand, now).is_none());
        assert!(index.victim(Admission::Prefetch, now).is_none());
        index.insert("keep".into(), 4, old);
        assert_eq!(index.kept(), 4);
        index.forget("keep");
        assert_eq!(index.kept(), 0);
    }

    #[test]
    fn victims_are_oldest_unpinned_and_prefetch_spares_recent_entries() {
        let temp = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let old = now - Duration::from_secs(3600);
        let mut index = Index::default();
        for (n, t) in [("a", old), ("b", old + Duration::from_secs(1)), ("c", now)] {
            fs::write(temp.path().join(n), b"xx").unwrap();
            index.insert(n.into(), 2, t);
        }
        assert!(index.pin("a"));
        let (path, size) = index
            .evict_one(temp.path(), Admission::Prefetch, now)
            .unwrap()
            .unwrap();
        assert_eq!((path, size), (temp.path().join("b"), 2));
        // Only the pinned old entry and the recent entry remain.
        assert!(index
            .evict_one(temp.path(), Admission::Prefetch, now)
            .unwrap()
            .is_none());
        let (path, _) = index
            .evict_one(temp.path(), Admission::Demand, now)
            .unwrap()
            .unwrap();
        assert_eq!(path, temp.path().join("c"));
        assert!(index
            .evict_one(temp.path(), Admission::Demand, now)
            .unwrap()
            .is_none());
        index.unpin("a", Some(now));
        assert_eq!(index.used(), 2);
        assert!(temp.path().join("a").exists());
    }
}

#[cfg(test)]
mod qualification;
