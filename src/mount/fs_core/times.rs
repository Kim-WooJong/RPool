//! Modification times as the native frontends report and set them: the
//! core's side of `mount::file_times` (see docs/DRIVE_TIMESTAMPS.md).
//!
//! An unsealed generation keeps its time itself (`Generation::modified`)
//! and publishes it to the core's `Book` under its slot lock, so lookups
//! never lock a generation. Times of sealed versions come from their stored
//! evidence, or from a time the user set this session. The `Book` is a leaf
//! lock; `version_time`'s namespace lookup runs with no core lock held.
use super::core::{lock, FsCore};
use super::error::FsResult;
use super::generation::Generation;
use super::handles::HandleId;
use super::identity::FileId;
use crate::mount::file_times::{self, Evidence, TimeChange, Version};
use crate::mount::virtual_drive::Revision;
use crate::prelude::*;

impl FsCore {
    /// Time of the unsealed generation `intent` of the file at `path`.
    pub(super) fn unsealed_time(&self, path: Option<&str>, intent: &str) -> Option<SystemTime> {
        let image = file_times::spool_image(&self.drive.root, intent)?;
        self.version_time(
            path,
            Version::Unsealed {
                id: intent,
                image: &image,
            },
        )
    }
    /// Time of a sealed version at `path` (`None`: unlinked).
    pub(super) fn sealed_time(
        &self,
        path: Option<&str>,
        evidence: Evidence<'_>,
    ) -> Option<SystemTime> {
        self.version_time(path, Version::Sealed(evidence))
    }
    /// Time of a revision a handle is served.
    pub(super) fn revision_time(
        &self,
        path: Option<&str>,
        revision: &Revision,
    ) -> Option<SystemTime> {
        self.sealed_time(path, Evidence::of(revision))
    }
    fn version_time(&self, path: Option<&str>, version: Version<'_>) -> Option<SystemTime> {
        self.times.time(path, version, |intent| {
            // Called with no core lock held (see `Book::time`).
            let state = self.drive.state.lock().ok()?;
            state.committed_intents.get(intent).cloned()
        })
    }
    /// Publishes `generation`'s time after a change; the caller holds its
    /// slot lock, so publications of one file keep their order.
    pub(super) fn note_generation(&self, generation: &Generation) {
        match generation.modified {
            Some(time) => self.times.record_local(&generation.intent.id, time),
            None => self.times.changed(),
        }
    }

    /// Applies `change` through an open handle. A file with an unsealed
    /// generation gets it there (times belong to the file, not the handle's
    /// view) and keeps it once sealed and after a restart. Otherwise a `Set`
    /// applies, for this session only, to the sealed version the handle sees;
    /// `Freeze`/`Resume` without unsealed writes have nothing to keep.
    pub(crate) fn change_modified(&self, handle: HandleId, change: TimeChange) -> FsResult<()> {
        let file = lock(&self.handles)?.get(handle)?.file;
        if self.change_unsealed(file, None, change)? {
            return Ok(());
        }
        if let TimeChange::Set { time, .. } = change {
            let tag = self.stat(handle)?.tag;
            if !tag.is_empty() {
                self.times.set_explicit(&tag, time);
            }
        }
        Ok(())
    }

    /// Sets the time of the file at `path` (POSIX `utimensat`: a later
    /// write replaces it). Directories keep no time; the call succeeds as
    /// before without effect.
    pub(crate) fn set_modified_at(&self, path: &str, time: SystemTime) -> FsResult<()> {
        let attr = self.lookup(path)?;
        if attr.directory || attr.tag.is_empty() {
            return Ok(());
        }
        let change = TimeChange::Set {
            time,
            sticky: false,
        };
        if let Some(file) = attr.id {
            if self.change_unsealed(file, Some(&attr.tag), change)? {
                return Ok(());
            }
        }
        self.times.set_explicit(&attr.tag, time);
        Ok(())
    }

    /// Applies `change` to `file`'s unsealed generation (only the one of
    /// intent `intent` when given); `false` when it has none.
    fn change_unsealed(
        &self,
        file: FileId,
        intent: Option<&str>,
        change: TimeChange,
    ) -> FsResult<bool> {
        let slot = lock(&self.slots)?.get(&file).cloned();
        let Some(slot) = slot else { return Ok(false) };
        let mut guard = slot.lock()?;
        let Some(generation) = guard.as_mut() else {
            return Ok(false);
        };
        if intent.is_some_and(|intent| intent != generation.intent.id) {
            return Ok(false);
        }
        generation.change_modified(change)?;
        self.note_generation(generation);
        Ok(true)
    }
}
