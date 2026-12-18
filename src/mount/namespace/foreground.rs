//! Foreground namespace work. Only an unambiguous subset of v6 placement
//! takes the shortcut. The general projection remains the authority for
//! aliases, moved members, unresolved dependencies and hidden folders.
use super::{valid_path, validation, Namespace, Projected, Shared};
use crate::prelude::*;

#[cfg(test)]
mod tests;

/// Short-lived: never cached across a queue, commit or folder mutation.
pub(super) struct Prepared {
    pub(super) resolved: Projected,
    pub(super) overlay: Overlay,
}

pub(super) struct Overlay {
    pub(super) displayed: BTreeMap<String, usize>,
    direct: bool,
}

impl Namespace {
    /// For independent new files and exact single-head edits/deletes, every
    /// requested slot is already the one `path_projection::pending` would
    /// choose. Check the stronger union (before subtracting any deletions).
    /// It must also contain ALL live folder candidates, including ancestors:
    /// no deletion can then reveal a different spelling or a hidden folder.
    fn direct_slots(&self, base: &Projected) -> Option<BTreeMap<String, usize>> {
        if self.version != 6
            || !self
                .checks
                .complete_folders(&self.folder_records, &self.directories)
        {
            return None;
        }
        // A single local deletion may consume an earlier fresh create. The
        // general overlay follows a unique id, not merely a matching name.
        // Do not assume that uniqueness before Namespace::validate runs.
        if self.pending.iter().any(|i| i.depends_on.is_some()) {
            let mut seen = std::collections::HashSet::with_capacity(self.pending.len());
            if !self.pending.iter().all(|i| seen.insert(i.id.as_str())) {
                return None;
            }
        }
        let mut displayed: BTreeMap<String, usize> = BTreeMap::new();
        let mut added = BTreeSet::new();
        for (i, item) in self.pending.iter().enumerate() {
            if item.event_path != item.path {
                return None;
            }
            if let Some(previous) = item.depends_on.as_deref() {
                let slot = displayed.get_mut(&item.path)?;
                let create = &self.pending[*slot];
                if item.spool.is_some()
                    || !item.parents.is_empty()
                    || create.id != previous
                    || create.spool.as_deref() != Some(previous)
                    || !create.parents.is_empty()
                    || create.depends_on.is_some()
                    || base.contains_key(&item.path)
                    || self.committed_intents.contains_key(previous)
                {
                    return None;
                }
                // Exactly the general overlay's `known` case: same latest
                // slot, still a write. Keep its name in the stronger union,
                // and both intents on disk. A second dependent falls back.
                *slot = i;
                continue;
            }
            if displayed.insert(item.path.clone(), i).is_some() {
                return None;
            }
            match (item.parents.as_slice(), base.get(&item.path)) {
                ([], None) if item.spool.is_some() => {}
                ([id], Some(r)) if r.event_id == *id && r.event.path == item.path => {}
                _ => return None,
            }
            if item.spool.is_some() {
                added.insert(item.path.as_str());
            }
        }
        let index = self.checks.index(base, &self.directories)?;
        if !index.unambiguous || !index.admits(&added) {
            return None;
        }
        Some(displayed)
    }

    pub(super) fn overlay(&self, resolved: &Projected) -> Result<Overlay> {
        if !self.pending.is_empty() {
            if let Some(displayed) = self.direct_slots(resolved) {
                return Ok(Overlay {
                    displayed,
                    direct: true,
                });
            }
        }
        Ok(Overlay {
            displayed: crate::mount::path_projection::pending(self, resolved)?,
            direct: false,
        })
    }

    pub(super) fn paths_with(
        &self,
        resolved: &Projected,
        displayed: &BTreeMap<String, usize>,
    ) -> BTreeSet<String> {
        let mut files: BTreeSet<_> = validation::committed_files(resolved)
            .map(str::to_owned)
            .collect();
        for (path, &index) in displayed {
            if self.pending[index].spool.is_some() {
                files.insert(path.clone());
            } else {
                files.remove(path);
            }
        }
        files
    }

    /// Save may pass this same result straight to validate_with. Only the
    /// directory set can change here; the general overlay is computed from
    /// folder records, NOT from this derived set.
    pub(super) fn prepare_folders(&mut self) -> Result<Option<Prepared>> {
        if self.folder_records.is_empty() {
            if !self.directories.is_empty() {
                self.directories = Shared::default();
            }
            return Ok(None);
        }
        let resolved = self.projected()?;
        let overlay = self.overlay(&resolved)?;
        if !overlay.direct {
            let files = self.paths_with(&resolved, &overlay.displayed);
            let effective = crate::mount::folders::projected(&self.folder_records, &files);
            if *self.directories != effective {
                self.directories = Shared::new(effective);
            }
        }
        Ok(Some(Prepared { resolved, overlay }))
    }

    /// Called after checking the paths, identities, parents and dependencies
    /// of every intent. Even generated display aliases must be valid paths.
    pub(super) fn validate_display(&self, resolved: &Projected, overlay: &Overlay) -> Result<()> {
        if overlay.direct {
            return Ok(());
        }
        let displayed = &overlay.displayed;
        let mut added = BTreeSet::new();
        for (path, &i) in displayed {
            if self.pending[i].spool.is_some() {
                valid_path(path)?;
                added.insert(path.as_str());
            }
        }
        if self
            .checks
            .index(resolved, &self.directories)
            .is_some_and(|idx| idx.admits(&added))
        {
            return Ok(());
        }
        // A deletion can resolve a pair in the conservative union. Decide
        // those cases using exactly the previous live-set validation.
        let mut live: BTreeSet<&str> = validation::committed_files(resolved).collect();
        for (path, &i) in displayed {
            if self.pending[i].spool.is_some() {
                live.insert(path);
            } else {
                live.remove(path.as_str());
            }
        }
        validation::check_paths(&live, &self.directories)
    }

    /// True is a proof of a vacant *committed* name. The caller must still
    /// check unsealed files, pending names and logical conflict reservations.
    /// A false result is inconclusive and uses the original complete scan.
    pub(in crate::mount) fn simple_copy_target(
        &self,
        evidence: &super::FolderEvidence,
        folder: &str,
        path: &str,
    ) -> Result<bool> {
        let base = self.projected()?;
        if base.contains_key(path) {
            return Ok(false);
        }
        let Some(displayed) = self.direct_slots(&base) else {
            return Ok(false);
        };
        if !self
            .checks
            .index(&base, &self.directories)
            .is_some_and(|index| index.admits(&BTreeSet::from([path])))
        {
            return Ok(false);
        }
        // A matching explicit record proves the folder exists; file-based
        // evidence requires at least one exact visible descendant.
        evidence.matches(self, folder, |name| {
            displayed.get(name).map_or_else(
                || base.contains_key(name),
                |&i| self.pending[i].spool.is_some(),
            )
        })
    }

    /// Preserve the pre-add view for every ancestor, in the same order as
    /// before, but stop at the first visible descendant instead of copying
    /// every path in the pool. Root files have no parents to promote.
    pub(in crate::mount) fn empty_parents<'p>(&self, path: &'p str) -> Result<Vec<&'p str>> {
        let parents = || path.match_indices('/').map(|(i, _)| &path[..i]);
        if parents().all(|p| self.directories.contains(p)) {
            return Ok(Vec::new());
        }
        let base = self.projected()?;
        let displayed = self.display_pending(&base)?;
        Ok(parents()
            .filter(|parent| {
                let prefix = format!("{parent}/");
                let pending = displayed
                    .range(prefix.clone()..)
                    .take_while(|(p, _)| p.starts_with(&prefix))
                    .any(|(_, &i)| self.pending[i].spool.is_some());
                !pending
                    && !base
                        .range(prefix.clone()..)
                        .take_while(|(p, _)| p.starts_with(&prefix))
                        .any(|(p, r)| r.event.content.is_some() && !displayed.contains_key(p))
            })
            .collect())
    }
}
