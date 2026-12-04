//! A single durable namespace save for all the selected version switches.
use super::{core::lock, FsCore};
use crate::drive_history::checkpoint::{
    ensure_running, Plan, Receipt, Row, Snapshot, MAX_CANDIDATES,
};
use crate::drive_history::checkpoint_store::{in_folder, Binding, Member, Set};
use crate::mount::{
    history_bridge::Content,
    namespace::{random_id, valid_path, Intent, Namespace},
};
use crate::prelude::*;
use std::sync::atomic::AtomicBool;

fn folded_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    a == b || in_folder(&a, &b) || in_folder(&b, &a)
}

fn ancestor(state: &Namespace, target: &str, from: &str) -> bool {
    let mut queue = vec![from];
    let mut seen = BTreeSet::new();
    while let Some(id) = queue.pop() {
        if id == target {
            return true;
        }
        if seen.insert(id) {
            if let Some(event) = state.events.get(id).filter(|event| event.content.is_some()) {
                queue.extend(event.parents.iter().map(String::as_str));
            }
        }
    }
    false
}

/// An invisible, leased spool image. Its receipt and the batch's pending
/// intents are installed only after verification and the final target check.
pub(crate) struct Staged<'a> {
    drive: &'a crate::mount::history_bridge::VirtualDrive,
    intent: Intent,
    _lease: Arc<()>,
    recording: bool,
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        if !self.recording {
            let _ = self.drive.discard_unsealed(&self.intent);
        }
    }
}

struct BudgetWriter<'a> {
    file: File,
    drive: &'a crate::mount::history_bridge::VirtualDrive,
    stopped: &'a AtomicBool,
    hash: blake3::Hasher,
}

impl Write for BudgetWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        ensure_running(self.stopped).map_err(std::io::Error::other)?;
        self.drive
            .write_spool_bytes(&mut self.file, bytes)
            .map_err(std::io::Error::other)?;
        self.hash.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl FsCore {
    pub(crate) fn checkpoint_stage(
        &self,
        row: &Row,
        content: &Content,
        stopped: &AtomicBool,
        write: impl FnOnce(&mut dyn Write) -> Result<()>,
    ) -> Result<Staged<'_>> {
        ensure_running(stopped)?;
        let id = random_id()?;
        let intent = Intent {
            id: id.clone(),
            path: row.path.clone(),
            event_path: row.path.clone(),
            parents: vec![row.from.clone()],
            spool: Some(id.clone()),
            size: content.size,
            hash: content.hash.clone(),
            depends_on: None,
        };
        let lease = self.drive.local_lease(&id);
        fs::create_dir(self.drive.root.join("spool").join(id))?;
        let staged = Staged {
            drive: &self.drive,
            intent,
            _lease: lease,
            recording: false,
        };
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.drive.spool_path(&staged.intent))?;
        let mut output = BudgetWriter {
            file,
            drive: &self.drive,
            stopped,
            hash: blake3::Hasher::new(),
        };
        write(&mut output)?;
        anyhow::ensure!(
            output.file.metadata()?.len() == content.size
                && output.hash.finalize().to_hex().as_str() == content.hash,
            "checkpoint spool image does not match the exact version"
        );
        output.file.sync_all()?;
        // Route to an independent full upload, even if a live file currently
        // shares bytes or chunks with the archive being restored.
        let route = self
            .drive
            .spool_path(&staged.intent)
            .with_file_name("full-upload.json");
        crate::mount::namespace::durable_json(&route, &format!("virtual-{}", staged.intent.id))?;
        Ok(staged)
    }

    fn checkpoint_binding(&self, state: &Namespace) -> Result<Binding> {
        anyhow::ensure!(
            state.version == 6 && !self.drive.pool_sync_roots.is_empty(),
            "folder checkpoints need a pool-sync drive"
        );
        let mut roots = self.drive.pool_sync_roots.clone();
        roots.sort();
        let generation = blake3::hash(&serde_json::to_vec(&(
            &roots,
            self.drive.policy.native_crypt,
        ))?)
        .to_hex()
        .to_string();
        Ok(Binding {
            pool: self.drive.pool.clone(),
            workspace: state.device.clone(),
            generation,
        })
    }

    pub(crate) fn checkpoint_capture(&self, folder: &str) -> Result<Snapshot> {
        if !folder.is_empty() {
            valid_path(folder)?;
        }
        let _gate = self.exclusive().map_err(|e| anyhow!("{e}"))?;
        let open = self.unsealed_write_paths().map_err(|e| anyhow!("{e}"))?;
        let state = self
            .drive
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        let binding = self.checkpoint_binding(&state)?;
        let projection = state.full_projection()?;
        let mut choices: Vec<_> = projection
            .files
            .iter()
            .filter(|(path, rev)| {
                in_folder(path, folder)
                    && rev.event.path == **path
                    && rev.event.content.is_some()
                    && state.published.contains(&rev.event_id)
                    && !state.pending.iter().any(|intent| {
                        folded_overlap(&intent.path, path)
                            || folded_overlap(&intent.event_path, path)
                    })
                    && !open.iter().any(|name| folded_overlap(name, path))
                    && !projection
                        .conflicts
                        .iter()
                        .any(|conflict| folded_overlap(&conflict.path, path))
            })
            .take(MAX_CANDIDATES + 1)
            .map(|(path, rev)| Member {
                path: path.clone(),
                revision: rev.event_id.clone(),
            })
            .collect();
        let truncated = choices.len() > MAX_CANDIDATES;
        choices.truncate(MAX_CANDIDATES);
        Ok(Snapshot {
            binding,
            choices,
            truncated,
        })
    }

    pub(crate) fn checkpoint_plan(&self, set: &Set) -> Result<(Plan, BTreeMap<String, Content>)> {
        let _gate = self.exclusive().map_err(|e| anyhow!("{e}"))?;
        let open = self.unsealed_write_paths().map_err(|e| anyhow!("{e}"))?;
        let state = self
            .drive
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        self.checkpoint_plan_locked(set, &state, &open)
    }

    pub(crate) fn checkpoint_comparison(
        &self,
        set: &Set,
    ) -> Result<(
        crate::drive_history::checkpoint::Comparison,
        BTreeMap<String, Content>,
    )> {
        use crate::drive_history::checkpoint::{Blocked, Comparison};
        let _gate = self.exclusive().map_err(|e| anyhow!("{e}"))?;
        let open = self.unsealed_write_paths().map_err(|e| anyhow!("{e}"))?;
        let opened = {
            let ids = lock(&self.ids).map_err(|e| anyhow!("{e}"))?;
            let handles = lock(&self.handles).map_err(|e| anyhow!("{e}"))?;
            set.members
                .iter()
                .filter(|m| ids.get(&m.path).is_some_and(|file| handles.any(file)))
                .map(|m| m.path.as_str())
                .collect::<BTreeSet<_>>()
        };
        let state = self
            .drive
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        let (plan, payloads, mut blocked) = self.checkpoint_members_locked(set, &state, &open)?;
        for row in plan
            .rows
            .iter()
            .filter(|row| row.from != row.to && opened.contains(row.path.as_str()))
        {
            blocked.push((row.path.clone(), Blocked::Open));
        }
        Ok((
            Comparison {
                plan,
                blocked,
                unverified: None,
            },
            payloads,
        ))
    }

    fn checkpoint_plan_locked(
        &self,
        set: &Set,
        state: &Namespace,
        open: &BTreeSet<String>,
    ) -> Result<(Plan, BTreeMap<String, Content>)> {
        let (plan, payloads, blocked) = self.checkpoint_members_locked(set, state, open)?;
        if let Some((path, reason)) = blocked.first() {
            bail!("{path} cannot be switched ({reason:?}); nothing changed");
        }
        Ok((plan, payloads))
    }

    #[allow(clippy::type_complexity)]
    fn checkpoint_members_locked(
        &self,
        set: &Set,
        state: &Namespace,
        open: &BTreeSet<String>,
    ) -> Result<(
        Plan,
        BTreeMap<String, Content>,
        Vec<(String, crate::drive_history::checkpoint::Blocked)>,
    )> {
        use crate::drive_history::checkpoint::Blocked;
        set.validate()?;
        anyhow::ensure!(
            set.binding == self.checkpoint_binding(state)?,
            "this checkpoint belongs to a different drive workspace or generation"
        );
        let projection = state.full_projection()?;
        let mut rows = Vec::with_capacity(set.members.len());
        let mut payloads = BTreeMap::new();
        let mut blocked = Vec::new();
        for member in &set.members {
            let path = &member.path;
            if projection
                .conflicts
                .iter()
                .any(|conflict| folded_overlap(&conflict.path, path))
            {
                blocked.push((path.clone(), Blocked::Conflict));
                continue;
            }
            if state
                .pending
                .iter()
                .any(|i| folded_overlap(&i.path, path) || folded_overlap(&i.event_path, path))
                || open.iter().any(|name| folded_overlap(name, path))
            {
                blocked.push((path.clone(), Blocked::Pending));
                continue;
            }
            let Some(current) = projection
                .files
                .get(path)
                .filter(|r| r.event.path == *path && r.event.content.is_some())
            else {
                blocked.push((path.clone(), Blocked::Missing));
                continue;
            };
            let Some(target) = state
                .events
                .get(&member.revision)
                .filter(|event| event.path == *path)
                .and_then(|event| event.content.as_ref())
            else {
                blocked.push((path.clone(), Blocked::Missing));
                continue;
            };
            if !ancestor(state, &member.revision, &current.event_id) {
                blocked.push((path.clone(), Blocked::Missing));
                continue;
            }
            if !state.published.contains(&current.event_id)
                || !state.published.contains(&member.revision)
            {
                blocked.push((path.clone(), Blocked::Pending));
                continue;
            }
            rows.push(Row {
                path: path.clone(),
                from: current.event_id.clone(),
                to: member.revision.clone(),
                size: target.size,
            });
            payloads.insert(member.revision.clone(), target.clone());
        }
        rows.sort_by(|a, b| a.path.cmp(&b.path));
        Ok((
            Plan {
                set: set.clone(),
                rows,
            },
            payloads,
            blocked,
        ))
    }

    /// All provider verification happens before taking the filesystem locks.
    /// Dirty files, stale expectations, or changed content reject the whole set.
    pub(crate) fn checkpoint_apply(
        &self,
        confirmed: &Plan,
        payloads: &BTreeMap<String, Content>,
        mut staged: BTreeMap<String, Staged<'_>>,
        stopped: &AtomicBool,
    ) -> Result<Receipt> {
        ensure_running(stopped)?;
        let _gate = self.exclusive().map_err(|e| anyhow!("{e}"))?;
        let open = self.unsealed_write_paths().map_err(|e| anyhow!("{e}"))?;
        {
            let ids = lock(&self.ids).map_err(|e| anyhow!("{e}"))?;
            let handles = lock(&self.handles).map_err(|e| anyhow!("{e}"))?;
            for row in confirmed.rows.iter().filter(|row| row.from != row.to) {
                anyhow::ensure!(
                    !ids.get(&row.path).is_some_and(|file| handles.any(file)),
                    "{} is open; close it and preview again",
                    row.path
                );
            }
        }
        let mut state = self
            .drive
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        let (plan, checked) = self.checkpoint_plan_locked(&confirmed.set, &state, &open)?;
        anyhow::ensure!(
            &plan == confirmed && serde_json::to_vec(&checked)? == serde_json::to_vec(payloads)?,
            "the target versions changed; preview again"
        );
        ensure_running(stopped)?;
        let changed = plan.rows.iter().filter(|row| row.from != row.to).count();
        anyhow::ensure!(staged.len() == changed, "missing verified checkpoint image");
        let mut next = state.clone();
        for row in plan.rows.iter().filter(|row| row.from != row.to) {
            let image = staged
                .get(&row.path)
                .context("missing verified checkpoint image")?;
            let content = &checked[&row.to];
            anyhow::ensure!(
                image.intent.path == row.path
                    && image.intent.parents.as_slice() == [row.from.as_str()]
                    && image.intent.size == content.size
                    && image.intent.hash == content.hash,
                "checkpoint spool does not match the confirmed version"
            );
            next.pending.push(image.intent.clone());
        }
        if changed != 0 {
            next.validate()?;
            ensure_running(stopped)?;
            for image in staged.values_mut() {
                image.recording = true;
                self.drive.record_intent(&image.intent)?;
            }
            if let Err(error) = next.save(&self.drive.root) {
                match Namespace::load_existing(&self.drive.root) {
                    Ok(mut recovered) if recovered.device == state.device => {
                        recovered.worker.clone_from(&state.worker);
                        *state = recovered;
                        self.drive.upload.notify();
                    }
                    _ => {
                        state.fence_checkpoint_writes();
                        stopped.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
                return Err(error.context("folder switch durability is uncertain; remount or check the drive before retrying"));
            }
            *state = next;
            self.drive.upload.notify();
        }
        Ok(Receipt { changed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::{
        fs_core::Access,
        history_bridge::{testing::v6_drive, Event},
        virtual_drive::fixture_reopen,
        virtual_tests::content,
    };

    fn event(path: &str, parent: Option<String>, bytes: &[u8]) -> Event {
        Event {
            moved: None,
            version: 1,
            path: path.into(),
            parents: parent.into_iter().collect(),
            content: Some(content(bytes)),
            device: "other-device".into(),
            worker: "peer".into(),
        }
    }

    fn fixture(root: &Path) -> (FsCore, Set) {
        let mut events = BTreeMap::new();
        let mut members = Vec::new();
        for (path, first, second) in [
            ("dir/a", &b"A0"[..], &b"A1"[..]),
            ("dir/b", &b"B0"[..], &b"B1"[..]),
            ("dir/other", &b"C0"[..], &b"C1"[..]),
        ] {
            let previous = event(path, None, first);
            let old = previous.id().unwrap();
            let current = event(path, Some(old.clone()), second);
            events.insert(old.clone(), previous);
            events.insert(current.id().unwrap(), current);
            if path != "dir/other" {
                members.push(Member {
                    path: path.into(),
                    revision: old,
                });
            }
        }
        let core = FsCore::new(Arc::new(v6_drive(root, events))).unwrap();
        let snapshot = core.checkpoint_capture("dir").unwrap();
        assert_eq!(snapshot.choices.len(), 3);
        let set = Set::new("before", "dir".into(), snapshot.binding, members).unwrap();
        (core, set)
    }

    fn staged<'a>(
        core: &'a FsCore,
        plan: &Plan,
        payloads: &BTreeMap<String, Content>,
        stop: &AtomicBool,
    ) -> BTreeMap<String, Staged<'a>> {
        plan.rows
            .iter()
            .filter(|row| row.from != row.to)
            .map(|row| {
                let bytes = if row.path == "dir/a" { b"A0" } else { b"B0" };
                let image = core
                    .checkpoint_stage(row, &payloads[&row.to], stop, |file| {
                        Ok(file.write_all(bytes)?)
                    })
                    .unwrap();
                (row.path.clone(), image)
            })
            .collect()
    }

    #[test]
    fn folder_checkpoint_switches_all_selected_in_one_durable_save() {
        let root = tempfile::tempdir().unwrap();
        let (core, set) = fixture(root.path());
        let (plan, payloads) = core.checkpoint_plan(&set).unwrap();
        let stop = AtomicBool::new(false);
        let staged = staged(&core, &plan, &payloads, &stop);
        let (generation, untouched) = {
            let state = core.drive.state.lock().unwrap();
            (
                state.generation,
                state.projected().unwrap()["dir/other"].event_id.clone(),
            )
        };
        assert_eq!(
            core.checkpoint_apply(&plan, &payloads, staged, &stop)
                .unwrap()
                .changed,
            2
        );
        drop(core);
        let reopened = fixture_reopen(root.path());
        {
            let state = reopened.state.lock().unwrap();
            assert_eq!(state.generation, generation + 1);
            assert_eq!(state.projected().unwrap()["dir/other"].event_id, untouched);
            assert_eq!(state.pending.len(), 2);
            for row in &plan.rows {
                let intent = state
                    .pending
                    .iter()
                    .find(|intent| row.path == intent.path)
                    .unwrap();
                assert_eq!(intent.parents.as_slice(), [row.from.as_str()]);
                assert_eq!(intent.hash, payloads[&row.to].hash);
            }
        }
        let current = reopened.view().unwrap();
        assert_eq!(reopened.read(&current["dir/a"], 0, 10).unwrap(), b"A0");
        assert_eq!(reopened.read(&current["dir/b"], 0, 10).unwrap(), b"B0");
    }

    #[test]
    fn folder_checkpoint_refuses_all_on_missing_bytes_open_file_or_changed_peer() {
        let root = tempfile::tempdir().unwrap();
        let (core, set) = fixture(root.path());
        let (plan, payloads) = core.checkpoint_plan(&set).unwrap();
        let stop = AtomicBool::new(false);
        let generation = core.drive.state.lock().unwrap().generation;
        let row = &plan.rows[0];
        assert!(core
            .checkpoint_stage(row, &payloads[&row.to], &stop, |file| Ok(
                file.write_all(b"XX")?
            ))
            .is_err());
        assert!(core
            .checkpoint_apply(&plan, &payloads, BTreeMap::new(), &stop)
            .is_err());
        assert_eq!(core.drive.state.lock().unwrap().generation, generation);
        let handle = core.open("dir/b", Access::Read, false, false).unwrap();
        assert!(core
            .checkpoint_apply(
                &plan,
                &payloads,
                staged(&core, &plan, &payloads, &stop),
                &stop
            )
            .is_err());
        core.release(handle).unwrap();
        let b = plan.rows.iter().find(|row| row.path == "dir/b").unwrap();
        let remote = event(&b.path, Some(b.from.clone()), b"peer edited");
        let remote_id = remote.id().unwrap();
        {
            let mut state = core.drive.state.lock().unwrap();
            state.events.insert(remote_id.clone(), remote);
            state.published.insert(remote_id.clone());
        }
        let baseline = core.drive.state.lock().unwrap().generation;
        assert!(core
            .checkpoint_apply(
                &plan,
                &payloads,
                staged(&core, &plan, &payloads, &stop),
                &stop
            )
            .is_err());
        let state = core.drive.state.lock().unwrap();
        assert_eq!(state.generation, baseline);
        assert!(state.pending.is_empty());
        let projection = state.projected().unwrap();
        assert_eq!(projection["dir/a"].event_id, plan.rows[0].from);
        assert_eq!(projection["dir/b"].event_id, remote_id);
        assert_eq!(fs::read_dir(root.path().join("spool")).unwrap().count(), 0);
    }

    #[test]
    fn folder_checkpoint_does_not_follow_a_tombstone_into_a_new_file() {
        let root = tempfile::tempdir().unwrap();
        let (core, set) = fixture(root.path());
        let (plan, _) = core.checkpoint_plan(&set).unwrap();
        let row = &plan.rows[0];
        let mut deletion = event(&row.path, Some(row.from.clone()), b"");
        deletion.content = None;
        let deleted = deletion.id().unwrap();
        let recreated = event(&row.path, Some(deleted.clone()), b"replacement");
        let next = recreated.id().unwrap();
        let mut state = core.drive.state.lock().unwrap();
        state.events.insert(deleted.clone(), deletion);
        state.events.insert(next.clone(), recreated);
        state.published.extend([deleted, next]);
        drop(state);
        assert!(core.checkpoint_plan(&set).is_err());
    }

    #[test]
    fn explorer_checkpoint_refuses_an_aliased_pending_write() {
        use crate::drive_history::checkpoint::Blocked;
        let root = tempfile::tempdir().unwrap();
        let (core, set) = fixture(root.path());
        let (plan, payloads) = core.checkpoint_plan(&set).unwrap();
        let row = &plan.rows[0];
        let id = random_id().unwrap();
        {
            let mut state = core.drive.state.lock().unwrap();
            state.pending.push(Intent {
                id: id.clone(),
                path: "peer-alias/a".into(),
                event_path: row.path.clone(),
                parents: vec![row.from.clone()],
                spool: Some(id),
                size: 1,
                hash: blake3::hash(b"x").to_hex().to_string(),
                depends_on: None,
            });
        }
        let report = core.checkpoint_comparison(&set).unwrap().0;
        assert_eq!(report.blocked, [(row.path.clone(), Blocked::Pending)]);
        assert!(core
            .checkpoint_capture("dir")
            .unwrap()
            .choices
            .iter()
            .all(|member| member.path != row.path));
        let stop = AtomicBool::new(false);
        assert!(core
            .checkpoint_apply(
                &plan,
                &payloads,
                staged(&core, &plan, &payloads, &stop),
                &stop
            )
            .is_err());
        assert_eq!(core.drive.state.lock().unwrap().pending.len(), 1);
    }

    #[test]
    fn explorer_checkpoint_blocks_an_unsealed_alias_by_event_path() {
        use crate::drive_history::checkpoint::Blocked;
        let root = tempfile::tempdir().unwrap();
        let (core, set) = fixture(root.path());
        let writer = core
            .open(
                "peer-alias",
                Access::Write {
                    truncate: true,
                    append: false,
                },
                true,
                true,
            )
            .unwrap();
        let file = core.ids.lock().unwrap().get("peer-alias").unwrap();
        let slot = core.slot(file).unwrap();
        slot.lock().unwrap().as_mut().unwrap().intent.event_path = "dir/a".into();
        assert_eq!(
            core.checkpoint_comparison(&set).unwrap().0.blocked,
            [("dir/a".into(), Blocked::Pending)]
        );
        slot.lock().unwrap().as_mut().unwrap().intent.event_path = "peer-alias".into();
        core.release(writer).unwrap();
    }

    #[test]
    fn explorer_checkpoint_preview_reports_an_open_file_beside_ready_files() {
        use crate::drive_history::checkpoint::Blocked;
        let root = tempfile::tempdir().unwrap();
        let (core, set) = fixture(root.path());
        let handle = core.open("dir/b", Access::Read, false, false).unwrap();
        let (report, _) = core.checkpoint_comparison(&set).unwrap();
        assert_eq!(report.plan.rows.len(), 2);
        assert_eq!(report.blocked, [("dir/b".into(), Blocked::Open)]);
        core.release(handle).unwrap();
        assert!(core
            .checkpoint_comparison(&set)
            .unwrap()
            .0
            .blocked
            .is_empty());
    }

    #[test]
    fn folder_checkpoint_reconciles_an_uncertain_journal_before_later_writes() {
        for (point, expected) in [
            ("namespace.journal_torn", 0),
            ("namespace.after_journal_append", 2),
        ] {
            let root = tempfile::tempdir().unwrap();
            let (core, set) = fixture(root.path());
            // Create a full checkpoint so the following delta fits a fresh journal.
            core.drive.state.lock().unwrap().save(root.path()).unwrap();
            let (plan, payloads) = core.checkpoint_plan(&set).unwrap();
            let stop = AtomicBool::new(false);
            let images = staged(&core, &plan, &payloads, &stop);
            crate::mount::crash::arm(point);
            let result = core.checkpoint_apply(&plan, &payloads, images, &stop);
            assert!(
                crate::mount::crash::disarm().is_none(),
                "failure point not reached: {point}"
            );
            assert!(result.unwrap_err().to_string().contains("uncertain"));
            assert_eq!(core.drive.state.lock().unwrap().pending.len(), expected);
            core.drive.create_directory("unrelated").unwrap();
            let reopened = Namespace::load_existing(root.path()).unwrap();
            assert_eq!(reopened.pending.len(), expected);
            assert!(reopened.directories.contains("unrelated"));
        }
    }
}
