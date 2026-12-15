//! In-memory LRU index of published clean cache entries. Built by one scan at
//! open, then kept current by publish/evict, so admission never rescans the
//! directory. Only names of the form `<blake3>-<size>` are entries; unknown
//! files (dirty data, foreign files) are never counted or removed.
use super::policy::Protection;
use crate::prelude::*;
use std::collections::HashMap;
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

/// One published clean cache entry.
struct Entry {
    /// Resolved at scan/publication time, independent of temporary read pins.
    protection: Option<Protection>,
    /// File size in bytes.
    size: u64,
    /// Last access, the LRU key.
    accessed: SystemTime,
    /// Open reads copying from this entry; a pinned entry is never evicted.
    pins: u32,
}

/// Accounting of the clean cache, kept under the cache state mutex.
#[derive(Default)]
pub(super) struct Index {
    /// Applies to existing and future publications, including group restores.
    protection: HashMap<String, Protection>,
    /// Published non-evictable bytes, counted once per physical entry.
    kept: u64,
    /// Entries by file name (`<blake3>-<size>`).
    entries: HashMap<String, Entry>,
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
        let pins = self.remove(&name).map_or(0, |old| old.pins);
        let protection = self.protection.get(&name).copied();
        if protection == Some(Protection::Keep) {
            self.kept += size;
        }
        self.total += size;
        self.entries.insert(
            name,
            Entry {
                protection,
                size,
                accessed,
                pins,
            },
        );
    }
    /// Forget an entry whose file is gone or invalid. Returns its size.
    pub(super) fn forget(&mut self, name: &str) -> Option<u64> {
        self.remove(name).map(|entry| entry.size)
    }
    /// Forget both accounting charges on invalidation, replacement or eviction.
    fn remove(&mut self, name: &str) -> Option<Entry> {
        let entry = self.entries.remove(name)?;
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
                entry.pins += 1;
                true
            }
            None => false,
        }
    }
    /// Releases one pin and advances the access time to `accessed`, if given.
    pub(super) fn unpin(&mut self, name: &str, accessed: Option<SystemTime>) {
        if let Some(entry) = self.entries.get_mut(name) {
            entry.pins = entry.pins.saturating_sub(1);
            if let Some(time) = accessed {
                entry.accessed = entry.accessed.max(time);
            }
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
    fn victim(&self, mode: Admission, now: SystemTime) -> Option<String> {
        self.entries
            .iter()
            .filter(|(_, e)| e.pins == 0 && e.protection != Some(Protection::Keep))
            .filter(|(_, e)| {
                mode == Admission::Demand
                    || now
                        .duration_since(e.accessed)
                        .is_ok_and(|idle| idle >= PREFETCH_PROTECT)
            })
            .min_by(|a, b| {
                a.1.protection
                    .cmp(&b.1.protection)
                    .then_with(|| a.1.accessed.cmp(&b.1.accessed))
                    .then_with(|| a.0.cmp(b.0))
            })
            .map(|(name, _)| name.clone())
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
        let path = root.join(&name);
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
