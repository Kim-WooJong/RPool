//! Deliberate same-file conflict resolution, not an alias rename or purge.
use super::{core::lock, explorer_move::visible_files, FsCore};
use crate::drive_history::{
    checkpoint,
    conflict_resolution::{Candidate, Evidence, Plan, Receipt},
};
use crate::mount::{
    namespace::{valid_path, Namespace},
    shared_model::overlaps,
    virtual_drive::VirtualDrive,
};
use crate::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

fn inspect(
    state: &Namespace,
    path: &str,
    take: &str,
    open: &BTreeSet<String>,
) -> Result<(Plan, Evidence, BTreeSet<String>)> {
    valid_path(path)?;
    anyhow::ensure!(
        state.version == 6,
        "conflict resolution requires a v6 shared drive"
    );
    let projection = state.full_projection()?;
    let mut matches = projection.conflicts.iter().filter(|group| {
        group.path == path
            || group
                .branches
                .iter()
                .any(|branch| branch.file.as_deref() == Some(path))
    });
    let group = matches
        .next()
        .context("no eligible conflict at this path")?;
    anyhow::ensure!(
        matches.next().is_none()
            && !group.path_collision
            && !group.original_unavailable
            && !group.ambiguous_original
            && group.originals.len() == 1
            && group.branches.len() >= 2,
        "only edits of the same file with one common original can be resolved here"
    );
    anyhow::ensure!(
        projection
            .conflicts
            .iter()
            .all(|other| !other.path_collision || !overlaps(&other.path, &group.path)),
        "this file participates in a structural path conflict"
    );
    // heads_at omits carried cross-path edits; equality with the visible
    // branches therefore rejects them instead of folding them into this file.
    let heads = state.heads_at(&group.path)?;
    let mut ids: Vec<_> = group
        .branches
        .iter()
        .map(|branch| branch.revision.clone())
        .collect();
    ids.sort();
    anyhow::ensure!(
        ids == heads,
        "this conflict includes an alias from another path or move"
    );
    // Classify the entire set before inspecting individual publication flags:
    // the outcome must not depend on which revision ID sorts first.
    if let Some(deletion) = group.branches.iter().find(|b| b.file.is_none()) {
        bail!(
            "deletion {} conflicts with edits; save the edits from Versions and leave the conflict open",
            deletion.revision
        );
    }
    let mut affected: BTreeSet<_> = group.originals.iter().cloned().collect();
    affected.insert(group.path.clone());
    let mut candidates = Vec::with_capacity(group.branches.len());
    let mut evidence = Evidence {
        originals: BTreeMap::new(),
        payloads: BTreeMap::new(),
        events: state.events.len(),
        folders: state.folder_records.len(),
    };
    for name in &group.originals {
        let original = projection
            .files
            .get(name)
            .context("missing conflict original")?;
        anyhow::ensure!(
            original.event.path == group.path && original.event.content.is_some(),
            "the conflict original belongs to a different file"
        );
        evidence
            .originals
            .insert(name.clone(), original.event_id.clone());
    }
    for branch in &group.branches {
        let id = &branch.revision;
        let event = state
            .events
            .get(id)
            .context("conflict revision is no longer known")?;
        let display = branch
            .file
            .as_ref()
            .context("missing conflict edit path")?;
        anyhow::ensure!(
            event.path == group.path
                && event.moved.is_none()
                && projection
                    .files
                    .get(display)
                    .is_some_and(|file| &file.event_id == id),
            "this conflict includes a move or a structurally different path"
        );
        let content = event
            .content
            .as_ref()
            .context("a candidate contains no file data")?;
        anyhow::ensure!(
            state.published.contains(id),
            "wait for all candidate revisions to be acknowledged on the metadata replicas"
        );
        evidence.payloads.insert(id.clone(), content.clone());
        affected.insert(display.clone());
        candidates.push(Candidate {
            id: id.clone(),
            worker: branch.worker.clone(),
            size: content.size,
            display_path: display.clone(),
        });
    }
    anyhow::ensure!(
        evidence.payloads.contains_key(take),
        "the selected revision is not a current published candidate"
    );
    let touches = |name: &str| affected.iter().any(|path| overlaps(name, path));
    anyhow::ensure!(
        open.iter().all(|name| !touches(name))
            && state
                .pending
                .iter()
                .all(|intent| !touches(&intent.path) && !touches(&intent.event_path))
            && state
                .display_pending(&projection.files)?
                .keys()
                .all(|name| !touches(name)),
        "close the affected files and wait for their pending writes before resolving"
    );
    // Even an incomplete tagged move may make this group change when its
    // other half arrives. Do not resolve either end while it is incomplete.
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
        "wait for the related peer move to complete"
    );
    candidates.sort_by(|a, b| a.id.cmp(&b.id));
    Ok((
        Plan {
            path: group.path.clone(),
            selected: take.into(),
            candidates,
        },
        evidence,
        affected,
    ))
}

impl FsCore {
    /// A partial pull can return Ok after skipping broken checkpoints. Do not
    /// mistake that for a complete observation, or force a background retry.
    pub(crate) fn conflict_observation(&self) -> Result<u64> {
        self.drive.reception.conflict_epoch().context(
            "peer metadata is unavailable, incomplete or updating; wait for sync and preview again",
        )
    }

    pub(crate) fn conflict_plan(&self, path: &str, take: &str) -> Result<(Plan, Evidence)> {
        let _gate = self.exclusive().map_err(|e| anyhow!("{e}"))?;
        let open = self.unsealed_write_paths().map_err(|e| anyhow!("{e}"))?;
        let state = self
            .drive
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        anyhow::ensure!(
            !self.drive.pool_sync_roots.is_empty(),
            "conflict resolution requires a shared drive"
        );
        let (plan, evidence, _) = inspect(&state, path, take, &open)?;
        Ok((plan, evidence))
    }

    /// The final observation and the local change must belong to one
    /// uninterrupted reception epoch. All remote checks precede this fence.
    pub(crate) fn conflict_commit_observed(
        &self,
        expected: &Plan,
        verified: &Evidence,
        observed: u64,
        stopped: &AtomicBool,
    ) -> Result<Receipt> {
        let _admission = self.drive.reception.hold_conflict(observed)
            .context("metadata reception interrupted; preview again")?;
        self.conflict_commit(expected, verified, stopped)
    }

    fn conflict_commit(
        &self,
        expected: &Plan,
        verified: &Evidence,
        stopped: &AtomicBool,
    ) -> Result<Receipt> {
        let _identity = self.native_identity_guard();
        let _gate = self.exclusive().map_err(|e| anyhow!("{e}"))?;
        let mut open = self.unsealed_write_paths().map_err(|e| anyhow!("{e}"))?;
        {
            let handles = lock(&self.handles).map_err(|e| anyhow!("{e}"))?;
            let ids = lock(&self.ids).map_err(|e| anyhow!("{e}"))?;
            open.extend(handles.files().filter_map(|id| ids.path(id)));
        }
        let mut state = self
            .drive
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        anyhow::ensure!(
            !self.drive.pool_sync_roots.is_empty(),
            "conflict resolution requires a shared drive"
        );
        let (plan, mut evidence, affected) =
            inspect(&state, &expected.path, &expected.selected, &open)?;
        anyhow::ensure!(
            &plan == expected && serde_json::to_vec(&evidence)? == serde_json::to_vec(verified)?,
            "the conflict or reviewed revisions changed; preview again"
        );
        let content = evidence
            .payloads
            .remove(&plan.selected)
            .context("missing chosen edit")?;
        anyhow::ensure!(
            affected
                .iter()
                .all(|path| !self.native_move_busy(path, path)),
            "close the affected files before resolving"
        );
        let mut expected_view = visible_files(&state)?;
        for name in &affected {
            expected_view.remove(name);
        }
        let mut next = state.clone();
        let mut intent = VirtualDrive::draft_intent(&plan.path)?;
        intent.parents = plan.candidates.iter().map(|c| c.id.clone()).collect();
        let revision = next.commit(&intent, Some(content))?;
        next.refresh_directories()?;
        expected_view.insert(plan.path.clone(), revision.clone());
        anyhow::ensure!(
            visible_files(&next)? == expected_view
                && next.directories == state.directories
                && next
                    .full_projection()?
                    .conflicts
                    .iter()
                    .all(|group| group.path != plan.path),
            "the resolution would also change another entry; no resolution was saved"
        );
        // A reader that closed before resolution may still be editing the
        // previously read bytes. Keep its persisted ancestry so its later
        // write is not mistaken for an edit of the newly chosen revision.
        checkpoint::ensure_running(stopped)?;
        if let Err(error) = next.save(&self.drive.root) {
            state.fence_checkpoint_writes();
            stopped.store(true, Ordering::Release);
            return Err(
                error.context("resolution result is uncertain; reopen and check before retrying")
            );
        }
        *state = next;
        self.drive
            .pins
            .lock()
            .unwrap()
            .retain(|name, _| !affected.contains(name));
        // No open affected context remains. Retire any cached inode and idle
        // file ID rather than retargeting an old conflict-alias pathname.
        for name in &affected {
            self.finish_path_move(name, name, false, true);
        }
        drop(state);
        self.drive.publish.notify();
        Ok(Receipt {
            path: plan.path,
            revision,
            publication_pending: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::{
        fs_core::Access, history_bridge::testing::v6_drive, shared_model::Event,
        virtual_tests::content,
    };

    fn edit(worker: &str, path: &str, parents: Vec<String>, bytes: Option<&[u8]>) -> Event {
        Event {
            moved: None,
            version: 1,
            worker: worker.into(),
            device: worker.into(),
            path: path.into(),
            parents,
            content: bytes.map(content),
        }
    }

    fn fixture() -> (tempfile::TempDir, FsCore, String, String, String) {
        let tmp = tempfile::tempdir().unwrap();
        let base = edit("base", "docs/report.txt", vec![], Some(b"base"));
        let o = base.id().unwrap();
        let a = edit("a", "docs/report.txt", vec![o.clone()], Some(b"alpha"));
        let b = edit("b", "docs/report.txt", vec![o.clone()], Some(b"beta"));
        let (x, y) = (a.id().unwrap(), b.id().unwrap());
        let drive = v6_drive(
            tmp.path(),
            [(o.clone(), base), (x.clone(), a), (y.clone(), b)].into(),
        );
        (tmp, FsCore::new(Arc::new(drive)).unwrap(), o, x, y)
    }

    fn ingest(core: &FsCore, event: Event) -> String {
        let id = event.id().unwrap();
        let mut state = core.drive.state.lock().unwrap();
        state.ingest([(id.clone(), event)].into()).unwrap();
        state.published.insert(id.clone());
        state.save(&core.drive.root).unwrap();
        id
    }

    #[test]
    fn conflict_resolution_durable_new_head_preserves_history_and_late_edits() {
        let (root, core, base, a, b) = fixture();
        let stop = AtomicBool::new(false);
        let (plan, chosen) = core.conflict_plan("docs/report.txt", &b).unwrap();
        assert_eq!(plan.candidates.len(), 2);
        assert_eq!(
            core.conflict_plan(&plan.candidates[0].display_path, &b)
                .unwrap()
                .0,
            plan
        );
        core.drive.observe_read("docs/report.txt", &base).unwrap();
        let before = core.drive.state.lock().unwrap().generation;
        let receipt = core.conflict_commit(&plan, &chosen, &stop).unwrap();
        assert!(receipt.publication_pending);
        let durable = Namespace::load_existing(root.path()).unwrap();
        assert_eq!(durable.generation, before + 1);
        let mut parents = vec![a.clone(), b.clone()];
        parents.sort();
        assert_eq!(durable.events[&receipt.revision].parents, parents);
        assert_eq!(
            durable.events[&receipt.revision]
                .content
                .as_ref()
                .unwrap()
                .hash,
            content(b"beta").hash
        );
        for prior in [&base, &a, &b] {
            assert!(durable.events.contains_key(prior));
        }
        assert!(durable.full_projection().unwrap().conflicts.is_empty());
        assert_eq!(
            durable.projected().unwrap()["docs/report.txt"].event_id,
            receipt.revision
        );
        let visible = core.drive.visible_revision("docs/report.txt").unwrap();
        assert_eq!(
            core.drive
                .unread_ancestry("docs/report.txt", visible.as_ref())
                .unwrap(),
            crate::mount::native_ancestry::Ancestry::Parents(vec![base.clone()])
        );
        assert!(core.conflict_commit(&plan, &chosen, &stop).is_err());
        let late = ingest(
            &core,
            edit("late", "docs/report.txt", vec![a], Some(b"offline edit")),
        );
        let state = core.drive.state.lock().unwrap();
        let conflict = &state.full_projection().unwrap().conflicts[0];
        assert!(conflict
            .branches
            .iter()
            .any(|branch| branch.revision == late));
        assert!(conflict
            .branches
            .iter()
            .any(|branch| branch.revision == receipt.revision));
    }

    #[test]
    fn conflict_resolution_refuses_changed_heads_open_writes_and_unpublished_candidates() {
        let (_root, core, base, _a, b) = fixture();
        let stop = AtomicBool::new(false);
        let (plan, chosen) = core.conflict_plan("docs/report.txt", &b).unwrap();
        let h = core
            .open("docs/report.txt", Access::Read, false, false)
            .unwrap();
        assert!(core.conflict_commit(&plan, &chosen, &stop).is_err());
        core.release(h).unwrap();
        let peer = ingest(
            &core,
            edit("third", "docs/report.txt", vec![base], Some(b"third")),
        );
        let before = core.drive.state.lock().unwrap().generation;
        assert!(core.conflict_commit(&plan, &chosen, &stop).is_err());
        assert_eq!(core.drive.state.lock().unwrap().generation, before);
        core.drive.state.lock().unwrap().published.remove(&peer);
        assert!(core.conflict_plan("docs/report.txt", &b).is_err());
    }

    #[test]
    fn conflict_resolution_rejects_deletion_and_structural_aliases() {
        let (_root, core, _base, a, b) = fixture();
        ingest(&core, edit("delete", "docs/report.txt", vec![a], None));
        assert!(core.conflict_plan("docs/report.txt", &b).is_err());
        let (_root, core, _base, _a, b) = fixture();
        ingest(&core, edit("file", "docs", vec![], Some(b"structural")));
        assert!(core.conflict_plan("docs/report.txt", &b).is_err());
    }

    #[test]
    fn conflict_resolution_concurrent_different_choices_remain_conflicts() {
        let (root, core, _base, a, b) = fixture();
        let second = tempfile::tempdir().unwrap();
        let events = Namespace::load_existing(root.path()).unwrap().events;
        let other = FsCore::new(Arc::new(v6_drive(second.path(), (*events).clone()))).unwrap();
        let stop = AtomicBool::new(false);
        let (p1, c1) = core.conflict_plan("docs/report.txt", &a).unwrap();
        let (p2, c2) = other.conflict_plan("docs/report.txt", &b).unwrap();
        let r1 = core.conflict_commit(&p1, &c1, &stop).unwrap();
        let r2 = other.conflict_commit(&p2, &c2, &stop).unwrap();
        let event = other.drive.state.lock().unwrap().events[&r2.revision].clone();
        ingest(&core, event);
        let state = core.drive.state.lock().unwrap();
        let heads = state.heads_at("docs/report.txt").unwrap();
        assert_eq!(heads.len(), 2);
        assert!(heads.contains(&r1.revision) && heads.contains(&r2.revision));
        assert_eq!(state.full_projection().unwrap().conflicts.len(), 1);
    }
}
