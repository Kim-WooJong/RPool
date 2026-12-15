//! Reclaim proved local images without holding mount locks while hashing.
use super::{identity, real_tree, Intent, VirtualDrive};
use crate::{
    mount::{adoption_fence, namespace::Namespace},
    prelude::*,
};
use anyhow::ensure;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(PartialEq, Eq)]
struct Receipt {
    event: String,
    content: Option<(u64, String)>,
}

fn receipt(state: &Namespace, id: &str, require_publication: bool) -> Option<Receipt> {
    let event = state.committed_intents.get(id)?;
    if require_publication && !state.published.contains(event) {
        return None;
    }
    Some(Receipt {
        event: event.clone(),
        content: state
            .events
            .get(event)?
            .content
            .as_ref()
            .map(|c| (c.size, c.hash.clone())),
    })
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    volume: u64,
    id: u64,
    bytes: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl FileStamp {
    fn read(file: &File) -> Result<Self> {
        let meta = file.metadata()?;
        ensure!(meta.is_file(), "spool image is not a regular file");
        let (volume, id, _) = identity::identity(file, &meta)?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            volume,
            id,
            bytes: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
}

enum Verified {
    Empty,
    ReceiptOnly,
    Image(FileStamp),
}

fn intent_matches(dir: &Path, id: &str, receipt: &Receipt) -> bool {
    let Some((size, hash)) = receipt.content.as_ref() else {
        return false;
    };
    crate::utils::read_json::<Intent>(&dir.join("intent.json")).is_ok_and(|intent| {
        intent.id == id
            && intent.spool.as_deref() == Some(id)
            && intent.size == *size
            && intent.hash == *hash
    })
}

fn receipt_only(dir: &Path) -> Result<bool> {
    let mut entries = fs::read_dir(dir)?;
    Ok(entries
        .next()
        .transpose()?
        .is_some_and(|e| e.file_name() == "intent.json")
        && entries.next().transpose()?.is_none())
}

fn verify(
    dir: &Path,
    id: &str,
    receipt: &Receipt,
    cancelled: &AtomicBool,
) -> Result<Option<Verified>> {
    if real_tree(dir).is_err() {
        return Ok(None); // reparse points, unreadable trees and special files stay
    }
    if fs::read_dir(dir)?.next().transpose()?.is_none() {
        return Ok(Some(Verified::Empty));
    }
    if !intent_matches(dir, id, receipt) {
        return Ok(None);
    }
    let (size, expected_hash) = receipt.content.as_ref().unwrap();
    let mut file = match File::open(dir.join("content")) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // A preceding pass may have unlinked the verified image but failed
            // to delete its receipt. There are no bytes to discard in this case.
            return Ok(receipt_only(dir)?.then_some(Verified::ReceiptOnly));
        }
        Err(e) => return Err(e.into()),
    };
    let stamp = FileStamp::read(&file)?;
    if stamp.bytes != *size {
        return Ok(None);
    }
    let mut remaining = *size;
    let mut buf = vec![0u8; IO_BUFFER];
    let mut hasher = Hasher::new();
    while remaining > 0 {
        if cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        let n = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..n])?;
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    if hasher.finalize().to_hex().as_str() != expected_hash || FileStamp::read(&file)? != stamp {
        return Ok(None);
    }
    Ok(Some(Verified::Image(stamp)))
}

/// Read-only proof of the obsolete local images in a closed workspace.
pub(crate) fn only_verified_published_images(spool: &Path, state: &Namespace) -> Result<()> {
    ensure!(
        spool.symlink_metadata()?.is_dir(),
        "workspace spool is not a real directory"
    );
    for entry in fs::read_dir(spool)? {
        let entry = entry?;
        let name = entry.file_name();
        let id = name
            .to_str()
            .context("unrecognized workspace spool entry")?;
        let dir = entry.path();
        ensure!(
            entry.file_type()?.is_dir()
                && id.len() == 64
                && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "unrecognized workspace spool entry"
        );
        let receipt = receipt(state, id, true)
            .context("workspace spool has no verified published receipt")?;
        // Recoverable move/staging data is not part of the committed image.
        for item in fs::read_dir(&dir)? {
            let item = item?;
            ensure!(
                item.file_type()?.is_file()
                    && matches!(item.file_name().to_str(), Some("content" | "intent.json")),
                "additional workspace still has unverified staged spool data"
            );
        }
        ensure!(
            verify(&dir, id, &receipt, &AtomicBool::new(false))?.is_some(),
            "additional workspace spool bytes do not match the published receipt"
        );
    }
    Ok(())
}

/// Drop staging first. A failure on locked staging or content leaves the
/// receipt for the next attempt, rather than orphaning an image on Windows.
fn remove_verified(dir: &Path, verified: &Verified) -> Result<()> {
    if matches!(verified, Verified::Image(_)) {
        for e in fs::read_dir(dir)? {
            let e = e?;
            if e.file_name() == "content" || e.file_name() == "intent.json" {
                continue;
            }
            if e.file_type()?.is_dir() {
                fs::remove_dir_all(e.path())?;
            } else {
                fs::remove_file(e.path())?;
            }
        }
        fs::remove_file(dir.join("content"))?;
    }
    if !matches!(verified, Verified::Empty) {
        fs::remove_file(dir.join("intent.json"))?;
    }
    fs::remove_dir(dir)?;
    Ok(())
}

impl VirtualDrive {
    pub(crate) fn cleanup_committed_spool(&self) -> Result<u64> {
        self.reclaim_committed_spool(&AtomicBool::new(false))
    }

    pub(crate) fn reclaim_committed_spool(&self, cancelled: &AtomicBool) -> Result<u64> {
        self.reclaim_with(cancelled, |_| {}, remove_verified)
    }

    fn reclaim_with(
        &self,
        cancelled: &AtomicBool,
        after_verify: impl Fn(&Path),
        remove: impl Fn(&Path, &Verified) -> Result<()>,
    ) -> Result<u64> {
        self.reclaim_with_fence(cancelled, after_verify, remove, || {
            adoption_fence::check_publish(self)
        })
    }

    fn reclaim_with_fence(
        &self,
        cancelled: &AtomicBool,
        after_verify: impl Fn(&Path),
        remove: impl Fn(&Path, &Verified) -> Result<()>,
        refresh_fence: impl Fn() -> Result<()>,
    ) -> Result<u64> {
        let mut checkpointed_revision = self
            .reclaim_gate
            .lock()
            .map_err(|_| anyhow!("spool cleanup lock poisoned"))?;
        if cancelled.load(Ordering::Acquire) {
            return Ok(0);
        }
        // Read the migration journal only if actual candidates exist and the
        // cached observation expired. Never do this under mount data locks.
        let fence_open = || -> Result<bool> {
            if cancelled.load(Ordering::Acquire) {
                return Ok(false);
            }
            if !adoption_fence::permits_spool_reclaim(self) {
                refresh_fence()?;
            }
            Ok(!cancelled.load(Ordering::Acquire) && adoption_fence::permits_spool_reclaim(self))
        };
        let spool = self.root.join("spool");
        let mut errors = 0;
        let mut first_error = None;
        let mut failed = |error: anyhow::Error| {
            errors += 1;
            first_error.get_or_insert(error);
        };
        let dir = fs::read_dir(&spool)?;
        let entries: Vec<_> = dir
            .filter_map(|entry| match entry {
                Ok(entry) => {
                    let id = entry.file_name().into_string().ok()?;
                    (id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()))
                        .then(|| (id, entry.path()))
                }
                Err(e) => {
                    failed(e.into());
                    None
                }
            })
            .collect();
        let require_publication = !self.pool_sync_roots.is_empty();
        let candidates = {
            let state = self
                .state
                .lock()
                .map_err(|_| anyhow!("namespace lock poisoned"))?;
            let mut leases = self
                .local_leases
                .lock()
                .map_err(|_| anyhow!("spool leases lock poisoned"))?;
            leases.retain(|_, l| l.strong_count() > 0);
            let pending: BTreeSet<_> = state.pending.iter().map(|i| i.id.as_str()).collect();
            entries
                .into_iter()
                .filter_map(|(id, path)| {
                    if pending.contains(id.as_str())
                        || leases.get(&id).is_some_and(|l| l.strong_count() > 0)
                    {
                        return None;
                    }
                    Some((path, receipt(&state, &id, require_publication)?, id))
                })
                .collect::<Vec<_>>()
        };
        let mut removed = 0u64;
        let mut attempted = false;
        for (path, proof, id) in candidates {
            match fence_open() {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    if !cancelled.load(Ordering::Acquire) {
                        failed(e);
                    }
                    break;
                }
            }
            let verified = match verify(&path, &id, &proof, cancelled) {
                Ok(Some(verified)) => verified,
                Ok(None) => continue,
                Err(e) => {
                    failed(e);
                    continue;
                }
            };
            after_verify(&path);
            // A large image may take longer to hash than the migration TTL.
            // Refresh before taking locks so that a successful hash is not lost.
            match fence_open() {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    if !cancelled.load(Ordering::Acquire) {
                        failed(e);
                    }
                    break;
                }
            }
            let mut checkpoint_failed = false;
            let result: Result<u64> = (|| {
                let mut state = self
                    .state
                    .lock()
                    .map_err(|_| anyhow!("namespace lock poisoned"))?;
                let leases = self
                    .local_leases
                    .lock()
                    .map_err(|_| anyhow!("spool leases lock poisoned"))?;
                if cancelled.load(Ordering::Acquire)
                    || state.pending.iter().any(|p| p.id == id)
                    || leases.get(&id).is_some_and(|l| l.strong_count() > 0)
                    || receipt(&state, &id, require_publication).as_ref() != Some(&proof)
                    || real_tree(&path).is_err()
                {
                    return Ok(0);
                }
                // Catch replacements after the expensive unlocked hash. A live
                // reader can still acquire a lease during verification, but
                // not between this recheck and unlinking the verified image.
                let bytes = match &verified {
                    Verified::Empty if fs::read_dir(&path)?.next().transpose()?.is_none() => 0,
                    Verified::ReceiptOnly
                        if intent_matches(&path, &id, &proof) && receipt_only(&path)? =>
                    {
                        0
                    }
                    Verified::Image(stamp)
                        if intent_matches(&path, &id, &proof)
                            && FileStamp::read(&File::open(path.join("content"))?)? == *stamp =>
                    {
                        stamp.bytes
                    }
                    _ => return Ok(0),
                };
                if cancelled.load(Ordering::Acquire) || !adoption_fence::permits_spool_reclaim(self)
                {
                    return Ok(0);
                }
                if *checkpointed_revision != Some(state.revision()) {
                    let checkpoint = state.checkpoint_for_spool_reclaim(&self.root);
                    checkpoint_failed = checkpoint.is_err();
                    checkpoint?;
                    *checkpointed_revision = Some(state.revision());
                }
                // Recalculate on the next write even if a partial unlink failed.
                let mut meter = self
                    .spool_writes
                    .lock()
                    .map_err(|_| anyhow!("spool meter lock poisoned"))?;
                if cancelled.load(Ordering::Acquire) || !adoption_fence::permits_spool_reclaim(self)
                {
                    return Ok(0);
                }
                attempted = true;
                meter.invalidate();
                remove(&path, &verified)?;
                Ok(bytes)
            })();
            match result {
                Ok(bytes) => removed = removed.saturating_add(bytes),
                Err(e) => failed(e),
            }
            if checkpoint_failed {
                break; // no unlink without an updated recovery generation
            }
        }
        #[cfg(unix)]
        if attempted {
            if let Err(e) = File::open(spool).and_then(|f| f.sync_all()) {
                failed(e.into());
            }
        }
        #[cfg(not(unix))]
        let _ = attempted;
        if let Some(error) = first_error {
            return Err(error.context(format!(
                "{errors} cleanup error(s); removed {removed} bytes of committed spool"
            )));
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::spool::tests::{commit, write};
    use crate::mount::virtual_drive::fixture;
    use std::cell::RefCell;

    #[test]
    fn one_transient_failure_does_not_block_other_committed_images() {
        let temp = tempfile::tempdir().unwrap();
        let drive = fixture(temp.path());
        let stuck = write(&drive, b"stuck");
        commit(&drive, &stuck);
        let clean = write(&drive, b"reclaim");
        commit(&drive, &clean);
        let pending = write(&drive, b"retained");
        let cancelled = AtomicBool::new(false);
        let result = drive.reclaim_with(
            &cancelled,
            |_| {},
            |path, verified| {
                if path.file_name().unwrap() == stuck.id.as_str() {
                    bail!("injected Windows-style sharing denial");
                }
                remove_verified(path, verified)
            },
        );
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("removed 7 bytes"), "{error}");
        assert!(drive.spool_path(&stuck).exists());
        assert!(drive
            .spool_path(&stuck)
            .with_file_name("intent.json")
            .exists());
        assert!(!drive.spool_path(&clean).exists());
        assert!(drive.spool_path(&pending).exists());
        assert_eq!(drive.cleanup_committed_spool().unwrap(), 5);
        assert!(drive.spool_path(&pending).exists());
    }

    #[test]
    fn reclaim_rechecks_a_lease_acquired_after_hashing() {
        let temp = tempfile::tempdir().unwrap();
        let drive = fixture(temp.path());
        let item = write(&drive, b"read");
        commit(&drive, &item);
        let new_lease = RefCell::new(None);
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            drive
                .reclaim_with(
                    &cancelled,
                    |_| {
                        // Neither namespace nor leases are locked during verification.
                        assert!(drive.local_leases.try_lock().is_ok());
                        *new_lease.borrow_mut() = Some(drive.local_lease(&item.id));
                    },
                    remove_verified
                )
                .unwrap(),
            0
        );
        assert!(drive.spool_path(&item).exists());
        drop(new_lease);
        assert_eq!(drive.cleanup_committed_spool().unwrap(), 4);
    }

    #[test]
    fn changed_image_or_cancellation_after_verification_preserves_local_data() {
        let temp = tempfile::tempdir().unwrap();
        let drive = fixture(temp.path());
        let item = write(&drive, b"initial");
        commit(&drive, &item);
        let path = drive.spool_path(&item);
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            drive
                .reclaim_with(
                    &cancelled,
                    |_| {
                        let replacement = path.with_file_name("part-new");
                        fs::write(&replacement, b"changed").unwrap();
                        fs::remove_file(&path).unwrap();
                        fs::rename(replacement, &path).unwrap();
                    },
                    remove_verified
                )
                .unwrap(),
            0
        );
        assert_eq!(fs::read(&path).unwrap(), b"changed");
        let safe = write(&drive, b"safe");
        commit(&drive, &safe);
        assert_eq!(
            drive
                .reclaim_with(
                    &cancelled,
                    |_| {
                        cancelled.store(true, Ordering::Release);
                    },
                    remove_verified
                )
                .unwrap(),
            0
        );
        assert!(drive.spool_path(&safe).exists());
        assert_eq!(drive.cleanup_committed_spool().unwrap(), 4);
        assert_eq!(fs::read(&path).unwrap(), b"changed");
    }

    #[test]
    fn fallback_generation_contains_publication_and_the_unrelated_pending_write() {
        let temp = tempfile::tempdir().unwrap();
        let mut drive = fixture(temp.path());
        drive.pool_sync_roots = vec!["crypt:shared".into()];
        adoption_fence::check_cached(&drive.root, std::time::Instant::now(), || Ok(None)).unwrap();
        let uploaded = write(&drive, b"uploaded");
        commit(&drive, &uploaded);
        let pending = write(&drive, b"pending");
        let event = {
            let mut state = drive.state.lock().unwrap();
            let event = state.committed_intents[&uploaded.id].clone();
            // Model a dirty in-memory namespace: the pre-reclaim checkpoint
            // must put the publication into fallback, not just the primary.
            state.published.insert(event.clone());
            event
        };
        assert_eq!(drive.cleanup_committed_spool().unwrap(), 8);
        assert!(!drive.spool_path(&uploaded).exists());
        let pending_path = drive.spool_path(&pending);
        drop(drive);
        fs::write(temp.path().join("namespace.json"), b"bad primary").unwrap();
        let result = Namespace::load(temp.path(), "tester");
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("validated previous generation exists"));
        // Model an explicit restore into a separate directory; the ordinary
        // loader must never fall back automatically on corrupt primary state.
        let restored = tempfile::tempdir().unwrap();
        fs::copy(
            temp.path().join("namespace.previous.json"),
            restored.path().join("namespace.json"),
        )
        .unwrap();
        fs::copy(
            temp.path().join("namespace.previous.journal"),
            restored.path().join("namespace.journal"),
        )
        .unwrap();
        let recovered = Namespace::load(restored.path(), "tester").unwrap();
        assert_eq!(recovered.committed_intents.get(&uploaded.id), Some(&event));
        assert!(recovered.published.contains(&event));
        assert_eq!(recovered.pending.len(), 1);
        assert_eq!(recovered.pending[0].id, pending.id);
        assert_eq!(fs::read(pending_path).unwrap(), b"pending");
    }

    #[test]
    fn retry_finishes_reclaim_if_only_the_receipt_could_not_be_unlinked() {
        let temp = tempfile::tempdir().unwrap();
        let drive = fixture(temp.path());
        let item = write(&drive, b"uploaded");
        commit(&drive, &item);
        let cancelled = AtomicBool::new(false);
        let path = drive.spool_path(&item);
        drive
            .reclaim_with(
                &cancelled,
                |_| {},
                |dir, _| {
                    fs::remove_file(dir.join("content"))?;
                    bail!("injected receipt unlink failure")
                },
            )
            .unwrap_err();
        assert!(!path.exists());
        assert!(path.with_file_name("intent.json").exists());
        assert_eq!(drive.cleanup_committed_spool().unwrap(), 0);
        assert!(!path.parent().unwrap().exists());
    }

    #[test]
    fn missing_or_refused_migration_check_keeps_published_spool() {
        use std::time::Instant;
        let temp = tempfile::tempdir().unwrap();
        let mut drive = fixture(temp.path());
        drive.pool_sync_roots = vec!["crypt:shared".into()];
        let item = write(&drive, b"published");
        commit(&drive, &item);
        {
            let mut state = drive.state.lock().unwrap();
            let event = state.committed_intents[&item.id].clone();
            state.published.insert(event);
        }
        let cancelled = AtomicBool::new(false);
        let reclaim = || drive.reclaim_committed_spool(&cancelled).unwrap();
        assert_eq!(reclaim(), 0);
        let stale = Instant::now() - adoption_fence::CHECK_INTERVAL;
        adoption_fence::check_cached(&drive.root, stale, || Ok(None)).unwrap();
        assert_eq!(reclaim(), 0);
        adoption_fence::check_cached(&drive.root, Instant::now(), || Ok(Some("frozen".into())))
            .unwrap_err();
        assert_eq!(reclaim(), 0);
        assert!(drive.spool_path(&item).exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_real_windows_sharing_violation_is_retried() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = tempfile::tempdir().unwrap();
        let drive = fixture(temp.path());
        let locked = write(&drive, b"locked");
        commit(&drive, &locked);
        let other = write(&drive, b"other");
        commit(&drive, &other);
        let path = drive.spool_path(&locked);
        let handle = OpenOptions::new()
            .read(true)
            .share_mode(1 | 2)
            .open(&path)
            .unwrap();
        let error = drive.cleanup_committed_spool().unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(32)
        );
        assert!(path.with_file_name("intent.json").exists());
        assert!(!drive.spool_path(&other).exists());
        drop(handle);
        assert_eq!(drive.cleanup_committed_spool().unwrap(), 6);
        assert!(!path.exists());
    }

    #[test]
    fn long_hash_refreshes_an_expired_fence_without_rehashing() {
        use std::{cell::Cell, time::Instant};
        let temp = tempfile::tempdir().unwrap();
        let mut drive = fixture(temp.path());
        drive.pool_sync_roots = vec!["crypt:shared".into()];
        let item = write(&drive, b"published");
        commit(&drive, &item);
        {
            let mut state = drive.state.lock().unwrap();
            let event = state.committed_intents[&item.id].clone();
            state.published.insert(event);
        }
        adoption_fence::check_cached(&drive.root, Instant::now(), || Ok(None)).unwrap();
        let verified = Cell::new(0);
        let refreshed = Cell::new(0);
        let result = drive.reclaim_with_fence(
            &AtomicBool::new(false),
            |_| {
                verified.set(verified.get() + 1);
                adoption_fence::expire_cached_for_test(&drive.root);
            },
            remove_verified,
            || {
                // The read-only network refresh must not block namespace/lease users.
                assert!(drive.state.try_lock().is_some());
                assert!(drive.local_leases.try_lock().is_ok());
                adoption_fence::check_cached(&drive.root, Instant::now(), || {
                    refreshed.set(refreshed.get() + 1);
                    Ok(None)
                })
            },
        );
        assert_eq!(result.unwrap(), 9);
        assert_eq!((verified.get(), refreshed.get()), (1, 1));
        assert!(!drive.spool_path(&item).exists());
    }

    #[test]
    fn unverified_or_stuck_images_do_not_repeat_checkpoint_rotation() {
        let temp = tempfile::tempdir().unwrap();
        let drive = fixture(temp.path());
        let bad = write(&drive, b"bad");
        commit(&drive, &bad);
        fs::write(drive.spool_path(&bad), b"new").unwrap();
        let before = drive.state.lock().unwrap().generation;
        assert_eq!(drive.cleanup_committed_spool().unwrap(), 0);
        assert_eq!(drive.state.lock().unwrap().generation, before);
        let locked = write(&drive, b"locked");
        commit(&drive, &locked);
        let attempt = || {
            drive
                .reclaim_with(&AtomicBool::new(false), |_| {}, |_, _| bail!("locked"))
                .unwrap_err();
            drive.state.lock().unwrap().generation
        };
        assert_eq!(attempt(), attempt());
        assert!(drive.spool_path(&bad).exists());
        assert!(drive.spool_path(&locked).exists());
    }

    #[test]
    fn idle_reclaim_does_not_rotate_workspace_checkpoints() {
        let temp = tempfile::tempdir().unwrap();
        let drive = fixture(temp.path());
        let pending = write(&drive, b"pending");
        let before = drive.state.lock().unwrap().generation;
        assert_eq!(drive.cleanup_committed_spool().unwrap(), 0);
        assert_eq!(drive.state.lock().unwrap().generation, before);
        assert!(drive.spool_path(&pending).exists());
    }
}
