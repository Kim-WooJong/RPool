//! `FsCore`: open, read, write, truncate and release over shared generations.
//!
//! Lock order: one slot's start lock → `namespace` → one generation slot →
//! drive locks. The id, handle, slot-map and slot-summary locks are leaves:
//! never lock a slot while holding one of them. A seal's fsync and full hash
//! (`prehash`) and a new generation's baseline copy (`mutate`) run with no
//! namespace or generation lock held, so a large file's close or first write
//! never blocks lookups, listings or namespace changes. `observing` is taken
//! with no other core lock held and is held only across one read
//! observation's save (drive namespace lock) and publication in `observed`.
use super::error::{FsError, FsResult};
use super::generation::Generation;
use super::handles::{Handle, HandleId, HandleTable, View};
use super::identity::{FileId, IdTable};
use super::slot::{Counters, Slot, SlotCell};
use crate::mount::namespace::valid_path;
use crate::mount::native_ancestry::Ancestry;
use crate::mount::virtual_drive::{Revision, VirtualDrive};
use crate::prelude::*;
use std::sync::RwLock;

/// Failed unlocked baseline copies (raced by a rename, delete or new base)
/// before a start copies under the locks, which always completes.
const UNLOCKED_STARTS: usize = 3;

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod metadata_tests;

/// Test hook run on the observing thread inside `FsCore::remember`'s slow
/// path: `"observing"` once `observing` is held, `"saved"` after the
/// ancestry save and before `observed` is updated.
#[cfg(test)]
pub(super) mod observe_hook {
    use std::cell::RefCell;
    type Hook = Box<dyn FnMut(&str)>;
    thread_local! {
        static HOOK: RefCell<Option<Hook>> = RefCell::new(None);
    }
    /// Install `hook` (given the stage) for observations on this thread.
    pub(crate) fn set(hook: impl FnMut(&str) + 'static) {
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
    }
    pub(crate) fn clear() {
        HOOK.with(|h| *h.borrow_mut() = None);
    }
    pub(super) fn run(stage: &str) {
        HOOK.with(|h| {
            if let Some(hook) = h.borrow_mut().as_mut() {
                hook(stage);
            }
        });
    }
}

/// What a new generation starts from; equal plans start equal generations.
struct Plan {
    /// Drive path the generation writes.
    path: String,
    /// Visible revision it copies its baseline from, `None` for a new file.
    base: Option<Revision>,
    /// Ancestry recorded for the edit (pool-sync workspaces only).
    ancestry: Option<Ancestry>,
}
impl Plan {
    /// True when starting needs a baseline copy (`keep` > 0 bytes of an existing base).
    fn copies(&self, keep: u64) -> bool {
        self.base.as_ref().is_some_and(|b| keep.min(b.size()) > 0)
    }
    /// Same path, base revision and ancestry, so a generation started for `other` fits `self`.
    fn same(&self, other: &Plan) -> bool {
        self.path == other.path
            && self.base.as_ref().map(Revision::id) == other.base.as_ref().map(Revision::id)
            && self.ancestry == other.ancestry
    }
    /// Starts a generation from this plan keeping the first `keep` baseline bytes.
    fn start(&self, drive: &VirtualDrive, keep: u64) -> Result<Generation> {
        Generation::start(
            drive,
            &self.path,
            self.base.as_ref(),
            keep,
            self.ancestry.as_ref(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// How a handle is opened.
pub(crate) enum Access {
    /// Read-only handle.
    Read,
    /// Write handle; `truncate` empties the file at open, `append` writes at the end.
    Write {
        /// Empty the file when it is opened.
        truncate: bool,
        /// Every write goes to the current end of the file.
        append: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// Attributes of a file or directory as frontends report them.
pub(crate) struct Attr {
    /// Session file id; `None` for directories and not-yet-seen files.
    pub(crate) id: Option<FileId>,
    /// Size in bytes (0 for directories).
    pub(crate) size: u64,
    /// Is a directory.
    pub(crate) directory: bool,
    /// Revision or intent id; changes whenever content changes.
    pub(crate) tag: String,
    /// Modification time of this version when stored evidence gives one
    /// (see `mount::file_times`); `None` for directories and unknown times,
    /// which frontends report as the mount start time.
    pub(crate) modified: Option<SystemTime>,
}

type MoveObserver = Box<dyn Fn(&str, &str, bool) + Send + Sync>;
type MoveBusy = Box<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// Native filesystem core: tracks handles, unsealed generations and identities.
pub(crate) struct FsCore {
    /// Drive that stores revisions and pending writes.
    pub(super) drive: Arc<VirtualDrive>,
    /// Shared by data operations, exclusive for namespace changes.
    pub(super) namespace: RwLock<()>,
    /// Path ↔ file id table.
    pub(super) ids: Mutex<IdTable>,
    /// Open handles.
    pub(super) handles: Mutex<HandleTable>,
    /// Generation slot per file with open writes.
    pub(super) slots: Mutex<BTreeMap<FileId, Slot>>,
    /// Summary change counters of this core's slots (see `view_cache`).
    pub(super) counters: Arc<Counters>,
    /// Pool-sync workspace: peers change files, so handles keep the revision
    /// they started from and edits descend from what was actually read.
    pub(super) peer: bool,
    /// Edit ancestry of the last read or seal. Only active handles and other
    /// byte readers keep a spool lease; remembering an id never pins bytes.
    pub(super) observed: Mutex<BTreeMap<FileId, Ancestry>>,
    /// Serializes changed read observations: each one's ancestry save and
    /// `observed` update finish before the next starts (see `remember`).
    pub(super) observing: Mutex<()>,
    path_moves: Mutex<Option<MoveObserver>>,
    native_opens_busy: Mutex<Option<MoveBusy>>,
    native_identity: Mutex<()>,
    /// In-memory version times of this core (a leaf lock, see `times`).
    pub(super) times: crate::mount::file_times::Book,
}

/// Locks `mutex`, mapping poisoning to an I/O error.
pub(super) fn lock<T>(mutex: &Mutex<T>) -> FsResult<std::sync::MutexGuard<'_, T>> {
    mutex
        .lock()
        .map_err(|_| FsError::Io(anyhow!("filesystem core lock poisoned")))
}
/// `InvalidPath` unless `path` is a valid drive path.
pub(super) fn checked(path: &str) -> FsResult<()> {
    valid_path(path).map_err(|_| FsError::InvalidPath)
}

impl FsCore {
    /// Pool-sync workspaces (and the local-only test fixture).
    pub(crate) fn new(drive: Arc<VirtualDrive>) -> FsResult<Self> {
        let peer = !drive.pool_sync_roots.is_empty();
        Ok(Self {
            drive,
            namespace: RwLock::new(()),
            ids: Mutex::new(IdTable::default()),
            handles: Mutex::new(HandleTable::default()),
            slots: Mutex::new(BTreeMap::new()),
            counters: Arc::default(),
            peer,
            observed: Mutex::new(BTreeMap::new()),
            observing: Mutex::new(()),
            path_moves: Mutex::new(None),
            native_opens_busy: Mutex::new(None),
            native_identity: Mutex::new(()),
            times: Default::default(),
        })
    }
    /// Installed by the native frontend before requests are served. The
    /// observer owns only its path table, not the core or any namespace lock.
    pub(crate) fn observe_path_moves(
        &self,
        observer: impl Fn(&str, &str, bool) + Send + Sync + 'static,
    ) {
        *self.path_moves.lock().unwrap() = Some(Box::new(observer));
    }

    /// Acquired before any namespace guard by WinFsp operations that use or
    /// register path-based contexts, and by asynchronous Explorer moves.
    pub(crate) fn native_identity_guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.native_identity
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    #[cfg(all(windows, feature = "winfsp"))]
    pub(crate) fn observe_native_opens(
        &self,
        busy: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
    ) {
        *self.native_opens_busy.lock().unwrap() = Some(Box::new(busy));
    }

    pub(super) fn native_move_busy(&self, from: &str, to: &str) -> bool {
        self.native_opens_busy
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|busy| busy(from, to))
    }

    /// The caller holds the exclusive namespace lock, after a durable move.
    pub(super) fn finish_path_move(&self, from: &str, to: &str, directory: bool, external: bool) {
        let mut ids = self.ids.lock().unwrap_or_else(|p| p.into_inner());
        if directory {
            ids.rename_directory(from, to);
        } else {
            ids.rename(from, to);
        }
        drop(ids);
        let observer = self.path_moves.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(observer) = &*observer {
            observer(from, to, external);
        }
    }

    /// Records the revision a handle of `file` read; cloud reads persist it
    /// as the path's base so later edits descend from it.
    pub(super) fn remember(&self, file: FileId, revision: &Revision) -> FsResult<()> {
        if !self.peer {
            return Ok(());
        }
        let recorded = || -> FsResult<bool> {
            let observed = lock(&self.observed)?;
            Ok(observed.get(&file).is_some_and(|r| r.records(revision)))
        };
        // Hot path: `observed` only names a read revision after its ancestry
        // save succeeded, so a repeated read of it neither takes the drive's
        // namespace lock nor waits for another observation's save.
        if recorded()? {
            return Ok(());
        }
        // A changed observation saves and then publishes with no other
        // observation in between. Otherwise an id1 save overtaken by an id2
        // save and publication would publish id1 last: `observed` would name
        // id1 while the durable base is id2, and the next id1 read would skip
        // its save.
        let _observing = lock(&self.observing)?;
        #[cfg(test)]
        observe_hook::run("observing");
        if recorded()? {
            return Ok(());
        }
        // Persist before publishing: a failed ancestry save must be retried
        // by the next read of this revision, not hidden by `observed`.
        if let Revision::Cloud { id, .. } = revision {
            let path = {
                let ids = lock(&self.ids)?;
                ids.path(file).filter(|path| ids.get(path) == Some(file))
            };
            if let Some(path) = path {
                self.drive.observe_read(&path, id)?;
            }
        }
        #[cfg(test)]
        observe_hook::run("saved");
        lock(&self.observed)?.insert(file, Ancestry::of(revision));
        Ok(())
    }
    /// Ancestry for an edit that does not keep existing bytes (truncate,
    /// create, delete): the last revision read, else what this workspace last
    /// did at the path (see `VirtualDrive::unread_ancestry`).
    #[cfg(test)]
    pub(super) fn read_ancestry(&self, file: FileId, path: &str) -> FsResult<Ancestry> {
        self.ancestry_for(file, path, self.visible(path)?.as_ref())
    }

    pub(super) fn ancestry_for(
        &self,
        file: FileId,
        path: &str,
        visible: Option<&Revision>,
    ) -> FsResult<Ancestry> {
        if let Some(read) = lock(&self.observed)?.get(&file) {
            return Ok(read.clone());
        }
        Ok(self.drive.unread_ancestry(path, visible)?)
    }
    /// Namespace lock in shared mode (data operations).
    pub(super) fn shared(&self) -> FsResult<std::sync::RwLockReadGuard<'_, ()>> {
        self.namespace
            .read()
            .map_err(|_| FsError::Io(anyhow!("filesystem core lock poisoned")))
    }
    /// Namespace lock in exclusive mode (namespace changes).
    pub(super) fn exclusive(&self) -> FsResult<std::sync::RwLockWriteGuard<'_, ()>> {
        self.namespace
            .write()
            .map_err(|_| FsError::Io(anyhow!("filesystem core lock poisoned")))
    }
    /// The file's generation slot, created on first use.
    pub(super) fn slot(&self, file: FileId) -> FsResult<Slot> {
        Ok(lock(&self.slots)?
            .entry(file)
            .or_insert_with(|| Arc::new(SlotCell::new(self.counters.clone())))
            .clone())
    }
    /// Visible revision at `path`, `None` if no file is there.
    pub(super) fn visible(&self, path: &str) -> FsResult<Option<Revision>> {
        Ok(self.drive.visible_revision(path)?)
    }
    /// Whether the file has unsealed writes; `None` when it has no slot.
    pub(super) fn unsealed_size(&self, file: FileId) -> FsResult<Option<(u64, String)>> {
        let slot = lock(&self.slots)?.get(&file).cloned();
        let Some(slot) = slot else { return Ok(None) };
        Ok(slot.summary()?.map(|(size, id, _)| (size, id)))
    }

    /// Opens `path` with `access`. `create` allows creating a missing file for writing,
    /// `exclusive` fails if it exists. Truncating or creating writes start a generation at once;
    /// reads of a file without unsealed writes get a snapshot of the visible revision.
    pub(crate) fn open(
        &self,
        path: &str,
        access: Access,
        create: bool,
        exclusive: bool,
    ) -> FsResult<HandleId> {
        checked(path)?;
        let _namespace = self.shared()?;
        let view = self.peer.then(|| self.drive.visible()).transpose()?;
        let visible = self.visible(path)?;
        let known = lock(&self.ids)?.get(path);
        let (unsealed, split) = if let Some(view) = &view {
            if view.file(path).map(|(id, _)| id) != visible.as_ref().map(Revision::id) {
                return Err(FsError::Stale);
            }
            let unsealed = self.unsealed_in(view)?.contains_key(path);
            (
                unsealed,
                !unsealed && self.reused_path(path, visible.as_ref())?,
            )
        } else {
            (
                known
                    .map(|id| self.unsealed_size(id))
                    .transpose()?
                    .flatten()
                    .is_some(),
                false,
            )
        };
        let exists = visible.is_some() || unsealed;
        if !exists && self.lookup(path).is_ok_and(|attr| attr.directory) {
            return Err(FsError::IsDir);
        }
        if exists && exclusive {
            return Err(FsError::Exists);
        }
        if !exists && !(create && access != Access::Read) {
            return Err(FsError::NotFound);
        }
        let file = if split {
            lock(&self.ids)?.fork(path)
        } else {
            lock(&self.ids)?.id(path)
        };
        if let Some(revision) = &visible {
            if self.peer {
                // Retention protection only; ancestry comes from actual reads.
                self.drive.observe_open(path, revision);
            } else {
                // Persist ancestry and keep cloud bytes from retention while served.
                self.drive.pin_read(path, revision)?;
            }
        }
        // Attached handles of one file share a base; a peer revision reaches
        // them only after all of them are closed.
        let joined = if self.peer {
            lock(&self.handles)?.attached_base(file)
        } else {
            None
        };
        let (write, append, truncate) = match access {
            Access::Read => (false, false, false),
            Access::Write { truncate, append } => (true, append, truncate),
        };
        if write && (truncate || !exists) {
            let slot = self.slot(file)?;
            let mut generation = slot.lock()?;
            match generation.as_mut() {
                Some(g) => {
                    let truncated = g.truncate(&self.drive, 0);
                    self.note_generation(g);
                    truncated?
                }
                None => {
                    let ancestry = if self.peer {
                        let ancestry = match (split, &visible) {
                            (true, Some(revision)) => Ancestry::of(revision),
                            _ => self.ancestry_for(file, path, visible.as_ref())?,
                        };
                        Some(ancestry)
                    } else {
                        None
                    };
                    *generation = Some(Generation::start(
                        &self.drive,
                        path,
                        visible.as_ref(),
                        0,
                        ancestry.as_ref(),
                    )?)
                }
            }
        }
        let view = match (&visible, write || unsealed) {
            (Some(revision), false) => View::Snapshot(revision.clone()),
            _ => View::Attached {
                base: joined.unwrap_or(visible),
            },
        };
        Ok(lock(&self.handles)?.insert(Handle {
            file,
            write,
            append,
            view,
        }))
    }

    /// A same-file peer successor may share the attached base, a reused
    /// display path carrying unrelated bytes may not.
    pub(super) fn reused_path(&self, path: &str, current: Option<&Revision>) -> FsResult<bool> {
        if !self.peer {
            return Ok(false);
        }
        let Some(file) = lock(&self.ids)?.get(path) else {
            return Ok(false);
        };
        if self.unsealed_size(file)?.is_some() && !self.unsealed()?.contains_key(path) {
            return Ok(true);
        }
        let base = lock(&self.handles)?
            .attached_base(file)
            .flatten()
            .map(|rev| Ancestry::of(&rev));
        let mut prior = base.or(lock(&self.observed)?.get(&file).cloned());
        if prior.is_none() {
            prior = lock(&self.handles)?
                .snapshot_base(file)
                .as_ref()
                .map(Ancestry::of);
        }
        Ok(match (prior, current) {
            (Some(prior), Some(current)) => !self.drive.continues_open_ancestry(current, &prior)?,
            (Some(_), None) => true,
            _ => false,
        })
    }

    /// Reads `count` bytes at `offset` as the handle sees the file: its snapshot, the shared
    /// unsealed generation, or the current base revision.
    pub(crate) fn read_at(&self, handle: HandleId, offset: u64, count: usize) -> FsResult<Vec<u8>> {
        let handle = lock(&self.handles)?.get(handle)?;
        let base = match handle.view {
            View::Snapshot(revision) => {
                self.remember(handle.file, &revision)?;
                return Ok(self.drive.read(&revision, offset, count)?);
            }
            View::Attached { base } => base,
        };
        let slot = lock(&self.slots)?.get(&handle.file).cloned();
        if let Some(slot) = slot {
            if let Some(generation) = slot.lock()?.as_mut() {
                return Ok(generation.read_at(offset, count)?);
            }
        }
        // Local: a linked file reads its current revision, an unlinked one its
        // last. Pool sync: the shared base, so a peer update never mixes in.
        let current = match (self.peer, lock(&self.ids)?.path(handle.file)) {
            (false, Some(path)) => self.visible(&path)?,
            _ => base,
        };
        match current {
            Some(revision) => {
                self.remember(handle.file, &revision)?;
                Ok(self.drive.read(&revision, offset, count)?)
            }
            None => Ok(vec![]),
        }
    }

    /// Attributes of an open handle's file as that handle sees it, including
    /// after an unlink (for fstat-style queries).
    pub(crate) fn stat(&self, handle: HandleId) -> FsResult<Attr> {
        let handle = lock(&self.handles)?.get(handle)?;
        let unsealed = match handle.view {
            View::Snapshot(_) => None,
            View::Attached { .. } => self.unsealed_size(handle.file)?,
        };
        let path = lock(&self.ids)?.path(handle.file);
        if let Some((size, tag)) = unsealed {
            return Ok(Attr {
                id: Some(handle.file),
                size,
                directory: false,
                modified: self.unsealed_time(path.as_deref(), &tag),
                tag,
            });
        }
        let revision = match handle.view {
            View::Snapshot(revision) => Some(revision),
            View::Attached { base } => match (self.peer, path.as_deref()) {
                (false, Some(path)) => self.visible(path)?,
                _ => base,
            },
        };
        Ok(Attr {
            id: Some(handle.file),
            size: revision.as_ref().map_or(0, |r| r.size()),
            directory: false,
            modified: revision
                .as_ref()
                .and_then(|r| self.revision_time(path.as_deref(), r)),
            tag: revision.map(|r| r.id().to_string()).unwrap_or_default(),
        })
    }

    /// Runs `change` on the file's generation, starting one with the first
    /// `keep` bytes of the file's current revision when there is none.
    ///
    /// The baseline copy of a new generation runs holding only this file's
    /// start lock, so other files' operations proceed (same-file writers wait
    /// on the start lock). The prepared generation is installed only if,
    /// under the locks again, nothing changed what it would start from (a
    /// rename, delete, new revision or concurrent truncating open); otherwise
    /// it is discarded and the start is planned again.
    fn mutate(
        &self,
        handle: HandleId,
        keep: u64,
        change: impl FnOnce(&mut Generation, &VirtualDrive) -> Result<()>,
    ) -> FsResult<()> {
        let file = lock(&self.handles)?.get(handle)?.file;
        let mut change = Some(change);
        let mut apply = |generation: &mut Generation| -> FsResult<()> {
            let change = change.take().expect("a mutation applies once");
            Ok(change(generation, &self.drive)?)
        };
        let mut attempts = 0;
        loop {
            let slot = self.slot(file)?;
            let _starting = slot.starting()?;
            // While started, the slot cannot be dropped (`SlotCell::idle`).
            if !Arc::ptr_eq(&slot, &self.slot(file)?) {
                continue;
            }
            let plan = {
                let _namespace = self.shared()?;
                let mut generation = slot.lock()?;
                // Re-read under the slot lock: a concurrent seal has finished rebasing.
                let handle = self.writer(handle)?;
                if let Some(generation) = generation.as_mut() {
                    return apply(generation);
                }
                let plan = self.plan(file, &handle, keep)?;
                if !plan.copies(keep) || attempts >= UNLOCKED_STARTS {
                    let generation = generation.insert(plan.start(&self.drive, keep)?);
                    return apply(generation);
                }
                plan
            };
            // The slow part, holding only the start lock.
            let prepared = plan.start(&self.drive, keep)?;
            let stale = {
                let _namespace = self.shared()?;
                let mut generation = slot.lock()?;
                let current = generation.is_none()
                    && self
                        .writer(handle)
                        .and_then(|h| self.plan(file, &h, keep))
                        .is_ok_and(|now| now.same(&plan));
                if current {
                    let generation = generation.insert(prepared);
                    return apply(generation);
                }
                prepared
            };
            // Never acknowledged; the next round reports any lasting error.
            let _ = stale.discard(&self.drive);
            attempts += 1;
        }
    }
    /// The handle, which must be a write handle.
    fn writer(&self, handle: HandleId) -> FsResult<Handle> {
        let handle = lock(&self.handles)?.get(handle)?;
        if !handle.write {
            return Err(FsError::ReadOnly);
        }
        Ok(handle)
    }
    /// What a new generation of `file` starts from, for a change keeping the
    /// first `keep` bytes.
    fn plan(&self, file: FileId, handle: &Handle, keep: u64) -> FsResult<Plan> {
        let path = lock(&self.ids)?.path(file).ok_or(FsError::Stale)?;
        let (base, ancestry) = if self.peer {
            // The bytes kept and the recorded ancestry are the same revision.
            let base = match &handle.view {
                View::Attached { base } => base.clone(),
                View::Snapshot(revision) => Some(revision.clone()),
            };
            if keep > 0 {
                let ancestry = base.as_ref().map(Ancestry::of).unwrap_or(Ancestry::Default);
                (base, Some(ancestry))
            } else {
                let current = self.visible(&path)?;
                if let Some(base) = &base {
                    let same = match &current {
                        Some(current) => self.drive.continues_open_revision(current, base)?,
                        None => false,
                    };
                    if !same {
                        return Ok(Plan {
                            path,
                            ancestry: Some(Ancestry::of(base)),
                            base: Some(base.clone()),
                        });
                    }
                }
                let ancestry = self.ancestry_for(file, &path, current.as_ref())?;
                (current, Some(ancestry))
            }
        } else {
            (self.visible(&path)?, None)
        };
        Ok(Plan {
            path,
            base,
            ancestry,
        })
    }

    /// Writes all of `bytes` or fails. As with POSIX, a failed write may leave
    /// a prefix in the unsealed generation that a later `fsync` seals.
    pub(crate) fn write_at(&self, handle: HandleId, offset: u64, bytes: &[u8]) -> FsResult<usize> {
        let append = lock(&self.handles)?.get(handle)?.append;
        self.mutate(handle, u64::MAX, |generation, drive| {
            let offset = if append { generation.size } else { offset };
            offset
                .checked_add(bytes.len() as u64)
                .context("write range overflow")?;
            let written = generation.write_at(drive, offset, bytes);
            self.note_generation(generation);
            written
        })?;
        Ok(bytes.len())
    }

    /// Truncates or extends the file to `len` bytes through a write handle (starts a generation if needed).
    pub(crate) fn truncate(&self, handle: HandleId, len: u64) -> FsResult<()> {
        self.mutate(handle, len, |generation, drive| {
            let truncated = generation.truncate(drive, len);
            self.note_generation(generation);
            truncated
        })
    }

    /// Whether `handle` is an open write handle (whose close may seal).
    pub(crate) fn writes(&self, handle: HandleId) -> bool {
        lock(&self.handles).is_ok_and(|h| h.get(handle).is_ok_and(|h| h.write))
    }

    /// Closes a handle. The last write handle seals the file's unsealed writes;
    /// an unlinked file's unsealed writes are discarded instead.
    /// The seal's flush and hash run before the namespace lock is taken
    /// (`prehash`), so other operations are not held up by a large file.
    pub(crate) fn release(&self, handle: HandleId) -> FsResult<()> {
        // Best guess at whether this closes the last writer; `finish` decides
        // under the lock and re-hashes itself if a write raced this hash.
        let closing = lock(&self.handles)?.get(handle)?;
        let hashed = if closing.write && lock(&self.handles)?.writers(closing.file) == 1 {
            self.prehash(closing.file)
        } else {
            Ok(())
        };
        let _namespace = self.shared()?;
        let (released, writers, remaining) = {
            let mut handles = lock(&self.handles)?;
            let released = handles.remove(handle)?;
            (
                released.clone(),
                handles.writers(released.file),
                handles.any(released.file),
            )
        };
        let mut result = Ok(());
        if released.write && writers == 0 {
            result = self.finish(released.file, hashed);
        }
        if !remaining {
            let mut slots = lock(&self.slots)?;
            if slots.get(&released.file).is_some_and(|slot| slot.idle()) {
                slots.remove(&released.file);
            }
            drop(slots);
            lock(&self.ids)?.forget_detached(released.file);
        }
        result
    }

    /// `hashed` is the result of this release's `prehash`; its failure is a
    /// seal failure (as when the seal itself flushed and hashed).
    fn finish(&self, file: FileId, hashed: FsResult<()>) -> FsResult<()> {
        let linked = lock(&self.ids)?.path(file).is_some();
        if linked {
            let sealed = hashed.and_then(|()| self.seal_file(file));
            if sealed.is_err() {
                // No writer is left to retry. Forget the unacknowledged
                // generation; its spool stays on disk for recovery.
                let slot = lock(&self.slots)?.get(&file).cloned();
                if let Some(slot) = slot {
                    drop(slot.lock()?.take());
                }
            }
            return sealed;
        }
        let slot = lock(&self.slots)?.get(&file).cloned();
        if let Some(slot) = slot {
            let taken = slot.lock()?.take();
            if let Some(generation) = taken {
                generation.discard(&self.drive)?;
            }
        }
        Ok(())
    }
}
