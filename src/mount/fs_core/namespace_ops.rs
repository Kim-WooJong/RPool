//! Lookup, listing and namespace changes, with unsealed creates overlaid.
use super::core::{checked, lock, Attr, FsCore};
use super::error::{FsError, FsResult};
use super::identity::FileId;
use crate::mount::virtual_drive::{Revision, VisibleView};
use crate::prelude::*;

#[cfg(test)]
#[path = "namespace_lock_tests.rs"]
mod lock_tests;

impl FsCore {
    /// Namespace guards held by callers keep these linked slots stable.
    /// An editor can be writing a conflict alias that commits at another path.
    pub(super) fn unsealed_write_paths(&self) -> FsResult<BTreeSet<String>> {
        let slots: Vec<_> = lock(&self.slots)?
            .iter()
            .map(|(file, slot)| (*file, slot.clone()))
            .collect();
        let mut paths = BTreeSet::new();
        for (file, slot) in slots {
            if let Some((_, _, event_path)) = slot.summary()? {
                if let Some(path) = lock(&self.ids)?.path(file) {
                    paths.insert(path);
                    paths.insert(event_path);
                }
            }
        }
        Ok(paths)
    }

    /// Unsealed generations of linked files, by path.
    pub(super) fn unsealed(&self) -> FsResult<BTreeMap<String, (FileId, u64, String)>> {
        self.unsealed_in(&self.drive.visible()?)
    }

    /// A conflicting in-flight writer keeps its spool and handle. Until
    /// seal assigns its portable slot it cannot mask a new peer file or dir.
    pub(super) fn unsealed_in(
        &self,
        view: &VisibleView,
    ) -> FsResult<BTreeMap<String, (FileId, u64, String)>> {
        let files: Vec<_> = lock(&self.slots)?
            .iter()
            .map(|(id, slot)| (*id, slot.clone()))
            .collect();
        let mut result = BTreeMap::new();
        for (file, slot) in files {
            let Some((size, tag, logical)) = slot.summary()? else {
                continue;
            };
            let path = {
                let ids = lock(&self.ids)?;
                ids.path(file).filter(|path| ids.get(path) == Some(file))
            };
            let Some(path) = path else { continue };
            if self.peer {
                if !unsealed_slot_available(view, &path, &logical) {
                    continue;
                }
                if path != logical && view.file(&path).is_some() {
                    let base = lock(&self.handles)?.attached_base(file).flatten();
                    let current = self.visible(&path)?;
                    let matches = if let (Some(base), Some(current)) = (base, current) {
                        view.file(&path).is_some_and(|(id, _)| id == current.id())
                            && self.drive.continues_open_revision(&current, &base)?
                    } else {
                        false
                    };
                    if !matches {
                        continue;
                    }
                }
            }
            result.insert(path, (file, size, tag));
        }
        Ok(result)
    }
    /// The file at `path` as this core sees it: an unsealed generation, else
    /// the visible revision, with its version time (see `times`).
    fn file_attr(
        &self,
        view: &VisibleView,
        unsealed: &BTreeMap<String, (FileId, u64, String)>,
        path: &str,
    ) -> FsResult<Option<Attr>> {
        if let Some((id, size, tag)) = unsealed.get(path) {
            return Ok(Some(Attr {
                id: Some(*id),
                size: *size,
                directory: false,
                tag: tag.clone(),
                modified: self.unsealed_time(Some(path), tag),
            }));
        }
        let Some((tag, size)) = view.file(path) else {
            return Ok(None);
        };
        let modified = view
            .file_time(path)
            .and_then(|evidence| self.sealed_time(Some(path), evidence));
        Ok(Some(Attr {
            id: lock(&self.ids)?.get(path),
            size,
            directory: false,
            tag: tag.into(),
            modified,
        }))
    }
    /// True for the root, any path with visible or unsealed descendants, and explicit directories.
    fn is_directory(
        &self,
        view: &VisibleView,
        unsealed: &BTreeMap<String, (FileId, u64, String)>,
        path: &str,
    ) -> bool {
        if path.is_empty() {
            return true;
        }
        let prefix = format!("{path}/");
        view.has_descendant(&prefix)
            || unsealed.keys().any(|p| p.starts_with(&prefix))
            || view.directories().contains(path)
    }

    /// Attributes of `path`: unsealed generation, visible file, or directory; else `NotFound`.
    pub(crate) fn lookup(&self, path: &str) -> FsResult<Attr> {
        let view = self.drive.visible()?;
        let unsealed = self.unsealed_in(&view)?;
        if let Some(attr) = self.file_attr(&view, &unsealed, path)? {
            return Ok(attr);
        }
        if self.is_directory(&view, &unsealed, path) {
            return Ok(Attr {
                id: None,
                size: 0,
                directory: true,
                tag: String::new(),
                modified: None,
            });
        }
        Err(FsError::NotFound)
    }

    /// Entries of `directory` with attributes, merging visible files, unsealed files and explicit
    /// directories (a subdirectory wins over a same-named file).
    pub(crate) fn readdir(&self, directory: &str) -> FsResult<Vec<(String, Attr)>> {
        let view = self.drive.visible()?;
        let unsealed = self.unsealed_in(&view)?;
        if self.file_attr(&view, &unsealed, directory)?.is_some() {
            return Err(FsError::NotDir);
        }
        if !self.is_directory(&view, &unsealed, directory) {
            return Err(FsError::NotFound);
        }
        let prefix = if directory.is_empty() {
            String::new()
        } else {
            format!("{directory}/")
        };
        let folder = Attr {
            id: None,
            size: 0,
            directory: true,
            tag: String::new(),
            modified: None,
        };
        // As in a full listing, a subdirectory wins over a same-named file.
        let mut entries = BTreeMap::new();
        for (child, file) in view.children(&prefix) {
            let attr = match file {
                None => folder.clone(),
                Some(_) => {
                    let path = format!("{prefix}{child}");
                    match self.file_attr(&view, &unsealed, &path)? {
                        Some(attr) => attr,
                        None => continue,
                    }
                }
            };
            entries.insert(child, attr);
        }
        for (path, (id, size, tag)) in &unsealed {
            let Some(relative) = path.strip_prefix(&prefix) else {
                continue;
            };
            match relative.split_once('/') {
                Some((child, _)) => {
                    entries.insert(child.to_owned(), folder.clone());
                }
                None => {
                    if !entries.get(relative).is_some_and(|a| a.directory) {
                        let attr = Attr {
                            id: Some(*id),
                            size: *size,
                            directory: false,
                            tag: tag.clone(),
                            modified: self.unsealed_time(Some(path.as_str()), tag),
                        };
                        entries.insert(relative.to_owned(), attr);
                    }
                }
            }
        }
        for name in view.directories() {
            if let Some(relative) = name.strip_prefix(&prefix) {
                let child = relative.split('/').next().unwrap_or(relative);
                if !child.is_empty() {
                    entries
                        .entry(child.to_owned())
                        .or_insert_with(|| folder.clone());
                }
            }
        }
        Ok(entries.into_iter().collect())
    }

    /// Creates an explicit directory; `Exists` if anything is at `path`.
    pub(crate) fn mkdir(&self, path: &str) -> FsResult<()> {
        checked(path)?;
        let _namespace = self.exclusive()?;
        if self.lookup(path).is_ok() {
            return Err(FsError::Exists);
        }
        Ok(self.drive.create_directory(path)?)
    }

    /// Removes an empty directory; `NotEmpty` if visible or unsealed files remain below it.
    pub(crate) fn rmdir(&self, path: &str) -> FsResult<()> {
        checked(path)?;
        let _namespace = self.exclusive()?;
        if !self.lookup(path)?.directory {
            return Err(FsError::NotDir);
        }
        let prefix = format!("{path}/");
        if self.unsealed()?.keys().any(|p| p.starts_with(&prefix)) {
            return Err(FsError::NotEmpty);
        }
        match self.drive.remove_directory(path)? {
            true => Ok(()),
            false => Err(FsError::NotEmpty),
        }
    }

    /// Under the exclusive namespace guard, retire only an idle binding.
    /// Active handles and in-flight generations still own their old identity.
    fn retire_reused_path(&self, path: &str, current: Option<&Revision>) -> FsResult<()> {
        if !self.reused_path(path, current)? {
            return Ok(());
        }
        let Some(file) = lock(&self.ids)?.get(path) else {
            return Ok(());
        };
        if lock(&self.handles)?.any(file) {
            return Err(FsError::Stale);
        }
        let mut slots = lock(&self.slots)?;
        if slots.get(&file).is_some_and(|slot| !slot.idle()) {
            return Err(FsError::Stale);
        }
        slots.remove(&file);
        drop(slots);
        lock(&self.ids)?.unlink(path);
        lock(&self.observed)?.remove(&file);
        Ok(())
    }

    /// Unlink a file. Open handles keep working; its unsealed writes are never
    /// acknowledged.
    pub(crate) fn delete(&self, path: &str) -> FsResult<()> {
        checked(path)?;
        let _namespace = self.exclusive()?;
        let unsealed = self.unsealed()?.contains_key(path);
        let revision = self.visible(path)?;
        if revision.is_none() && !unsealed {
            return Err(match self.lookup(path) {
                Ok(attr) if attr.directory => FsError::IsDir,
                _ => FsError::NotFound,
            });
        }
        if !unsealed {
            self.retire_reused_path(path, revision.as_ref())?;
        }
        if let Some(revision) = &revision {
            let file = lock(&self.ids)?.get(path);
            match (self.peer, file) {
                (true, Some(file)) => {
                    let ancestry = self.ancestry_for(file, path, Some(revision))?;
                    self.drive.delete_based(path, revision, &ancestry)?;
                }
                _ => self.drive.delete(path)?,
            }
        }
        lock(&self.ids)?.unlink(path);
        Ok(())
    }

    /// Rename a file or directory. Unsealed writes of moved files are sealed
    /// first, because the drive moves acknowledged revisions only.
    pub(crate) fn rename(&self, from: &str, to: &str) -> FsResult<()> {
        checked(from)?;
        checked(to)?;
        // Hash moved unsealed files before taking the exclusive lock, so the
        // seals below only record intents.
        let prefix = format!("{from}/");
        let mut unsealed = BTreeSet::new();
        for (path, (file, _, _)) in self.unsealed()? {
            if path == from || path.starts_with(&prefix) {
                self.prehash(file)?;
                unsealed.insert(path);
            }
        }
        // Link (or, without hard links, copy) the moved sealed images now too,
        // so the MOVE under the lock only renames them into place.
        let mut staged = if from == to {
            Default::default()
        } else {
            self.drive.stage_move(from, &unsealed)
        };
        let _namespace = self.exclusive()?;
        let mut source = self.lookup(from)?;
        if from == to {
            return Ok(());
        }
        let shown_unsealed = self.unsealed()?;
        if !source.directory && !shown_unsealed.contains_key(from) {
            self.retire_reused_path(from, self.visible(from)?.as_ref())?;
            source = self.lookup(from)?;
        }
        if !shown_unsealed.contains_key(to) {
            self.retire_reused_path(to, self.visible(to)?.as_ref())?;
        }
        if source.directory {
            let target = format!("{to}/");
            if self
                .unsealed()?
                .keys()
                .any(|p| p == to || p.starts_with(&target))
            {
                return Err(FsError::Exists);
            }
            let mut sealed_sources = BTreeMap::new();
            for (path, (file, _, intent)) in shown_unsealed {
                if path.starts_with(&prefix) {
                    self.seal_file(file)?;
                    if self.peer {
                        sealed_sources.insert(path, intent);
                    }
                }
            }
            self.drive
                .rename_directory_checked(from, to, &mut staged, &sealed_sources)
                .map_err(move_error)?;
            self.finish_path_move(from, to, true, false);
            return Ok(());
        }
        if matches!(self.lookup(to), Ok(attr) if attr.directory) {
            return Err(FsError::IsDir);
        }
        if let Some(file) = source.id {
            self.seal_file(file)?;
        }
        let sealed_source = if self.peer {
            shown_unsealed.get(from).map(|(_, _, id)| id.as_str())
        } else {
            None
        };
        let moved = self
            .drive
            .rename_file_checked(from, to, &mut staged, sealed_source)
            .map_err(move_error)?;
        self.finish_path_move(from, to, false, false);
        // Rebase to the revision written by MOVE, not a fresh path lookup
        // which may already show a different peer file at the destination.
        if let (Some(file), Some(moved)) = (source.id, moved) {
            lock(&self.observed)?.insert(file, crate::mount::native_ancestry::Ancestry::of(&moved));
            lock(&self.handles)?.rebase(file, Some(moved));
        }
        Ok(())
    }

    /// Drive quota `(used, available)` in bytes from `VirtualDrive::quota`; `None` when unavailable.
    pub(crate) fn statfs(&self) -> Option<(u64, Option<u64>)> {
        self.drive.quota()
    }
}

fn move_error(error: anyhow::Error) -> FsError {
    error.downcast::<FsError>().unwrap_or_else(Into::into)
}

fn unsealed_slot_available(view: &VisibleView, path: &str, logical: &str) -> bool {
    if view.event_path(path).is_some_and(|event| event != logical)
        || view.has_descendant(&format!("{path}/"))
        || view.directories().contains(path)
    {
        return false;
    }
    let mut prefix = String::new();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        let names = view.children(&prefix);
        if names
            .keys()
            .any(|name| name != part && name.to_lowercase() == part.to_lowercase())
        {
            return false;
        }
        let logical_name = format!("{prefix}{part}");
        if view
            .directories()
            .iter()
            .any(|dir| dir != &logical_name && dir.to_lowercase() == logical_name.to_lowercase())
        {
            return false;
        }
        if parts.peek().is_some() && view.file(&logical_name).is_some() {
            return false;
        }
        prefix.push_str(part);
        prefix.push('/');
    }
    true
}
