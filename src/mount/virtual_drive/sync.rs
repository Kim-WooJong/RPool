//! Pulling remote history and synchronizing pending intents.

use super::*;
use crate::monitor::phase::{self, Kind};

impl VirtualDrive {
    /// Metadata refresh never uploads dirty spool. Without pool-sync roots
    /// (test fixture only) the namespace is local and there is nothing to pull.
    pub(crate) fn pull(&self) -> Result<()> {
        if self.pool_sync_roots.is_empty() {
            return Ok(());
        }
        self.pull_pool()
    }
    /// One-shot synchronization (`--sync-only`, import batches, history
    /// apply, pool transitions): pull, upload every pending intent (a few
    /// files at a time), publish. Failed intents do not stop the others; the
    /// call still fails when any intent stayed pending. The capacity snapshot
    /// is not cleared here: it already reserves pending sizes, and `quota`
    /// reports no additional space as soon as pending intents or namespace
    /// events differ from it.
    pub(crate) fn sync(&self) -> Result<()> {
        self.sync_with(&|intent| self.upload_intent(intent))
    }
    /// [`Self::sync`] over an injectable per-intent upload (tests).
    pub(crate) fn sync_with(&self, upload: &upload_round::UploadFn<'_>) -> Result<()> {
        // Never publish into a drive generation a pool migration froze or replaced.
        crate::mount::adoption_fence::check_publish(self)?;
        let _gate = self
            .sync_gate
            .lock()
            .map_err(|_| anyhow!("sync lock poisoned"))?;
        self.pull()?;
        let report = self.upload_round(
            &mut upload_retry::RetryBook::default(),
            &std::sync::atomic::AtomicBool::new(false),
            upload,
        );
        self.publish_and_clean()?;
        if let Some(first) = report.first_error {
            bail!(
                "{} pending upload(s) failed, {} completed; local data retained. First: {first}",
                report.failed,
                report.committed
            );
        }
        Ok(())
    }
    /// The mount's upload pass (`mount::upload_worker`): no metadata pull
    /// (the background interval pulls separately; commits use each intent's
    /// captured ancestry, and publication orders parents first by itself),
    /// failures back off in `book`. `Err` only for the fence or publication.
    pub(crate) fn upload_pending(
        &self,
        book: &mut upload_retry::RetryBook,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<upload_round::RoundReport> {
        self.upload_pending_with(book, cancelled, &|intent| self.upload_intent(intent))
    }
    /// [`Self::upload_pending`] over an injectable per-intent upload (tests).
    pub(crate) fn upload_pending_with(
        &self,
        book: &mut upload_retry::RetryBook,
        cancelled: &std::sync::atomic::AtomicBool,
        upload: &upload_round::UploadFn<'_>,
    ) -> Result<upload_round::RoundReport> {
        crate::mount::adoption_fence::check_publish(self)?;
        let _gate = self
            .sync_gate
            .lock()
            .map_err(|_| anyhow!("sync lock poisoned"))?;
        let report = self.upload_round(book, cancelled, upload);
        drop(_gate);
        if self
            .publisher_running
            .load(std::sync::atomic::Ordering::Acquire)
        {
            // The mount's publisher publishes in the background, so the next
            // upload pass starts at once instead of waiting for every
            // account to take the new metadata records.
            self.publish.notify();
            return Ok(report);
        }
        // A round can run long: re-check the (cached) fence before publishing.
        crate::mount::adoption_fence::check_publish(self)?;
        self.publish_and_clean()?;
        Ok(report)
    }
    /// Serializes remote metadata publication, not local disk reclamation.
    pub(crate) fn publish_committed(&self) -> Result<()> {
        if self.pool_sync_roots.is_empty() {
            return self.publish_committed_inner();
        }
        phase::time(&self.reception, Kind::PublishPass, || self.publish_committed_inner())
    }

    fn publish_committed_inner(&self) -> Result<()> {
        let _publishing = self
            .publish_gate
            .lock()
            .map_err(|_| anyhow!("publish lock poisoned"))?;
        if self.pool_sync_roots.is_empty() {
            Ok(())
        } else {
            self.publish_pool()
        }
    }
    /// One-shot sync completes both phases before returning.
    fn publish_and_clean(&self) -> Result<()> {
        let publication = self.publish_committed();
        // Cleanup independently checks that each file event was published.
        // A folder-only publication failure must not retain safe-to-remove
        // committed file spool images indefinitely.
        let cleanup = self.cleanup_committed_spool();
        publication.and(cleanup.map(|_| ()))
    }
    /// Uploads one pending intent's spool (resumable; incremental against
    /// its captured base when possible). Deletions upload nothing.
    pub(super) fn upload_intent(&self, intent: &Intent) -> Result<Option<Content>> {
        if intent.spool.is_none() {
            return Ok(None);
        }
        let content = {
            let source = self.spool_path(intent);
            // The sealed spool image is immutable and was hashed at seal;
            // rehashing all of it here only delayed the first shard. Every
            // shard is hashed again as it uploads.
            if fs::metadata(&source)?.len() != intent.size {
                bail!("pending spool integrity failure");
            }
            if let Some(existing) = self.same_content(intent)? {
                // A copy (or re-save) of a file the drive already stores:
                // reference its archive instead of uploading the bytes again.
                return Ok(Some(existing));
            }
            let upload_dir = source.parent().unwrap().join("upload");
            fs::create_dir_all(&upload_dir)?;
            let name = Path::new(&intent.path)
                .file_name()
                .context("intent filename missing")?;
            let staged = upload_dir.join(name);
            if !staged.exists() {
                fs::hard_link(&source, &staged)?;
            }
            let archive_id = format!("virtual-{}", intent.id);
            // Once the fallback uploader starts, a later eligibility change
            // must not switch this identity to a different composite manifest.
            let full_route = source.parent().unwrap().join("full-upload.json");
            let already_full = if full_route.exists() {
                let recorded: String = crate::utils::read_json(&full_route)?;
                if recorded != archive_id {
                    bail!("upload route identity mismatch; preserve pending data");
                }
                true
            } else {
                // Resume a full upload started by an older binary, before
                // per-intent route receipts were introduced.
                fs::read_dir(&upload_dir)?.try_fold(false, |found, entry| {
                    let entry = entry?;
                    Ok::<_, std::io::Error>(
                        found
                            || entry.file_type()?.is_dir()
                                && entry.file_name().to_string_lossy().starts_with("eligible-"),
                    )
                })?
            };
            use crate::mount::version_reuse::{self as reuse, Route};
            let spool_dir = source.parent().context("missing intent directory")?;
            let recorded = spool_dir.join(reuse::ROUTE_FILE).try_exists()?;
            let route = if self.pool_sync_roots.is_empty() || already_full {
                Route::Full
            } else if self.reuse_versions {
                let state = self.state.lock().unwrap().clone();
                reuse::plan(&reuse::Inputs {
                    rclone: &self.rclone, policy: &self.policy, roots: &self.pool_sync_roots,
                    spool_dir, staged: &staged, archive_id: &archive_id, state: &state, intent,
                })?
            } else {
                anyhow::ensure!(!recorded, "resume this workspace with --reuse-versions; the previous route must not change");
                self.state.lock().unwrap().upload_base(intent)?.map_or(Route::Full, Route::Parent)
            };
            let incremental = match route {
                Route::Parent(base) => phase::time(&self.reception, Kind::IncrementalUpload, || {
                    crate::mount::incremental::upload(
                        &self.rclone,
                        &self.policy,
                        &self.pool,
                        &staged,
                        &archive_id,
                        &base.manifest,
                    )
                })?,
                Route::Past { base, fence } => phase::time(&self.reception, Kind::IncrementalUpload, || {
                    let manifest = crate::mount::incremental::upload_guarded(
                        &self.rclone, &self.policy, &self.pool, &staged, &archive_id, &base.manifest,
                        &|| {
                            fence.check()?;
                            crate::mount::adoption_fence::check_publish(self)?;
                            let records = reuse::read_journal(&self.rclone, &self.pool_sync_roots, self.policy.native_crypt)?;
                            let folders = crate::drive_history::cleanup::select::folders(&base.manifest);
                            anyhow::ensure!(matches!(reuse::fence(&records, &folders, crate::utils::now_unix(), false), reuse::Verdict::Open(_)), "historical source is now marked for cleanup; retain local data");
                            fence.check()
                        },
                    )?;
                    if manifest.is_none() {
                        let root = crate::mount::incremental::staging_root(&staged, &archive_id)?;
                        anyhow::ensure!(!root.try_exists()?, "historical upload already staged; do not change route");
                    }
                    Ok::<_, anyhow::Error>(manifest)
                })?,
                Route::Full => None,
            };
            let manifest = match incremental {
                Some(manifest) => manifest,
                None => {
                    crate::mount::namespace::durable_json(&full_route, &archive_id)?;
                    let (manifest, _) = phase::time(&self.reception, Kind::FullUpload, || {
                        crate::mount::upload::upload_eligible_tracked(
                            &self.rclone,
                            &self.policy,
                            &self.pool,
                            &staged,
                            &archive_id,
                        )
                    })?;
                    manifest
                }
            };
            Content {
                hash: intent.hash.clone(),
                size: intent.size,
                manifest,
                pack: None,
            }
        };
        Ok(Some(content))
    }
    /// Content of a current cloud file with exactly the bytes of `intent`
    /// (same BLAKE3 of the whole file, same size), if any. Only current
    /// files count: their archives are kept by cleanup, while those of old,
    /// unretained revisions may already be deleted. Sharing is safe because
    /// archives are immutable: editing either file later writes a new one.
    pub(super) fn same_content(&self, intent: &Intent) -> Result<Option<Content>> {
        if intent.size == 0
            || intent.hash.is_empty()
            || (intent.spool.is_some()
                && self
                    .spool_path(intent)
                    .with_file_name("full-upload.json")
                    .try_exists()?)
            || (intent.spool.is_some() && self.spool_path(intent)
                .with_file_name(crate::mount::version_reuse::ROUTE_FILE).try_exists()?)
        {
            return Ok(None);
        }
        Ok(self
            .view()?
            .into_values()
            .find_map(|revision| match revision {
                Revision::Cloud { content, .. }
                    if content.size == intent.size && content.hash == intent.hash =>
                {
                    Some(content)
                }
                _ => None,
            }))
    }
    /// Commits an uploaded (or deletion) intent, saves the namespace, and
    /// repoints read pins of the verified local image to its new cloud revision.
    /// Called by `upload_round` after each successful upload.
    pub(crate) fn commit_uploaded(&self, intent: &Intent, content: Option<Content>) -> Result<()> {
        phase::time(&self.reception, Kind::LocalCommit, || {
            self.commit_uploaded_inner(intent, content)
        })
    }

    fn commit_uploaded_inner(&self, intent: &Intent, content: Option<Content>) -> Result<()> {
        // Foreground writers never take this gate. Competing uploader commits
        // serialize preparation, avoiding repeated whole projections of one base.
        let _commit = self
            .commit_gate
            .lock()
            .map_err(|_| anyhow!("commit lock poisoned"))?;
        // Real event/input changes retry without a projecting-under-lock fallback.
        // Unrelated seals/publication/base changes rebase without another projection.
        for _ in 0..8 {
            let (revision, source) = {
                let s = self.state.lock().unwrap();
                Self::check_uploaded(&s, intent, content.as_ref())?;
                (s.revision(), s.clone())
            };
            let mut next = source.clone();
            let id = next.commit(intent, content.clone())?;
            // Warm folders, validation and the foreground view before publishing.
            // save repeats its safeguards under the lock using these caches.
            if next.folders_version != 0 {
                next.refresh_directories()?;
            }
            next.validate()?;
            let projection = Arc::new(visible::Projection::of_state(&next)?);
            let mut s = self.state.lock().unwrap();
            Self::check_uploaded(&s, intent, content.as_ref())?;
            if s.revision() != revision {
                let mut current = s.clone();
                if !current.rebase_commit(&source, &next, intent, &id) {
                    continue;
                }
                // Only prepared event/bookkeeping is rebased. save validates
                // current pending/folders/references and extends current durability.
                next = current;
            }
            next.save(&self.root)?;
            *s = next;
            s.set_projection(projection);
            self.cached_visible(&mut s)?;
            if let Some(content) = content {
                // This is the exact sealed image we validated and committed,
                // not a different write (even if it has the same size). Keep
                // the DAV range fence attached to those bytes across the ID
                // change. A pin on any other revision or path is untouched.
                if !self.pool_sync_roots.is_empty() {
                    let mut reads = self.peer_read_pins.lock().unwrap();
                    if let Some(pin) = reads.get_mut(&intent.path) {
                        if *pin == intent.id {
                            pin.clone_from(&id);
                        }
                    }
                }
                let mut pins = self.pins.lock().unwrap();
                if pins.get(&intent.path).is_some_and(|r| r.id() == intent.id) {
                    pins.insert(intent.path.clone(), Revision::Cloud { id, content });
                }
            }
            return Ok(());
        }
        bail!("namespace changed during commit preparation; local data retained for retry")
    }
    /// Reject stale completions without removing a newer pending intent.
    /// Sealed spool bytes remain immutable; upload_intent/pack verify the image.
    fn check_uploaded(state: &Namespace, intent: &Intent, content: Option<&Content>) -> Result<()> {
        if state.pending.iter().find(|p| p.id == intent.id) != Some(intent) {
            bail!("uploaded intent is no longer pending or changed; local data retained");
        }
        match (intent.spool.as_ref(), content) {
            (Some(_), Some(content))
                if content.size == intent.size && content.hash == intent.hash => {}
            (None, None) => {}
            _ => bail!("uploaded content does not match sealed intent; local data retained"),
        }
        Ok(())
    }
}
