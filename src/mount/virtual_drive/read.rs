//! Visible namespace view, local revision leases and revision reads/pins.

use super::*;
use crate::monitor::phase::{self, Kind};

/// An expected namespace race, not a storage or disk error.
#[derive(Debug)]
pub(in crate::mount) enum ReadPinError {
    ChangedDuringOpen,
    PriorRevision,
}
impl std::fmt::Display for ReadPinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ChangedDuringOpen => "pool file changed during open; refresh and retry",
            Self::PriorRevision => {
                "pool file changed after a prior read; remount to avoid mixing revisions"
            }
        })
    }
}
impl std::error::Error for ReadPinError {}

impl VirtualDrive {
    /// A newer same-lineage cloud write may share an existing native handle
    /// base. A reused display alias is not proof of identity or ancestry.
    pub(in crate::mount) fn continues_open_revision(
        &self,
        current: &Revision,
        base: &Revision,
    ) -> Result<bool> {
        self.continues_open_ancestry(current, &crate::mount::native_ancestry::Ancestry::of(base))
    }

    pub(in crate::mount) fn continues_open_ancestry(
        &self,
        current: &Revision,
        base: &crate::mount::native_ancestry::Ancestry,
    ) -> Result<bool> {
        let state = self
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        Ok(Self::revision_continues_in(&state, current, base))
    }

    pub(in crate::mount) fn revision_continues_in(
        state: &Namespace,
        current: &Revision,
        base: &crate::mount::native_ancestry::Ancestry,
    ) -> bool {
        use crate::mount::native_ancestry::Ancestry;
        let mut queue = match current {
            Revision::Cloud { id, .. } => vec![id.as_str()],
            Revision::Local { id, .. } => state
                .pending
                .iter()
                .find(|i| &i.id == id)
                .map(|i| {
                    i.parents
                        .iter()
                        .map(String::as_str)
                        .chain(i.depends_on.as_deref())
                        .collect()
                })
                .unwrap_or_else(|| {
                    state
                        .committed_intents
                        .get(id)
                        .map(String::as_str)
                        .into_iter()
                        .collect()
                }),
        };
        let anchor = match base {
            Ancestry::Parents(ids) => match ids.as_slice() {
                [id] => id.as_str(),
                _ => return false,
            },
            Ancestry::Continue(id) if id == current.id() => return true,
            Ancestry::Continue(id) => state
                .committed_intents
                .get(id)
                .map_or(id.as_str(), String::as_str),
            Ancestry::Default => return true,
        };
        let mut seen = BTreeSet::new();
        while let Some(id) = queue.pop() {
            if id == anchor {
                return true;
            }
            if seen.insert(id) {
                if let Some(event) = state.events.get(id).filter(|event| event.content.is_some()) {
                    queue.extend(event.parents.iter().map(String::as_str));
                } else if let Some(receipt) = state.committed_intents.get(id) {
                    queue.push(receipt);
                } else if let Some(intent) = state
                    .pending
                    .iter()
                    .find(|i| i.id == id && i.spool.is_some())
                {
                    queue.extend(intent.parents.iter().map(String::as_str));
                    queue.extend(intent.depends_on.as_deref());
                }
            }
        }
        false
    }

    /// Lease for the local spool image of intent `id` (shared while any holder
    /// keeps it); committed-spool cleanup skips images with a live lease.
    pub(crate) fn local_lease(&self, id: &str) -> Arc<()> {
        let mut leases = self.local_leases.lock().unwrap();
        if let Some(lease) = leases.get(id).and_then(std::sync::Weak::upgrade) {
            return lease;
        }
        let lease = Arc::new(());
        leases.insert(id.into(), Arc::downgrade(&lease));
        lease
    }
    /// Every visible file with its revision. Prefer [`Self::visible`] or
    /// [`Self::visible_revision`]: this clones the whole namespace.
    pub(crate) fn view(&self) -> Result<BTreeMap<String, Revision>> {
        let (_state, projection, pending) = self.locked_visible()?;
        self.full_view(&pending, &projection)
    }
    /// Spool image file of `intent`: `<root>/spool/<id>/content`.
    pub(crate) fn spool_path(&self, intent: &Intent) -> PathBuf {
        self.root.join("spool").join(&intent.id).join("content")
    }
    /// Reads up to `count` bytes at `offset` of `revision`: cloud revisions via
    /// the shard cache (background downloads), local ones from the spool image.
    pub(crate) fn read(&self, revision: &Revision, offset: u64, count: usize) -> Result<Vec<u8>> {
        match revision {
            // Background shard downloads may outlive this call, so they share
            // the reader instead of borrowing it.
            Revision::Cloud { id, content } => {
                if offset >= content.size {
                    return Ok(vec![]);
                }
                // A pack member is a window of its archive.
                let count = (count as u64).min(content.size - offset) as usize;
                let timing = (count != 0)
                    .then(|| phase::meter(&self.reception))
                    .flatten()
                    .filter(|meter| meter.claim_first_read(id))
                    .map(|meter| (meter, std::time::Instant::now()));
                let reader = self.cache.mounted.clone().unwrap_or_else(|| {
                    Arc::new(crate::storage::reader::StorageReader::rclone(&self.rclone))
                });
                let started = std::time::Instant::now();
                let result = self.cache.read_shared(
                    &reader,
                    &content.manifest,
                    content.offset() + offset,
                    count,
                    self.policy.workers,
                    self.policy.retries,
                );
                if count != 0 {
                    if let Some(performance) = reader.performance() {
                        performance.demand(started.elapsed(), &result);
                    }
                }
                if let Some((meter, start)) = timing {
                    meter.note(Kind::FirstCloudRead, start.elapsed(), phase::outcome(&result));
                }
                result
            }
            Revision::Local { path, size, .. } => {
                if offset >= *size {
                    return Ok(vec![]);
                }
                let mut f = File::open(path)?;
                f.seek(SeekFrom::Start(offset))?;
                let mut bytes = vec![0; (count as u64).min(size - offset) as usize];
                f.read_exact(&mut bytes)?;
                Ok(bytes)
            }
        }
    }
    /// Pins `revision` as what `path` serves and records it as the edit base.
    /// On pool-sync drives it fails when the revision is no longer current or
    /// differs from one already served for `path` (DAV range reads never mix
    /// revisions). Called by the DAV filesystem on open.
    pub(crate) fn pin_read(&self, path: &str, revision: &Revision) -> Result<()> {
        phase::time(&self.reception, Kind::VfsReadPin, || self.pin_read_inner(path, revision))
    }

    fn pin_read_inner(&self, path: &str, revision: &Revision) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if !self.pool_sync_roots.is_empty() {
            // Native DAV clients may make independent unconditioned range requests.
            // Once bytes were served, reject a changed revision until remount rather
            // than assemble ranges from different versions of the same pathname.
            let (projection, pending) = self.cached_visible(&mut s)?;
            let current = if let Some(intent) = pending.local_id(path) {
                intent == Some(revision.id())
            } else {
                match revision {
                    Revision::Cloud { id, .. } => {
                        projection.committed(path).is_some_and(|r| r.id() == id)
                    }
                    Revision::Local { .. } => false,
                }
            };
            if !current {
                return Err(ReadPinError::ChangedDuringOpen.into());
            }
            let mut reads = self.peer_read_pins.lock().unwrap();
            if reads.get(path).is_some_and(|id| id != revision.id()) {
                return Err(ReadPinError::PriorRevision.into());
            }
            reads.insert(path.into(), revision.id().into());
            if let Revision::Cloud { id, .. } = revision {
                s.bases.insert(path.into(), vec![id.clone()]);
            }
        }
        match revision {
            Revision::Cloud { id, .. } => {
                s.bases
                    .entry(path.into())
                    .or_insert_with(|| vec![id.clone()]);
            }
            Revision::Local { .. } => {}
        }
        s.save(&self.root)?;
        self.pins
            .lock()
            .unwrap()
            .entry(path.into())
            .or_insert_with(|| revision.clone());
        Ok(())
    }
}
