//! App-confirmed, exact-revision deletes. Only the local queue insertion is
//! atomic; the ordinary uploader subsequently publishes individual tombstones.
use super::{core::lock, explorer_move::visible_files, FsCore};
use crate::mount::{
    namespace::{valid_path, Namespace},
    native_ancestry::Ancestry,
    shared_model::overlaps,
    virtual_drive::{preserve_parent_directories, VirtualDrive},
};
use crate::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(test)]
mod tests;

fn check_selection(files: &[(String, String)]) -> Result<()> {
    anyhow::ensure!((2..=64).contains(&files.len()), "select 2 to 64 files");
    let mut names = BTreeSet::new();
    let mut revisions = BTreeSet::new();
    let mut previous: Option<&str> = None;
    for (path, id) in files {
        anyhow::ensure!(path.len() <= 4096, "file path is too long");
        valid_path(path)?;
        anyhow::ensure!(
            id.len() == 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && revisions.insert(id)
                && names.insert(path.to_lowercase()),
            "invalid or duplicate file selection"
        );
        if let Some(prev) = previous {
            anyhow::ensure!(
                prev < path.as_str()
                    && prev.rsplit_once('/').map(|(p, _)| p)
                        == path.rsplit_once('/').map(|(p, _)| p),
                "select files in strict path order from one folder"
            );
        }
        previous = Some(path);
    }
    Ok(())
}

// A last child disappearing must not also remove (or respell) a directory.
fn effective_dirs(state: &Namespace, files: &BTreeMap<String, String>) -> BTreeSet<String> {
    let mut dirs: BTreeSet<_> = state.directories.iter().cloned().collect();
    for path in state.directories.iter().chain(files.keys()) {
        dirs.extend(path.match_indices('/').map(|(i, _)| path[..i].to_owned()));
    }
    dirs
}

fn prepare(state: &Namespace, files: &[(String, String)]) -> Result<Namespace> {
    let projection = state.full_projection()?;
    let touches = |name: &str| files.iter().any(|(path, _)| overlaps(path, name));
    anyhow::ensure!(
        state
            .pending
            .iter()
            .all(|intent| !touches(&intent.path) && !touches(&intent.event_path))
            && state
                .display_pending(&projection.files)?
                .iter()
                .all(|(p, &i)| {
                    let intent = &state.pending[i];
                    !touches(p) && p == &intent.path && p == &intent.event_path
                }),
        "wait for pending changes before deleting these files"
    );
    // Even an unselected conflict alias may reclaim a reserved name when
    // the uploader commits a tombstone, after the pending overlay is gone.
    anyhow::ensure!(
        projection.conflicts.is_empty(),
        "resolve file and path conflicts before a batch deletion"
    );
    let effective = crate::mount::move_lineage::effective(&state.events)?;
    anyhow::ensure!(
        state
            .events
            .iter()
            .all(|(id, event)| effective.contains_key(id)
                || event
                    .moved
                    .as_ref()
                    .is_none_or(|tag| !touches(&tag.from) && !touches(&tag.to))),
        "wait for the related peer move to finish"
    );
    let mut expected = visible_files(state)?;
    let dirs = effective_dirs(state, &expected);
    for (path, id) in files {
        let revision = projection
            .files
            .get(path)
            .context("selected file is no longer visible")?;
        anyhow::ensure!(
            !dirs.contains(path)
                && revision.event_id == *id
                && revision.event.path == *path
                && revision.event.content.is_some()
                && revision.event.moved.is_none()
                && state.heads_at(path)?.as_slice() == std::slice::from_ref(id)
                && state.published.contains(id)
                && state
                    .bases
                    .get(path)
                    .is_none_or(|base| base.as_slice() == std::slice::from_ref(id))
                && expected.remove(path).as_ref() == Some(id),
            "selected file changed, is ambiguous or is not published; refresh and review again"
        );
    }

    let mut next = state.clone();
    for (path, id) in files {
        let mut deletion = VirtualDrive::draft_intent(path)?;
        deletion.parents.push(id.clone());
        next.pending.push(deletion);
    }
    // All siblings have the same ancestor chain. Decide emptiness once,
    // against the whole batch rather than a prefix of the selection.
    preserve_parent_directories(&mut next, &files[0].0)?;
    next.refresh_directories()?;
    let actual = visible_files(&next)?;
    anyhow::ensure!(
        actual == expected && effective_dirs(&next, &actual) == dirs,
        "deletion would change another entry; nothing changed"
    );
    Ok(next)
}

impl FsCore {
    pub(crate) fn explorer_delete_batch(
        &self,
        generation: u64,
        files: &[(String, String)],
        stopped: &AtomicBool,
    ) -> Result<()> {
        check_selection(files)?;
        anyhow::ensure!(!stopped.load(Ordering::Acquire), "the drive is stopping");
        let _identity = self.native_identity_guard();
        let _gate = self.exclusive().map_err(|e| anyhow!("{e}"))?;
        let touches = |name: &str| files.iter().any(|(path, _)| overlaps(path, name));
        let writes = self.unsealed_write_paths().map_err(|e| anyhow!("{e}"))?;
        anyhow::ensure!(
            files
                .iter()
                .all(|(path, _)| !self.native_move_busy(path, path))
                && writes.iter().all(|p| !touches(p)),
            "close the selected files and finish their writes before deleting"
        );
        let bindings = {
            let handles = lock(&self.handles).map_err(|e| anyhow!("{e}"))?;
            let ids = lock(&self.ids).map_err(|e| anyhow!("{e}"))?;
            anyhow::ensure!(
                handles
                    .files()
                    .all(|file| ids.path(file).is_some_and(|p| !touches(&p))),
                "close open files before deleting"
            );
            files
                .iter()
                .filter_map(|(p, id)| ids.get(p).map(|file| (file, id)))
                .collect::<Vec<_>>()
        };
        {
            let slots = lock(&self.slots).map_err(|e| anyhow!("{e}"))?;
            anyhow::ensure!(
                bindings
                    .iter()
                    .all(|(file, _)| slots.get(file).is_none_or(|slot| slot.idle())),
                "a selected file is still being written"
            );
        }
        let mut state = self
            .drive
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        anyhow::ensure!(
            self.peer && state.version == 6 && !self.drive.pool_sync_roots.is_empty(),
            "batch deletion requires a v6 shared drive"
        );
        anyhow::ensure!(
            (1..u64::MAX).contains(&generation) && generation == state.generation,
            "the drive changed; refresh and review the selection again"
        );
        // Stronger than a lineage check: even a same-file successor must
        // not consume a stale read. Do not call reused_path under StateLock.
        {
            let observed = lock(&self.observed).map_err(|e| anyhow!("{e}"))?;
            for &(file, id) in &bindings {
                let exact = match observed.get(&file) {
                    None => true,
                    Some(Ancestry::Parents(ids)) => ids.as_slice() == std::slice::from_ref(id),
                    Some(Ancestry::Continue(intent)) => {
                        state.committed_intents.get(intent) == Some(id)
                    }
                    Some(Ancestry::Default) => false,
                };
                anyhow::ensure!(exact, "a selected file has a stale or reused identity");
            }
        }
        {
            let pins = lock(&self.drive.pins).map_err(|e| anyhow!("{e}"))?;
            anyhow::ensure!(
                files
                    .iter()
                    .all(|(p, id)| pins.get(p).is_none_or(|r| r.id() == id.as_str())),
                "a selected file is pinned to a different revision"
            );
        }
        {
            let reads = lock(&self.drive.peer_read_pins).map_err(|e| anyhow!("{e}"))?;
            anyhow::ensure!(
                files
                    .iter()
                    .all(|(p, id)| reads.get(p).is_none_or(|seen| seen == id)),
                "a selected file has a stale read fence"
            );
        }
        let mut next = prepare(&state, files)?;
        anyhow::ensure!(!stopped.load(Ordering::Acquire), "the drive is stopping");
        crate::mount::crash::point("delete.before_namespace_save")?;
        if let Err(error) = next.save(&self.drive.root) {
            state.fence_checkpoint_writes();
            stopped.store(true, Ordering::Release);
            return Err(
                error.context("deletion result is uncertain; reopen and check before retrying")
            );
        }
        *state = next;
        // Do not clear persisted editor bases or DAV range fences. Retire
        // only idle native identities and retention pins after durability.
        {
            let mut pins = self.drive.pins.lock().unwrap_or_else(|p| p.into_inner());
            for (path, _) in files {
                pins.remove(path);
            }
        }
        {
            let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
            for (file, _) in &bindings {
                slots.remove(file);
            }
        }
        {
            let mut observed = self.observed.lock().unwrap_or_else(|p| p.into_inner());
            for (file, _) in bindings {
                observed.remove(&file);
            }
        }
        {
            let mut ids = self.ids.lock().unwrap_or_else(|p| p.into_inner());
            for (path, _) in files {
                ids.unlink(path);
            }
        }
        drop(state);
        self.drive.upload.notify();
        Ok(())
    }
}
