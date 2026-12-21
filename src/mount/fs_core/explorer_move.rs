//! A no-replace Explorer move from a confirmed mounted namespace snapshot.
use super::core::lock;
use super::FsCore;
use crate::mount::folders;
use crate::mount::namespace::{random_id, valid_path, Namespace};
use crate::mount::shared_model::{Content, MoveTag, MAX_MOVE_MEMBERS};
use crate::mount::virtual_drive::VirtualDrive;
use crate::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

fn below(path: &str, parent: &str) -> bool {
    path.strip_prefix(parent)
        .is_some_and(|suffix| suffix.starts_with('/'))
}

fn within(path: &str, root: &str) -> bool {
    path == root || below(path, root)
}

fn overlaps(a: &str, b: &str) -> bool {
    let a = a.to_lowercase();
    let b = b.to_lowercase();
    within(&a, &b) || below(&b, &a)
}

pub(super) fn visible_files(state: &Namespace) -> Result<BTreeMap<String, String>> {
    let projected = state.projected()?;
    let mut files: BTreeMap<_, _> = projected
        .iter()
        .filter(|(_, revision)| revision.event.content.is_some())
        .map(|(path, revision)| (path.clone(), revision.event_id.clone()))
        .collect();
    for (path, index) in state.display_pending(&projected)? {
        let intent = &state.pending[index];
        if intent.spool.is_some() {
            files.insert(path, intent.id.clone());
        } else {
            files.remove(&path);
        }
    }
    Ok(files)
}

fn visible_dirs(state: &Namespace, files: &BTreeMap<String, String>) -> BTreeSet<String> {
    let mut dirs: BTreeSet<_> = state.directories.iter().cloned().collect();
    for path in state.directories.iter().chain(files.keys()) {
        dirs.extend(path.match_indices('/').map(|(i, _)| path[..i].to_owned()));
    }
    dirs
}

struct MovePlan {
    files: Vec<(String, String, Content)>,
    dirs: BTreeSet<String>,
    directory: bool,
}

impl MovePlan {
    fn inspect(state: &Namespace, from: &str, to: &str) -> Result<Self> {
        valid_path(from)?;
        valid_path(to)?;
        let from_folded = from.to_lowercase();
        let to_folded = to.to_lowercase();
        anyhow::ensure!(
            from != to && !below(&from_folded, &to_folded) && !below(&to_folded, &from_folded),
            "move paths must be different and cannot contain each other"
        );
        let projection = state.full_projection()?;
        let affects = |p: &str| overlaps(p, from) || overlaps(p, to);
        anyhow::ensure!(
            state
                .pending
                .iter()
                .all(|i| !affects(&i.path) && !affects(&i.event_path)),
            "wait for pending changes at the source or destination"
        );
        anyhow::ensure!(
            projection.conflicts.iter().all(|c| !affects(&c.path)),
            "resolve the source or destination conflict before moving"
        );
        anyhow::ensure!(
            state
                .display_pending(&projection.files)?
                .keys()
                .all(|path| !affects(path)),
            "a pending file or deletion already uses the source or destination name"
        );
        let effective = crate::mount::move_lineage::effective(&state.events)?;
        anyhow::ensure!(
            state.events.iter().all(|(id, e)| effective.contains_key(id)
                || e.moved
                    .as_ref()
                    .is_none_or(|m| !affects(&m.from) && !affects(&m.to))),
            "wait for the incomplete peer move to finish"
        );
        let mut files = Vec::new();
        for (path, rev) in projection.files.iter() {
            if within(path, from) {
                let content = rev
                    .event
                    .content
                    .clone()
                    .context("move source is not a file")?;
                anyhow::ensure!(
                    rev.event.path == *path
                        && (state.version != 6 || state.published.contains(&rev.event_id)),
                    "wait until all source files are published at their original paths"
                );
                files.push((path.clone(), rev.event_id.clone(), content));
            } else {
                anyhow::ensure!(
                    !overlaps(path, to) && !overlaps(&rev.event.path, to),
                    "the destination is already occupied; nothing changed"
                );
            }
        }
        let live_dirs: BTreeSet<_> = folders::live_paths(&state.folder_records).collect();
        let mut dirs = BTreeSet::new();
        for dir in state
            .directories
            .iter()
            .map(String::as_str)
            .chain(live_dirs.iter().copied())
        {
            if within(dir, from) {
                anyhow::ensure!(
                    state.directories.contains(dir),
                    "source has a hidden folder; nothing changed"
                );
                dirs.insert(dir.to_owned());
                continue;
            }
            let folded = dir.to_lowercase();
            anyhow::ensure!(
                !within(&folded, &to_folded) && (!below(&to_folded, &folded) || below(to, dir)),
                "the destination folder is already occupied or has a different spelling"
            );
            anyhow::ensure!(
                !within(&folded, &from_folded),
                "source has an ambiguous folder spelling"
            );
        }
        let parent = to.rsplit_once('/').map(|(parent, _)| parent).unwrap_or("");
        anyhow::ensure!(
            parent.is_empty()
                || state.directories.contains(parent)
                || projection.files.keys().any(|name| below(name, parent)),
            "the exact destination folder no longer exists"
        );
        let directory = !projection.files.contains_key(from);
        anyhow::ensure!(
            !files.is_empty() || !dirs.is_empty(),
            "the selected source no longer exists"
        );
        anyhow::ensure!(
            files.len() <= MAX_MOVE_MEMBERS as usize && dirs.len() <= MAX_MOVE_MEMBERS as usize,
            "too many entries in one Explorer move"
        );
        Ok(Self {
            files,
            dirs,
            directory,
        })
    }

    fn apply(self, state: &mut Namespace, from: &str, to: &str, grouped: bool) -> Result<bool> {
        let mut expected_files = visible_files(state)?;
        let expected_dirs: BTreeSet<_> = visible_dirs(state, &expected_files)
            .into_iter()
            .map(|path| {
                if within(&path, from) {
                    format!("{to}{}", &path[from.len()..])
                } else {
                    path
                }
            })
            .collect();
        let members = self.files.len() as u32;
        let operation = if grouped && members != 0 {
            Some(random_id()?)
        } else {
            None
        };
        // An untagged v6 move is recorded as ordinary move edges: each source
        // was checked above as an exact, published, displayed revision moving
        // to a tombstone-only destination. Never with a v4 tag or in v3.
        let plain = operation.is_none() && state.version == 6;
        let mut edges = Vec::new();
        // Read ancestry only from the pre-move state. Never project an
        // incomplete group just to prepare the next destination.
        let prior = state.clone();
        for (path, source, content) in self.files {
            let target = format!("{to}{}", &path[from.len()..]);
            let mut destination = VirtualDrive::draft_intent(&target)?;
            destination.parents = prior.heads_at(&target)?;
            anyhow::ensure!(
                destination
                    .parents
                    .iter()
                    .all(|id| state.events[id].content.is_none()),
                "the destination is already occupied; nothing changed"
            );
            let mut departure = VirtualDrive::draft_intent(&path)?;
            departure.parents = vec![source.clone()];
            anyhow::ensure!(
                expected_files.remove(&path).as_deref() == Some(source.as_str()),
                "the source no longer projects to its exact path"
            );
            let exact = plain.then(|| source.clone());
            let tag = operation.as_ref().map(|op| MoveTag {
                operation: op.clone(),
                members,
                source,
                from: path,
                to: target.clone(),
            });
            // Departures first also permit a case-only rename in legacy local namespaces.
            let departed = state.stage_move_event(&departure, None, tag.clone())?;
            let id = state.stage_move_event(&destination, Some(content), tag)?;
            if let Some(source) = exact {
                edges.push(crate::mount::file_moves::Edge {
                    source,
                    departure: departed,
                    arrival: id.clone(),
                });
            }
            anyhow::ensure!(
                expected_files.insert(target, id).is_none(),
                "a destination entry already exists"
            );
        }
        let relocated = self
            .dirs
            .into_iter()
            .map(|dir| {
                let target = format!("{to}{}", &dir[from.len()..]);
                (dir, target)
            })
            .collect();
        state.relocate_folders(&relocated)?;
        crate::mount::virtual_drive::preserve_parent_directories(state, from)?;
        state
            .bases
            .retain(|path, _| !within(path, from) && !within(path, to));
        let actual_files = visible_files(state)?;
        anyhow::ensure!(
            actual_files == expected_files && visible_dirs(state, &actual_files) == expected_dirs,
            "the move would change another entry's displayed path; nothing changed"
        );
        // One record per operation, in the same private candidate as the move.
        if !edges.is_empty() {
            crate::mount::file_moves::record(state, edges)?;
        }
        Ok(self.directory)
    }
}

impl FsCore {
    pub(crate) fn explorer_move(
        &self,
        generation: u64,
        from: &str,
        to: &str,
        stopped: &AtomicBool,
    ) -> Result<()> {
        let _native = self.native_identity_guard();
        let _core = self.exclusive().map_err(|e| anyhow!("{e}"))?;
        anyhow::ensure!(
            !self.native_move_busy(from, to),
            "close open entries at the source or destination before moving"
        );
        let affects = |p: &str| overlaps(p, from) || overlaps(p, to);
        let writes = self.unsealed_write_paths().map_err(|e| anyhow!("{e}"))?;
        anyhow::ensure!(
            writes.iter().all(|p| !affects(p)),
            "close files being written before moving"
        );
        {
            let handles = lock(&self.handles).map_err(|e| anyhow!("{e}"))?;
            let ids = lock(&self.ids).map_err(|e| anyhow!("{e}"))?;
            anyhow::ensure!(
                handles
                    .files()
                    .filter_map(|id| ids.path(id))
                    .all(|p| !affects(&p)),
                "close open files at the source or destination before moving"
            );
        }
        let state = self
            .drive
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        anyhow::ensure!(
            state.generation == generation,
            "the drive changed; refresh and review the move again"
        );
        let stamp = state.revision();
        let mut next = state.clone();
        drop(state);
        let plan = MovePlan::inspect(&next, from, to)?;
        let grouped = next.version == 6 && self.drive.move_lineage_enabled();
        let directory = plan.apply(&mut next, from, to, grouped)?;
        let mut state = self
            .drive
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        anyhow::ensure!(
            state.revision() == stamp && state.generation == generation,
            "the drive changed; refresh and review the move again"
        );
        anyhow::ensure!(
            !stopped.load(Ordering::Acquire),
            "the drive is stopping; nothing changed"
        );
        if let Err(error) = next.save(&self.drive.root) {
            state.fence_checkpoint_writes();
            stopped.store(true, Ordering::Release);
            return Err(error
                .context("move result is uncertain; reopen and check the drive before retrying"));
        }
        *state = next;
        self.drive
            .pins
            .lock()
            .unwrap()
            .retain(|p, _| !within(p, from) && !within(p, to));
        {
            let ids = self.ids.lock().unwrap_or_else(|p| p.into_inner());
            self.observed
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|id, _| ids.path(*id).is_none_or(|p| !affects(&p)));
        }
        self.finish_path_move(from, to, directory, true);
        drop(state);
        self.drive.publish.notify();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::fs_core::Access;
    use crate::mount::shared_model::Event;
    use crate::mount::virtual_drive::fixture;
    use crate::mount::virtual_tests::content;

    fn published(core: &FsCore, path: &str, bytes: &[u8], parents: Vec<String>) -> String {
        let e = Event {
            moved: None,
            version: 1,
            worker: "peer".into(),
            device: "peer".into(),
            path: path.into(),
            parents,
            content: Some(content(bytes)),
        };
        let id = e.id().unwrap();
        let mut state = core.drive.state.lock().unwrap();
        state.events.insert(id.clone(), e);
        state.published.insert(id.clone());
        state.save(&core.drive.root).unwrap();
        id
    }

    fn generation(core: &FsCore) -> u64 {
        core.drive.state.lock().unwrap().generation
    }

    fn peer(root: &Path) -> FsCore {
        let mut drive = fixture(root);
        drive.state.lock().unwrap().version = 6;
        drive.pool_sync_roots = vec!["unused:metadata".into()];
        FsCore::new(Arc::new(drive)).unwrap()
    }

    #[test]
    fn explorer_move_preserves_a_tree_empty_children_and_manifest_bytes_in_one_save() {
        let root = tempfile::tempdir().unwrap();
        let core = peer(root.path());
        published(&core, "src/main", b"manifest content", vec![]);
        core.mkdir("src/empty").unwrap();
        core.mkdir("dest").unwrap();
        let counter = generation(&core);
        let observer = Arc::new(Mutex::new(Vec::new()));
        let observed = observer.clone();
        core.observe_path_moves(move |old, new, external| {
            assert!(external);
            observed
                .lock()
                .unwrap()
                .push((old.to_owned(), new.to_owned()))
        });
        core.explorer_move(counter, "src", "dest/project", &AtomicBool::new(false))
            .unwrap();
        assert_eq!(generation(&core), counter + 1);
        assert_eq!(
            *observer.lock().unwrap(),
            [("src".into(), "dest/project".into())]
        );
        let state = Namespace::load_existing(root.path()).unwrap();
        let view = state.projected().unwrap();
        assert!(!view.contains_key("src/main"));
        assert_eq!(
            view["dest/project/main"]
                .event
                .content
                .as_ref()
                .unwrap()
                .hash,
            content(b"manifest content").hash
        );
        assert!(state.directories.contains("dest/project/empty"));
        assert!(!state.directories.contains("src/empty"));
    }

    #[test]
    fn explorer_move_rejects_pending_alias_replacement_and_displacement() {
        let root = tempfile::tempdir().unwrap();
        let core = peer(root.path());
        let writer = core
            .open(
                "occupied",
                Access::Write {
                    truncate: true,
                    append: false,
                },
                true,
                false,
            )
            .unwrap();
        core.write_at(writer, 0, b"keep pending bytes").unwrap();
        core.release(writer).unwrap();
        published(&core, "occupied/child", b"", vec![]);
        published(&core, "src", b"", vec![]);
        let snapshot = || visible_files(&core.drive.state.lock().unwrap()).unwrap();
        let found = snapshot();
        let pending = core.drive.state.lock().unwrap().pending[0].id.clone();
        let alias = found
            .iter()
            .find(|(_, id)| *id == &pending)
            .unwrap()
            .0
            .clone();
        assert_ne!(alias, "occupied");
        let stopped = AtomicBool::new(false);
        let before = generation(&core);
        assert!(core.explorer_move(before, "src", &alias, &stopped).is_err());
        assert_eq!(generation(&core), before);
        assert_eq!(snapshot(), found);

        // When the first alias is occupied, the acknowledged writer has a
        // different alias. Removing that occupant would silently rename it.
        published(&core, &alias, b"", vec![]);
        let found = snapshot();
        assert_ne!(found[&alias], pending);
        let before = generation(&core);
        assert!(core
            .explorer_move(before, &alias, "free", &stopped)
            .is_err());
        assert_eq!(generation(&core), before);
        assert_eq!(snapshot(), found);
    }

    #[test]
    fn explorer_move_refuses_stale_listings_open_files_and_occupied_or_hidden_names() {
        let root = tempfile::tempdir().unwrap();
        let core = peer(root.path());
        published(&core, "src", b"", vec![]);
        let stale = generation(&core);
        published(&core, "Taken/child", b"peer", vec![]);
        let now = generation(&core);
        let stop = AtomicBool::new(false);
        assert!(core.explorer_move(stale, "src", "free", &stop).is_err());
        assert!(core.explorer_move(now, "src", "taken", &stop).is_err());
        assert!(core.explorer_move(now, "src", "taken/next", &stop).is_err());
        let reader = core.open("src", Access::Read, false, false).unwrap();
        assert!(core.explorer_move(now, "src", "free", &stop).is_err());
        assert!(core.read_at(reader, 0, 1).unwrap().is_empty());
        core.release(reader).unwrap();
        core.mkdir("Case").unwrap();
        assert!(core
            .explorer_move(generation(&core), "src", "case", &stop)
            .is_err());
        assert!(core
            .explorer_move(generation(&core), "src", "empty", &AtomicBool::new(true))
            .is_err());
        let now = generation(&core);
        core.explorer_move(now, "src", "Src", &stop).unwrap();
        assert!(core.lookup("src").is_err());
        assert_eq!(core.lookup("Src").unwrap().size, 0);
    }
}
