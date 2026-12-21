//! File and directory renames inside the virtual namespace.

use super::*;
use crate::mount::shared_model::{overlaps, MoveTag, MAX_MOVE_MEMBERS};

impl VirtualDrive {
    /// Explicit per-pool rollout gate. Older readers reject v4 events.
    pub(in crate::mount) fn move_lineage_enabled(&self) -> bool {
        !self.pool_sync_roots.is_empty()
            && std::env::var("RPOOL_MOVE_LINEAGE_POOL").ok().as_deref() == Some(self.pool.as_str())
    }

    /// MOVE expresses an explicit namespace operation, unlike an unconditioned PUT.
    /// A missing destination must descend from its current deletion, not an old editor base.
    pub(in crate::mount) fn move_destination(&self, path: &str) -> Result<Intent> {
        let visible = self.visible_revision(path)?;
        if !self.pool_sync_roots.is_empty() {
            let ancestry = {
                let state = self.state.lock().unwrap();
                Self::selected_ancestry(&state, path, visible.as_ref())?
            };
            return self.begin_based(path, visible.as_ref(), &ancestry);
        }
        let mut intent = self.begin_observed(path, visible.as_ref())?;
        let state = self.state.lock().unwrap();
        if let Some(previous) = state.pending.iter().rev().find(|i| i.path == path) {
            intent.depends_on = Some(previous.id.clone());
            intent.event_path = previous.event_path.clone();
            intent.parents.clear();
        } else if let Some(Revision::Cloud { id, .. }) = visible {
            intent.parents = vec![id.clone()];
            intent.event_path = state
                .events
                .get(&id)
                .context("move destination revision missing")?
                .path
                .clone();
        } else {
            intent.parents = state.heads_at(path)?;
            intent.event_path = path.into();
        }
        Ok(intent)
    }
    /// Copies a revision's bytes into a new spool image `target` (local images
    /// by file copy, cloud ones through the shard cache), under the spool budget.
    pub(super) fn copy_revision_to_spool(&self, revision: &Revision, target: &Path) -> Result<()> {
        #[cfg(test)]
        super::move_image::hooks::copied();
        if let Revision::Local { path, .. } = revision {
            return self.copy_to_spool(path, target);
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?;
        let mut offset = 0;
        while offset < revision.size() {
            let bytes = self.read(revision, offset, 1024 * 1024)?;
            if bytes.is_empty() {
                bail!("short cloud read during MOVE");
            }
            self.write_spool_bytes(&mut output, &bytes)?;
            offset += bytes.len() as u64;
        }
        output.sync_all()?;
        Ok(())
    }
    /// [`Self::rename_file_staged`] without pre-staged images.
    pub(crate) fn rename_file(&self, from: &str, to: &str) -> Result<()> {
        self.rename_file_staged(from, to, &mut StagedMoves::default())
    }
    /// Rename a file. A sealed local image moves by link (see `move_image`),
    /// taken from `staged` when [`Self::stage_move`] prepared it.
    pub(crate) fn rename_file_staged(
        &self,
        from: &str,
        to: &str,
        staged: &mut StagedMoves,
    ) -> Result<()> {
        self.rename_file_checked(from, to, staged, None).map(|_| ())
    }

    /// A native writer may have been projected to a conflict path by sealing.
    /// Never move the unrelated file now displayed in its former slot.
    pub(in crate::mount) fn rename_file_checked(
        &self,
        from: &str,
        to: &str,
        staged: &mut StagedMoves,
        sealed_source: Option<&str>,
    ) -> Result<Option<Revision>> {
        self.rename_file_staged_mode(from, to, staged, self.move_lineage_enabled(), sealed_source)
    }

    fn rename_file_staged_mode(
        &self,
        from: &str,
        to: &str,
        staged: &mut StagedMoves,
        lineage: bool,
        sealed_source: Option<&str>,
    ) -> Result<Option<Revision>> {
        valid_path(from)?;
        valid_path(to)?;
        if from == to {
            return Ok(None);
        }
        let revision = self.visible_revision(from)?;
        if let Some(id) = sealed_source {
            self.require_move_source(revision.as_ref(), id)?;
        }
        let revision = revision.context("rename source missing")?;
        let mut destination = self.move_destination(to)?;
        let deletion = self.deletion_for(from, &revision)?;
        // A cloud revision moves as metadata only: the new path references the
        // same archive. Pending deletions at the destination (a file deleted
        // there and not yet synced) are committed first, since they upload
        // nothing. Only a pending write at the destination, which this move
        // replaces, must upload first; the move then queues behind it as a
        // local copy instead of failing.
        if let Revision::Cloud { content, .. } = &revision {
            let mut s = self.state.lock().unwrap();
            let mut next = s.clone();
            let ready = next.settle_move_destination(&destination)?;
            if ready {
                let tag = if lineage && move_member(&s, from, &destination, &deletion)? {
                    Some(move_tag(random_id()?, 1, &destination, &deletion))
                } else {
                    None
                };
                // A v4-tagged move is never also recorded as an ordinary one.
                let plain = tag.is_none()
                    && PlainMoves::index(&s)?
                        .is_some_and(|index| index.clean(from, &destination, &deletion));
                let id = next.commit_tagged(&destination, Some(content.clone()), tag.clone())?;
                let departure = next.commit_tagged(&deletion, None, tag)?;
                if plain {
                    let edge = crate::mount::file_moves::Edge {
                        source: deletion.parents[0].clone(),
                        departure,
                        arrival: id.clone(),
                    };
                    crate::mount::file_moves::record(&mut next, vec![edge])?;
                }
                super::preserve_parent_directories(&mut next, from)?;
                crate::mount::crash::point("rename.before_namespace_save")?;
                next.save(&self.root)?;
                *s = next;
                let mut pins = self.pins.lock().unwrap();
                pins.remove(from);
                let moved = Revision::Cloud {
                    id,
                    content: content.clone(),
                };
                pins.insert(to.into(), moved.clone());
                drop(pins);
                drop(s);
                // Committed but unpublished: publish without waiting.
                self.upload.notify();
                return Ok(Some(moved));
            }
        }
        // A sealed local image is immutable and its seal recorded its hash:
        // link it instead of copying and hashing it again.
        if !self.move_image(&revision, &mut destination, staged)? {
            let output = self.spool_path(&destination);
            self.copy_revision_to_spool(&revision, &output)?;
            destination = self.prepare_seal(destination)?;
        }
        let size = destination.size;
        let mut s = self.state.lock().unwrap();
        let mut next = s.clone();
        next.pending.push(destination.clone());
        next.pending.push(deletion);
        super::preserve_parent_directories(&mut next, from)?;
        crate::mount::crash::point("rename.before_namespace_save")?;
        next.save(&self.root)?;
        *s = next;
        let mut pins = self.pins.lock().unwrap();
        pins.remove(from);
        let moved = Revision::Local {
            id: destination.id.clone(),
            path: self.spool_path(&destination),
            size,
            _lease: self.local_lease(&destination.id),
        };
        pins.insert(to.into(), moved.clone());
        drop(pins);
        drop(s);
        self.upload.notify();
        Ok(Some(moved))
    }
    fn require_move_source(&self, revision: Option<&Revision>, intent: &str) -> Result<()> {
        let same = if let Some(revision) = revision {
            if revision.id() == intent {
                true
            } else {
                self.state
                    .lock()
                    .unwrap()
                    .committed_intents
                    .get(intent)
                    .is_some_and(|id| id == revision.id())
            }
        } else {
            false
        };
        if !same {
            return Err(anyhow!(crate::mount::fs_core::FsError::Stale));
        }
        Ok(())
    }

    /// [`Self::rename_directory_staged`] without pre-staged images.
    pub(crate) fn rename_directory(&self, from: &str, to: &str) -> Result<()> {
        self.rename_directory_staged(from, to, &mut StagedMoves::default())
    }
    /// Rename a directory; local files move as in [`Self::rename_file_staged`].
    pub(crate) fn rename_directory_staged(
        &self,
        from: &str,
        to: &str,
        staged: &mut StagedMoves,
    ) -> Result<()> {
        self.rename_directory_checked(from, to, staged, &BTreeMap::new())
    }

    pub(in crate::mount) fn rename_directory_checked(
        &self,
        from: &str,
        to: &str,
        staged: &mut StagedMoves,
        sealed_sources: &BTreeMap<String, String>,
    ) -> Result<()> {
        valid_path(from)?;
        valid_path(to)?;
        if from == to {
            return Ok(());
        }
        let folded_from = from.to_lowercase();
        let folded_to = to.to_lowercase();
        if folded_to.starts_with(&format!("{folded_from}/"))
            || folded_from.starts_with(&format!("{folded_to}/"))
        {
            bail!("overlapping directory move");
        }
        // Acquire leases and the mutation token together. Work on a private
        // snapshot: a pull can change the namespace even under the core's
        // exclusive path lock. The local-only fixture seeds bases as it goes.
        let (view, base) = {
            let (state, projection, pending) = self.locked_visible()?;
            let view = self.full_view(&pending, &projection)?;
            let base = (state.version == 6 && !self.pool_sync_roots.is_empty())
                .then(|| (state.revision(), state.clone()));
            (view, base)
        };
        for (path, intent) in sealed_sources {
            self.require_move_source(view.get(path), intent)?;
        }
        let prefix = format!("{from}/");
        if view
            .keys()
            .any(|p| !p.starts_with(&prefix) && overlaps(p, to))
        {
            bail!("directory move destination exists");
        }
        let quiet = base
            .as_ref()
            .map(|(_, s)| s)
            .filter(|s| s.pending.is_empty());
        if let Some((_, state)) = &base {
            let target_prefix = format!("{folded_to}/");
            // record_deletion keeps an empty parent for a pending unlink.
            // Reuse only that exact root when its pending path corresponds
            // to a moving file. Descendants and other spellings still block.
            let retained_parent = state.pending.iter().any(|intent| {
                intent.spool.is_none()
                    && intent.path.strip_prefix(to).is_some_and(|suffix| {
                        suffix.starts_with('/') && view.contains_key(&format!("{from}{suffix}"))
                    })
            });
            if folded_from != folded_to
                && state
                    .directories
                    .iter()
                    .map(String::as_str)
                    .chain(super::super::folders::live_paths(&state.folder_records))
                    .any(|p| {
                        let folded = p.to_lowercase();
                        (folded == folded_to && !(retained_parent && p == to))
                            || folded.starts_with(&target_prefix)
                    })
            {
                bail!("directory move destination exists");
            }
        }
        let mut changes = vec![];
        for (name, revision) in view.iter().filter(|(name, _)| name.starts_with(&prefix)) {
            let target = format!("{to}/{}", &name[prefix.len()..]);
            // This slot is absent, and with no pending intents its only
            // permissible ancestry is its exact tombstone heads. No spool,
            // payload, per-file lock or editor baseline is needed.
            if let (Some(snapshot), Revision::Cloud { id, content }) = (quiet, revision) {
                let mut destination = Self::draft_intent(&target)?;
                destination.parents = snapshot.heads_at(&target)?;
                anyhow::ensure!(
                    destination
                        .parents
                        .iter()
                        .all(|p| snapshot.events[p].content.is_none()),
                    "directory move destination has a hidden revision"
                );
                let mut deletion = Self::draft_intent(name)?;
                deletion.event_path = snapshot
                    .events
                    .get(id)
                    .context("missing move source")?
                    .path
                    .clone();
                deletion.parents.push(id.clone());
                changes.push((name.clone(), destination, deletion, Some(content.clone())));
                continue;
            }
            let mut destination = self.move_destination(&target)?;
            let deletion = self.deletion_for(name, revision)?;
            let inline = matches!(revision, Revision::Cloud { .. })
                && self
                    .state
                    .lock()
                    .unwrap()
                    .move_deletions(&destination)?
                    .is_some();
            let content = match revision {
                Revision::Cloud { content, .. } if inline => Some(content.clone()),
                revision => {
                    if !self.move_image(revision, &mut destination, staged)? {
                        self.copy_revision_to_spool(revision, &self.spool_path(&destination))?;
                        destination = self.prepare_seal(destination)?;
                    }
                    None
                }
            };
            changes.push((name.clone(), destination, deletion, content));
        }
        let no_pending = quiet.is_some();
        let (stamp, mut next) = match base {
            Some(base) => base,
            None => {
                let state = self.state.lock().unwrap();
                (state.revision(), state.clone())
            }
        };
        let grouping = if self.move_lineage_enabled()
            && !changes.is_empty()
            && changes.len() <= MAX_MOVE_MEMBERS as usize
            && changes.iter().all(|(_, _, _, content)| content.is_some())
        {
            let mut eligible = true;
            for (name, destination, deletion, _) in &changes {
                // The root check above already ruled out every other file
                // under/above the target, including case variants. A quiet
                // move uses only the exact revisions of this snapshot.
                eligible &= if no_pending && folded_from != folded_to {
                    deletion.event_path == *name && deletion.parents.len() == 1
                } else {
                    move_member(&next, name, destination, deletion)?
                };
                if !eligible {
                    break;
                }
            }
            if eligible {
                Some((random_id()?, changes.len() as u32))
            } else {
                None
            }
        } else {
            None
        };
        // Untagged clean full-content members, judged once against the
        // pre-move snapshot: no per-member projection or full scan.
        let plain: Vec<bool> = match PlainMoves::index(&next)? {
            Some(index) if grouping.is_none() => changes
                .iter()
                .map(|(name, destination, deletion, content)| {
                    content.is_some() && index.clean(name, destination, deletion)
                })
                .collect(),
            _ => vec![false; changes.len()],
        };
        let mut edges = Vec::new();
        // The projected directory list can hide a live record behind a file
        // or another spelling. Move those known heads too, or moving the
        // file away can reveal the old tree again. Match whole components:
        // a case-equivalent component can have a different UTF-8 length.
        let source: Vec<_> = from.split('/').map(str::to_lowercase).collect();
        let directories: BTreeMap<_, _> = next
            .directories
            .iter()
            .map(String::as_str)
            .chain(super::super::folders::live_paths(&next.folder_records))
            .filter_map(|directory| {
                let mut components = directory.splitn(source.len() + 1, '/');
                if !source.iter().all(|folded| {
                    components
                        .next()
                        .is_some_and(|p| p.to_lowercase() == *folded)
                }) {
                    return None;
                }
                let target = components
                    .next()
                    .map_or_else(|| to.to_owned(), |tail| format!("{to}/{tail}"));
                Some((directory.to_owned(), target))
            })
            .collect();
        anyhow::ensure!(
            !directories.is_empty() || !changes.is_empty(),
            "directory move source missing"
        );
        let mut new_pins = vec![];
        for ((name, destination, deletion, content), plain) in changes.into_iter().zip(plain) {
            let ready = next.stage_move_deletions(&destination)?;
            let revision = if let Some(content) = content {
                anyhow::ensure!(ready, "prepared move destination is no longer ready");
                let tag = grouping
                    .as_ref()
                    .map(|(op, count)| move_tag(op.clone(), *count, &destination, &deletion));
                let id = next.stage_move_event(&destination, Some(content.clone()), tag.clone())?;
                // Commit deletion only if its dependency is already committed.
                if deletion.depends_on.is_some() {
                    next.pending.push(deletion);
                } else {
                    let departure = next.stage_move_event(&deletion, None, tag)?;
                    if plain {
                        edges.push(crate::mount::file_moves::Edge {
                            source: deletion.parents[0].clone(),
                            departure,
                            arrival: id.clone(),
                        });
                    }
                }
                Revision::Cloud { id, content }
            } else {
                next.pending.push(destination.clone());
                next.pending.push(deletion);
                Revision::Local {
                    id: destination.id.clone(),
                    path: self.spool_path(&destination),
                    size: destination.size,
                    _lease: self.local_lease(&destination.id),
                }
            };
            new_pins.push((name, destination.path, revision));
        }
        next.relocate_folders(&directories)?;
        super::preserve_parent_directories(&mut next, from)?;
        // One record per operation, inside the same private candidate.
        if !edges.is_empty() {
            crate::mount::file_moves::record(&mut next, edges)?;
        }
        next.full_projection()?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        if state.revision() != stamp {
            return Err(anyhow!(crate::mount::fs_core::FsError::Stale));
        }
        crate::mount::crash::point("rename.before_namespace_save")?;
        if let Err(error) = next.save(&self.root) {
            state.fence_checkpoint_writes();
            return Err(error.context(
                "directory move result is uncertain; reopen and inspect before retrying",
            ));
        }
        *state = next;
        let mut pins = self.pins.lock().unwrap();
        for (old, new, revision) in new_pins {
            pins.remove(&old);
            pins.insert(new, revision);
        }
        drop(pins);
        drop(state);
        self.publish.notify();
        self.upload.notify();
        Ok(())
    }
}

fn move_tag(operation: String, members: u32, destination: &Intent, deletion: &Intent) -> MoveTag {
    MoveTag {
        operation,
        members,
        source: deletion.parents[0].clone(),
        from: deletion.event_path.clone(),
        to: destination.event_path.clone(),
    }
}

/// A tagged move needs a quiet exact source and a locally free destination.
fn move_member(
    state: &Namespace,
    from: &str,
    destination: &Intent,
    deletion: &Intent,
) -> Result<bool> {
    let [prior] = deletion.parents.as_slice() else {
        return Ok(false);
    };
    if state.version != 6
        || deletion.depends_on.is_some()
        || destination.depends_on.is_some()
        || deletion.event_path != from
        || destination.event_path != destination.path
        || state.pending.iter().any(|i| {
            overlaps(&i.path, from)
                || overlaps(&i.path, &destination.path)
                || overlaps(&i.event_path, from)
                || overlaps(&i.event_path, &destination.path)
        })
    {
        return Ok(false);
    }
    let view = state.projected()?;
    Ok(view
        .get(from)
        .is_some_and(|rev| &rev.event_id == prior && rev.event.path == from)
        && !view
            .keys()
            .any(|p| p != from && overlaps(p, &destination.path)))
}

/// One pre-move v6 snapshot indexed once per operation, to recognise
/// ordinary (untagged) moves that may be recorded. Names are lower-cased as
/// in `overlaps`; each map counts spellings.
struct PlainMoves<'a> {
    state: &'a Namespace,
    view: crate::mount::namespace::Projected,
    /// Visible files.
    visible: BTreeMap<String, usize>,
    /// Pending intent paths, displayed pending names and conflict names.
    blocked: BTreeMap<String, usize>,
}

impl<'a> PlainMoves<'a> {
    /// `None` for anything but a v6 namespace (no local-only v3 records).
    fn index(state: &'a Namespace) -> Result<Option<Self>> {
        if state.version != 6 {
            return Ok(None);
        }
        let projection = state.full_projection()?;
        let mut visible = BTreeMap::<String, usize>::new();
        for path in projection.files.keys() {
            *visible.entry(path.to_lowercase()).or_default() += 1;
        }
        let mut blocked = BTreeMap::<String, usize>::new();
        let mut block = |path: &str| *blocked.entry(path.to_lowercase()).or_default() += 1;
        for intent in &state.pending {
            block(intent.path.as_str());
            block(intent.event_path.as_str());
        }
        if !state.pending.is_empty() {
            for path in state.display_pending(&projection.files)?.keys() {
                block(path.as_str());
            }
        }
        for conflict in &projection.conflicts {
            block(conflict.path.as_str());
            for path in &conflict.originals {
                block(path.as_str());
            }
            for path in conflict.branches.iter().filter_map(|b| b.file.as_deref()) {
                block(path);
            }
        }
        Ok(Some(Self {
            state,
            view: projection.files.clone(),
            visible,
            blocked,
        }))
    }

    /// The exact displayed source revision with full content moves to a
    /// destination with no live, pending, conflicting or other-spelling
    /// occupant. Anything else (inferred identity, dependency chains, a
    /// copy over a live head) is not an ordinary move edge.
    fn clean(&self, from: &str, destination: &Intent, deletion: &Intent) -> bool {
        let [prior] = deletion.parents.as_slice() else {
            return false;
        };
        if deletion.depends_on.is_some()
            || destination.depends_on.is_some()
            || deletion.spool.is_some()
            || deletion.path != from
            || deletion.event_path != from
            || destination.event_path != destination.path
            || destination.parents.iter().any(|id| {
                self.state
                    .events
                    .get(id)
                    .is_none_or(|e| e.content.is_some())
            })
        {
            return false;
        }
        let exact = self.view.get(from).is_some_and(|rev| {
            &rev.event_id == prior && rev.event.path == from && rev.event.content.is_some()
        });
        // A case-only rename overlaps only its own source.
        let own = usize::from(overlaps(from, &destination.path));
        let to = destination.path.to_lowercase();
        exact
            && overlapping(&self.visible, &to, own) == own
            && overlapping(&self.blocked, &from.to_lowercase(), 0) == 0
            && overlapping(&self.blocked, &to, 0) == 0
    }
}

/// Spellings in `names` equal to, below or above the lower-cased `folded`;
/// counting stops once it exceeds `limit`.
fn overlapping(names: &BTreeMap<String, usize>, folded: &str, limit: usize) -> usize {
    let mut found = names.get(folded).copied().unwrap_or(0);
    for (at, _) in folded.match_indices('/') {
        found += names.get(&folded[..at]).copied().unwrap_or(0);
    }
    let below = format!("{folded}/");
    for (name, count) in names.range(below.clone()..) {
        if found > limit || !name.starts_with(&below) {
            break;
        }
        found += count;
    }
    found
}

#[cfg(test)]
mod lineage_tests {
    use super::*;
    use crate::mount::{history_bridge::testing::v6_drive, virtual_tests::content};

    #[test]
    fn peer_move_writer_commits_only_complete_explicit_pairs_and_defaults_to_legacy() {
        for lineage in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let file = Event {
                version: 1,
                worker: "peer".into(),
                device: "peer-device".into(),
                path: "before".into(),
                parents: vec![],
                content: Some(content(b"bytes")),
                moved: None,
            };
            let source = file.id().unwrap();
            let drive = v6_drive(root.path(), BTreeMap::from([(source.clone(), file)]));
            crate::mount::crash::arm("rename.before_namespace_save");
            assert!(drive
                .rename_file_staged_mode(
                    "before",
                    "after",
                    &mut StagedMoves::default(),
                    lineage,
                    None
                )
                .is_err());
            assert!(crate::mount::crash::disarm().is_none());
            assert_eq!(
                Namespace::load_existing(root.path()).unwrap().events.len(),
                1
            );
            drive
                .rename_file_staged_mode(
                    "before",
                    "after",
                    &mut StagedMoves::default(),
                    lineage,
                    None,
                )
                .unwrap();
            let state = Namespace::load_existing(root.path()).unwrap();
            assert_eq!(state.events.len(), 3);
            let moves = crate::mount::move_lineage::complete(&state.events).unwrap();
            assert_eq!(moves.len(), usize::from(lineage));
            if let Some(record) = moves.first() {
                assert_eq!(record.tag.source, source);
            }
            let visible = state.projected().unwrap();
            assert!(visible.contains_key("after") && !visible.contains_key("before"));
        }
    }
}
