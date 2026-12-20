//! Staging helpers for a private directory-move candidate only. Neither a
//! partial file group nor a partial directory set may reach the live state.
use super::*;
use crate::mount::folders::FolderRecord;

#[cfg(test)]
mod tests;

impl Namespace {
    /// Settle only the selected deletion chain. A write still needs upload.
    pub(in crate::mount) fn stage_move_deletions(&mut self, target: &Intent) -> Result<bool> {
        let Some(chain) = self.move_deletions(target)? else {
            return Ok(false);
        };
        for deletion in chain {
            self.stage_move_event(&deletion, None, None)?;
        }
        Ok(true)
    }

    /// Equivalent to removing every spelling of every source and THEN
    /// adding all targets. Index the current heads once; preserve tombstone
    /// parents, including the just-created ones for case-only moves.
    pub(in crate::mount) fn relocate_folders(
        &mut self,
        paths: &BTreeMap<String, String>,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut removed = BTreeSet::new();
        for (from, to) in paths {
            valid_path(from)?;
            valid_path(to)?;
            removed.insert(from.to_lowercase());
        }
        let targets: BTreeSet<_> = paths.values().cloned().collect();
        let mut heads = BTreeMap::<String, Vec<String>>::new();
        {
            let referenced: BTreeSet<_> = self
                .folder_records
                .values()
                .flat_map(|f| {
                    f.parents
                        .iter()
                        .map(move |id| (f.path.as_str(), id.as_str()))
                })
                .collect();
            for (id, f) in self.folder_records.iter() {
                if (removed.contains(&f.path.to_lowercase()) || targets.contains(&f.path))
                    && !referenced.contains(&(f.path.as_str(), id.as_str()))
                {
                    heads.entry(f.path.clone()).or_default().push(id.clone());
                }
            }
        }
        for (path, parents) in &mut heads {
            if removed.contains(&path.to_lowercase())
                && parents.iter().any(|p| self.folder_records[p].present)
            {
                let tombstone =
                    FolderRecord::new(&self.device, path, std::mem::take(parents), false)?;
                let id = tombstone.id()?;
                self.folder_records.insert(id.clone(), tombstone);
                parents.push(id);
            }
        }
        for target in targets {
            let parents = heads.remove(&target).unwrap_or_default();
            if parents.iter().any(|id| self.folder_records[id].present) {
                continue;
            }
            let record = FolderRecord::new(&self.device, &target, parents, true)?;
            self.folder_records.insert(record.id()?, record);
        }
        // One projection after ALL files and folders, also for the v3 fixture.
        self.refresh_directories()
    }
}
