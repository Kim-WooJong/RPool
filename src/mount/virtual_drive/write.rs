//! Write intents: begin, seal, delete, directories and import.

use super::*;

#[cfg(test)]
#[path = "write_bench_tests.rs"]
mod bench_tests;
#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;

impl VirtualDrive {
    #[cfg(test)]
    pub(crate) fn begin(&self, path: &str) -> Result<Intent> {
        valid_path(path)?;
        let visible = self.view()?.get(path).cloned();
        self.begin_observed(path, visible.as_ref())
    }
    /// [`Self::begin_intent`] for a write whose editor saw `visible`.
    pub(crate) fn begin_observed(&self, path: &str, visible: Option<&Revision>) -> Result<Intent> {
        // Observing a vacant peer slot is a create, not an edit of a previous
        // occupant. Order it after the deletion (including a move departure),
        // never after an unobserved live head. Preserve older editors' bases.
        if visible.is_none() && !self.pool_sync_roots.is_empty() {
            valid_path(path)?;
            let state = self
                .state
                .lock()
                .map_err(|_| anyhow!("namespace lock poisoned"))?;
            if state.version == 6 {
                let ancestry = Self::selected_ancestry(&state, path, None)?;
                drop(state);
                return self.begin_based(path, None, &ancestry);
            }
        }
        self.begin_intent(path, visible)
    }
    /// Begins a write to `path`: records the edit base (recorded base, the
    /// visible cloud revision, or the path's heads), creates `spool/<id>/` and
    /// returns an unsealed intent. The caller writes the image, then seals it.
    pub(crate) fn begin_intent(&self, path: &str, visible: Option<&Revision>) -> Result<Intent> {
        valid_path(path)?;
        let mut s = self
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        let parents = if let Some(base) = s.bases.get(path) {
            // Beginning another write must not checkpoint the
            // unchanged namespace. Explicit save callers (notably spool cleanup)
            // still rotate the previous generation as before.
            base.clone()
        } else {
            // Publish the first base only after persistence succeeds. Otherwise
            // a failed save would leave an in-memory base that a retry mistakes
            // for durable ancestry.
            let mut next = s.clone();
            let parents = match visible {
                Some(Revision::Cloud { id, .. }) => {
                    let parents = vec![id.clone()];
                    next.bases.insert(path.into(), parents.clone());
                    parents
                }
                _ => next.base(path)?,
            };
            next.save(&self.root)?;
            *s = next;
            parents
        };
        let event_path = parents
            .first()
            .and_then(|id| s.events.get(id))
            .map(|e| e.path.clone())
            .unwrap_or_else(|| path.into());
        // No trusted editor revision arrives with a generic DAV PUT. Never infer
        // a dependency on a newly arrived local/remote write that was not read.
        let depends_on = None;
        if !s.base_is_durable(&self.root, path) {
            // A prior failed read-pin save can leave an existing but unsaved
            // base. Preserve its ancestry and retry persistence transactionally.
            let mut next = s.clone();
            next.save(&self.root)?;
            *s = next;
        }
        // Randomness and spool-directory I/O do not inspect or mutate the
        // namespace. In particular, do not hold its mutex through this I/O.
        drop(s);
        let mut intent = Self::draft_intent(path)?;
        intent.event_path = event_path;
        intent.parents = parents;
        intent.depends_on = depends_on;
        self.create_intent_spool(intent)
    }

    pub(in crate::mount) fn draft_intent(path: &str) -> Result<Intent> {
        valid_path(path)?;
        Ok(Intent {
            id: random_id()?,
            path: path.into(),
            event_path: path.into(),
            parents: Vec::new(),
            spool: None,
            size: 0,
            hash: String::new(),
            depends_on: None,
        })
    }

    pub(in crate::mount) fn create_intent_spool(&self, mut intent: Intent) -> Result<Intent> {
        fs::create_dir(self.root.join("spool").join(&intent.id))?;
        intent.spool = Some(intent.id.clone());
        Ok(intent)
    }
    /// DAV has no editor revision token. Keep compatible observed bases,
    /// but refuse writes under an alias which now names a different file.
    /// A local intent is a dependency only if this DAV session observed it.
    pub(in crate::mount) fn begin_dav(
        &self,
        path: &str,
        visible: Option<&Revision>,
    ) -> Result<Intent> {
        use crate::mount::native_ancestry::Ancestry;
        let mut state = self.state.lock().unwrap();
        if state.version != 6 {
            drop(state);
            return self.begin_observed(path, visible);
        }
        let mut intent = Self::draft_intent(path)?;
        let recorded = state.bases.get(path).cloned();
        if let Some(revision) = visible {
            let expected = match revision {
                Revision::Cloud { id, .. } => state.events.get(id).map(|e| e.path.as_str()),
                Revision::Local { id, .. } => state
                    .pending
                    .iter()
                    .find(|entry| &entry.id == id)
                    .map(|entry| entry.event_path.as_str())
                    .or_else(|| {
                        state
                            .committed_intents
                            .get(id)
                            .and_then(|key| state.events.get(key))
                            .map(|entry| entry.path.as_str())
                    }),
            }
            .context("DAV write target is no longer known")?;
            intent.event_path = expected.into();
            if let Revision::Local { id, .. } = revision {
                // The visible snapshot can still name the local image after
                // its verified commit moved the same path's pin to the event.
                let committed = state.committed_intents.get(id);
                let observed = self
                    .peer_read_pins
                    .lock()
                    .unwrap()
                    .get(path)
                    .is_some_and(|seen| seen == id || committed == Some(seen));
                if observed {
                    if let Some(committed) = committed {
                        intent.parents = vec![committed.clone()];
                    } else {
                        intent.depends_on = Some(id.clone());
                    }
                    drop(state);
                    return self.create_intent_spool(intent);
                }
            }
            intent.parents = if let Some(base) = recorded {
                if !base.is_empty() {
                    anyhow::ensure!(
                        matches!(base.as_slice(), [id] if state.events.get(id).is_some_and(|e| e.path == expected && e.content.is_some()))
                            && Self::revision_continues_in(&state, revision, &Ancestry::Parents(base.clone())),
                        "DAV write target changed; refresh and read the selected file before retrying"
                    );
                }
                base
            } else if let Revision::Cloud { id, .. } = revision {
                let parents = vec![id.clone()];
                let mut next = state.clone();
                next.bases.insert(path.into(), parents.clone());
                next.save(&self.root)?;
                *state = next;
                parents
            } else {
                Vec::new()
            };
        } else {
            anyhow::ensure!(
                recorded.as_ref().is_none_or(|base| base
                    .iter()
                    .all(|id| state.events.get(id).is_some_and(|e| e.path == path))),
                "DAV write target changed; refresh before retrying"
            );
            intent.parents = state.heads_at(path)?;
            intent
                .parents
                .retain(|id| state.events[id].content.is_none());
        }
        drop(state);
        self.create_intent_spool(intent)
    }

    /// The expensive half of a seal: fsync the spool image and hash all of it.
    /// Takes no lock, so callers may run it with no filesystem lock held; the
    /// result is only valid while nothing writes the image (callers check).
    pub(crate) fn hash_spool(&self, intent: &Intent) -> Result<(u64, String)> {
        let path = self.spool_path(intent);
        // Windows cannot flush through a read-only handle (os error 5).
        let file = crate::utils::open_for_sync(&path)
            .with_context(|| format!("seal: open spool {}", path.display()))?;
        crate::mount::crash::point("seal.before_fsync")?;
        file.sync_all()
            .with_context(|| format!("seal: flush spool {}", path.display()))?;
        let size = file.metadata()?.len();
        drop(file);
        #[cfg(test)]
        crate::mount::crash::hash_hook::run();
        let hash = crate::utils::hash_file_range(&path, 0, size)
            .with_context(|| format!("seal: hash spool {}", path.display()))?;
        Ok((size, hash))
    }
    /// Records an intent whose image `hash_spool` flushed and hashed.
    pub(in crate::mount) fn record_intent(&self, intent: &Intent) -> Result<()> {
        let path = self.spool_path(intent);
        durable_json(&path.parent().unwrap().join("intent.json"), intent)
            .context("seal: record intent")?;
        crate::mount::crash::point("seal.after_intent_record")?;
        // durable_json already synced spool/<id> after the atomic rename.
        // Its parent still needs a separate flush for the new directory.
        #[cfg(unix)]
        File::open(self.root.join("spool"))?.sync_all()?;
        Ok(())
    }
    /// Flush, hash and durably record a spool image's intent.
    pub(super) fn prepare_seal(&self, mut intent: Intent) -> Result<Intent> {
        (intent.size, intent.hash) = self.hash_spool(&intent)?;
        self.record_intent(&intent)?;
        Ok(intent)
    }
    /// Hashes the written spool image and seals the intent ([`Self::seal_hashed`]).
    pub(crate) fn seal(&self, mut intent: Intent) -> Result<()> {
        (intent.size, intent.hash) = self.hash_spool(&intent)?;
        self.seal_hashed(intent)
    }
    /// Seal with `intent.size`/`intent.hash` from a `hash_spool` of the
    /// unchanged image: record the intent, then publish it as pending.
    pub(crate) fn seal_hashed(&self, intent: Intent) -> Result<()> {
        crate::monitor::phase::time(&self.reception, crate::monitor::phase::Kind::LocalSeal, || {
            self.acknowledge_hashed(intent)
        })
    }

    /// The observed durable part excludes frontend buffering and hashing.
    fn acknowledge_hashed(&self, intent: Intent) -> Result<()> {
        self.record_intent(&intent)?;
        let mut s = self
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        let mut next = s.clone();
        next.pending.push(intent.clone());
        crate::mount::crash::point("seal.before_namespace_save")?;
        next.save(&self.root).context("seal: save namespace")?;
        crate::mount::crash::point("seal.after_namespace_save")?;
        *s = next;
        self.pins.lock().unwrap().insert(
            intent.path.clone(),
            Revision::Local {
                id: intent.id.clone(),
                path: self.spool_path(&intent),
                size: intent.size,
                _lease: self.local_lease(&intent.id),
            },
        );
        // Acknowledged locally: the uploader starts now, not at the next interval.
        self.upload.notify();
        Ok(())
    }
    /// Deletion intent for `path` at `revision`: depends on a local intent, or
    /// descends from the cloud event (on that event's path).
    pub(in crate::mount) fn deletion_for(&self, path: &str, revision: &Revision) -> Result<Intent> {
        let mut intent = if !self.pool_sync_roots.is_empty() {
            // Native/shared deletion is exact and does not seed a DAV read base.
            Self::draft_intent(path)?
        } else {
            self.begin_observed(path, Some(revision))?
        };
        intent.spool = None;
        match revision {
            Revision::Local { id, .. } => {
                let state = self
                    .state
                    .lock()
                    .map_err(|_| anyhow!("namespace lock poisoned"))?;
                intent.event_path = state
                    .pending
                    .iter()
                    .find(|pending| &pending.id == id)
                    .map(|pending| pending.event_path.clone())
                    .or_else(|| {
                        state
                            .committed_intents
                            .get(id)
                            .and_then(|event| state.events.get(event))
                            .map(|event| event.path.clone())
                    })
                    .context("missing selected local revision")?;
                intent.depends_on = Some(id.clone());
                intent.parents.clear();
            }
            Revision::Cloud { id, .. } => {
                intent.parents = vec![id.clone()];
                intent.event_path = self
                    .state
                    .lock()
                    .unwrap()
                    .events
                    .get(id)
                    .context("missing selected revision")?
                    .path
                    .clone();
            }
        }
        Ok(intent)
    }
    /// Record an explicit (possibly empty) directory.
    pub(crate) fn create_directory(&self, path: &str) -> Result<()> {
        valid_path(path)?;
        let mut s = self
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        let mut next = s.clone();
        next.add_folder(path)?;
        next.save(&self.root)?;
        *s = next;
        drop(s);
        self.upload.notify();
        Ok(())
    }
    /// Remove an explicit directory. `Ok(false)` means it still has children.
    pub(crate) fn remove_directory(&self, path: &str) -> Result<bool> {
        let prefix = format!("{path}/");
        if self.visible()?.has_descendant(&prefix) {
            return Ok(false);
        }
        let mut s = self
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        if s.directories.iter().any(|name| name.starts_with(&prefix)) {
            return Ok(false);
        }
        let mut next = s.clone();
        next.remove_folder(path)?;
        next.save(&self.root)?;
        *s = next;
        drop(s);
        self.upload.notify();
        Ok(true)
    }
    /// Queues a deletion of the visible file at `path`.
    pub(crate) fn delete(&self, path: &str) -> Result<()> {
        let revision = self.visible_revision(path)?.context("delete source missing")?;
        let intent = self.deletion_for(path, &revision)?;
        self.record_deletion(path, intent)
    }
    /// Durably queue a deletion intent for `path`.
    pub(in crate::mount) fn record_deletion(&self, path: &str, intent: Intent) -> Result<()> {
        let mut s = self
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        let mut next = s.clone();
        next.pending.push(intent);
        super::preserve_parent_directories(&mut next, path)?;
        crate::mount::crash::point("delete.before_namespace_save")?;
        next.save(&self.root)?;
        *s = next;
        self.pins.lock().unwrap().remove(path);
        drop(s);
        self.upload.notify();
        Ok(())
    }
    /// Adds an existing archive (`manifest` at `source`) to the namespace as a
    /// new file at its original name, without reading data; publication follows
    /// in the next upload pass.
    pub(crate) fn import(&self, source: &str) -> Result<()> {
        let manifest = crate::manifest::load_manifest(&self.rclone, source)?;
        crate::manifest::validate_manifest(&manifest)?;
        // Import namespace without reading data. A whole-file hash is not in the
        // archive format, so use its authenticated content-root identity here.
        let mut s = self
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        let event = Event {
            moved: None,
            version: 1,
            device: s.device.clone(),
            worker: s.worker.clone(),
            path: manifest.original_name.clone(),
            parents: vec![],
            content: Some(Content {
                hash: manifest.content_root_blake3.clone(),
                size: manifest.original_size,
                manifest,
                pack: None,
            }),
        };
        event.validate()?;
        let id = event.id()?;
        let mut next = s.clone();
        next.insert_event(id, event);
        next.save(&self.root)?;
        *s = next;
        drop(s);
        // Unpublished: publication is part of the upload pass.
        self.upload.notify();
        Ok(())
    }
}
