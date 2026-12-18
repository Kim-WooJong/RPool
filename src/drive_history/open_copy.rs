//! Explorer Open prepares one private, verified snapshot. A cache entry proves
//! neither the current path binding nor permission to use a cleaned revision.
use super::checkpoint::ensure_running;
use super::export_local::{self, LocalRoot};
use super::graph::{collides, Payload};
use super::{export, launch, load};
use crate::mount::peer_projection::{self, Conflict, Resolved};
use crate::mount::virtual_drive::VirtualDrive;
use crate::pool::browse::file_versions;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Request {
    pub session: String,
    pub path: String,
    pub revision: String,
    pub slot: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub hash: String,
    pub size: u64,
}

// Local to one GUI/child lifetime; not part of the drive-history protocol.
// Neither hidden basename can be selected as a launch target.
pub(super) const GATE: &str = ".rpool-open";
pub(super) const PROOF: &str = ".rpool-open-id";
pub(super) type Identity = (u64, u64);

#[derive(Serialize, Deserialize)]
pub(super) struct Proof {
    pub gate: Identity,
    pub file: Identity,
    pub receipt: Receipt,
}

/// The caller pins the directory; never follow a swapped link or block on a FIFO.
pub(super) fn regular(root: &LocalRoot, name: &str) -> Result<fs::File> {
    root.check_path()?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(root.path().join(name))?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "unexpected Explorer slot entry");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        ensure!(
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "unexpected reparse point"
        );
    }
    Ok(file)
}

pub(super) fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(
        !cancel.load(Ordering::Acquire),
        "file preparation cancelled"
    );
    Ok(())
}

fn active(gate: &fs::File, stopped: &AtomicBool) -> Result<()> {
    ensure_running(stopped)?;
    ensure!(gate.metadata()?.len() == 1, "file preparation cancelled");
    Ok(())
}

fn basename<'a>(path: &'a str, revision: &str) -> Result<&'a str> {
    crate::mount::history_bridge::valid_path(path)?;
    ensure!(
        revision.len() == 64
            && revision
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid Explorer revision"
    );
    path.rsplit('/')
        .next()
        .context("missing Explorer file name")
}

/// Match LocalRoot::private_dir, not a caller-chosen relative path. The
/// alphabet also excludes alternate separators, drive prefixes and streams.
fn valid_slot(slot: &str) -> bool {
    let Some(id) = slot.strip_prefix("rpool-version-") else {
        return false;
    };
    #[cfg(windows)]
    {
        id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }
    #[cfg(not(windows))]
    {
        id.len() == 20 && id.bytes().all(|b| b.is_ascii_alphanumeric())
    }
}

fn plain_directory(path: &Path) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    ensure!(m.is_dir() && !m.is_symlink(), "expected a real directory");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        ensure!(
            m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "unexpected reparse point"
        );
    }
    Ok(())
}

/// Keep both directories pinned while the metadata and data reads run.
/// LocalRoot::open canonicalizes, so reject links *before* opening the child
/// and insist on its exact location and spelling afterwards.
struct Output {
    parent: LocalRoot,
    child: LocalRoot,
}

impl Output {
    fn open(parent: &Path, name: &str) -> Result<Self> {
        plain_directory(parent)?;
        let parent = LocalRoot::open(parent)?;
        let expected = parent.path().join(name);
        plain_directory(&expected)?;
        let child = LocalRoot::open(&expected)?;
        ensure!(
            child.path().as_os_str() == expected.as_os_str()
                && export_local::identity(parent.directory())?.0
                    == export_local::identity(child.directory())?.0,
            "Explorer copy directory changed"
        );
        let output = Self { parent, child };
        output.check()?;
        Ok(output)
    }

    fn check(&self) -> Result<()> {
        plain_directory(self.parent.path())?;
        self.parent.check_path()?;
        plain_directory(self.child.path())?;
        self.child.check_path()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = self.child.directory().metadata()?;
            // SAFETY: geteuid takes no arguments and retains no memory.
            let user = unsafe { libc::geteuid() };
            ensure!(
                m.uid() == user && m.mode() & 0o077 == 0,
                "Explorer copy directory is not private"
            );
        }
        Ok(())
    }

    fn pending(&self) -> Result<fs::File> {
        let mut entries = fs::read_dir(self.child.path())?;
        ensure!(
            entries
                .next()
                .transpose()?
                .is_some_and(|e| e.file_name() == GATE)
                && entries.next().is_none(),
            "unexpected Explorer copy directory contents"
        );
        regular(&self.child, GATE)
    }

    fn empty(&self) -> Result<()> {
        ensure!(
            fs::read_dir(self.child.path())?.next().is_none(),
            "Explorer copy directory is not empty"
        );
        Ok(())
    }
}

const CHANGED: &str =
    "the selected published file changed or is ambiguous; refresh and select it again";

/// Use the listing's conflict attribution (including common originals and
/// branch aliases). A projected alias is never authority to rename content.
fn current(
    files: &BTreeMap<String, Resolved>,
    conflicts: &[Conflict],
    path: &str,
    revision: &str,
) -> Result<()> {
    let resolved = files.get(path).context(CHANGED)?;
    let content = resolved.event.content.as_ref().context(CHANGED)?;
    let versions = file_versions(files, conflicts);
    let version = versions.get(path).context(CHANGED)?;
    ensure!(
        resolved.event.path == path
            && resolved.event_id == revision
            && version.published_content(content.size).is_some()
            && !conflicts
                .iter()
                .any(|conflict| collides(path, &conflict.path)),
        "{CHANGED}"
    );
    Ok(())
}

/// Re-list the online generation, never the offline fallback of from_drive.
/// Projection validates event IDs (including the exact manifest), content
/// hashes, unpacked lengths and checked packed extents. Cleanup removes
/// payloads without removing their historical events.
fn published(rclone: &str, pool: &str, path: &str, revision: &str) -> Result<Payload> {
    let kind = launch::classify(basename(path, revision)?)?;
    let loaded = load::from_cloud(rclone, pool, crate::utils::now_unix())?;
    ensure!(
        loaded.marks_verified,
        "could not verify purge and cleanup records"
    );
    ensure!(
        loaded.notes.is_empty(),
        "could not fully refresh Explorer metadata"
    );
    let history = &loaded.history;
    let projected = peer_projection::project(&history.events)?;
    current(&projected.files, &projected.conflicts, path, revision)?;
    ensure!(
        history
            .revs
            .get(revision)
            .is_some_and(|rev| rev.lineage == path),
        "{CHANGED}"
    );
    let payload = export::payload(history, revision)?;
    ensure!(
        launch::valid_size(kind, payload.size),
        "this file is empty or too large to open from a snapshot"
    );
    ensure!(
        payload.manifest.original_size <= i64::MAX as u64,
        "Explorer archive exceeds local file limits"
    );
    Ok(payload.clone())
}

/// Check both logical and displayed pending paths: a pending intent can
/// follow a revision to a different display slot. Pulled peer events need
/// not yet be acknowledged by this PC; the cloud proof is still required.
fn workspace(drive: &VirtualDrive, req: &Request) -> Result<()> {
    ensure!(
        !drive.pool_sync_roots.is_empty(),
        "Explorer Open requires a shared drive"
    );
    let token = drive.state.revision().context("workspace unavailable")?;
    let state = drive
        .state
        .lock()
        .map_err(|_| anyhow::anyhow!("workspace unavailable"))?
        .clone();
    let projected = state.full_projection()?;
    current(
        &projected.files,
        &projected.conflicts,
        &req.path,
        &req.revision,
    )?;
    let event = state.events.get(&req.revision).context(CHANGED)?;
    ensure!(
        (event.device != state.device || state.published.contains(&req.revision))
            && !state
                .pending
                .iter()
                .any(|intent| collides(&req.path, &intent.path))
            && !state
                .display_pending(&projected.files)?
                .keys()
                .any(|path| collides(&req.path, path))
            && drive.state.revision() == Some(token),
        "{CHANGED}"
    );
    Ok(())
}

fn write_cached(
    drive: &VirtualDrive,
    payload: &Payload,
    file: &mut fs::File,
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    let mut offset = payload.offset();
    let end = offset
        .checked_add(payload.size)
        .filter(|&end| end <= payload.manifest.original_size)
        .context("invalid Explorer revision range")?;
    let mut hash = blake3::Hasher::new();
    while offset < end {
        check()?;
        let count = (end - offset).min(1 << 20) as usize;
        // Inline read, not read_shared: no interactive prefixes or windows.
        let bytes = drive.cache.read_for_explorer(
            &payload.manifest,
            offset,
            count,
            drive.policy.workers,
            drive.policy.retries,
        )?;
        check()?;
        ensure!(bytes.len() == count, "invalid Explorer cache read length");
        hash.update(&bytes);
        file.write_all(&bytes)?;
        offset += count as u64;
    }
    ensure!(
        hash.finalize().to_hex().as_str() == payload.hash,
        "Explorer revision hash mismatch"
    );
    Ok(())
}

/// The dispatcher authenticates the worker session, pool and private channel.
pub(crate) fn receive(
    drive: &VirtualDrive,
    control: &Path,
    req: &Request,
    stopped: &AtomicBool,
) -> Result<Receipt> {
    ensure_running(stopped)?;
    let name = basename(&req.path, &req.revision)?;
    launch::classify(name)?;
    ensure!(valid_slot(&req.slot), "invalid Explorer copy slot");
    let output = Output::open(control, &req.slot)?;
    let gate = output.pending()?;
    let check = || active(&gate, stopped);
    check()?;
    workspace(drive, req)?;
    check()?;
    let selected = || published(&drive.rclone, &drive.pool, &req.path, &req.revision);
    let payload = selected()?;
    check()?;
    output.check()?;
    ensure!(
        export_local::identity(&output.pending()?)? == export_local::identity(&gate)?,
        "Explorer copy slot changed"
    );
    let receipt = Receipt {
        hash: payload.hash.clone(),
        size: payload.size,
    };
    install(&output.child, name, &gate, stopped, &receipt, |file| {
        write_cached(drive, &payload, file, check)?;
        check()?;
        // A long cache fill must not turn a stale selection into a success.
        // The content-addressed revision binds every field of the payload.
        selected()?;
        check()?;
        workspace(drive, req)?;
        output.check()
    })?;
    Ok(receipt)
}

/// The parent revokes the gate under the same lock before inspecting the
/// slot. Keep the lock through install_new's sync and no-clobber publication,
/// never during download or metadata refresh. Proof precedes publication so
/// a lost response cannot hide a successfully installed file.
pub(super) fn install(
    root: &LocalRoot,
    name: &str,
    gate: &fs::File,
    stopped: &AtomicBool,
    receipt: &Receipt,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<()> {
    root.install_new(name, |file| {
        write(file)?;
        gate.try_lock().context("Explorer copy slot closed")?;
        active(gate, stopped)?;
        let proof = Proof {
            gate: export_local::identity(gate)?,
            file: export_local::identity(file)?,
            receipt: receipt.clone(),
        };
        ensure!(
            export_local::identity(&regular(root, GATE)?)? == proof.gate,
            "Explorer copy slot changed"
        );
        root.install_new(PROOF, |record| Ok(serde_json::to_writer(record, &proof)?))?;
        active(gate, stopped)
    })
}

struct CheckedWriter<'a> {
    file: &'a mut fs::File,
    cancel: &'a AtomicBool,
}

impl Write for CheckedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        // write_verified writes each 1 MiB slice before reading the next.
        // Interrupted would be retried by write_all; use a terminal error.
        check_cancel(self.cancel).map_err(std::io::Error::other)?;
        self.file.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// Standalone, read-only path. The GUI retains ownership of the directory.
pub(crate) fn prepare_cloud(
    rclone: &str,
    pool: &str,
    path: &str,
    revision: &str,
    directory: &Path,
    cancel: &AtomicBool,
) -> Result<(Receipt, Identity)> {
    check_cancel(cancel)?;
    let name = basename(path, revision)?;
    let parent = directory.parent().context("missing Explorer copy parent")?;
    let slot = directory
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid Explorer copy directory")?;
    let output = Output::open(parent, slot)?;
    output.empty()?;
    let payload = published(rclone, pool, path, revision)?;
    check_cancel(cancel)?;
    let policy = load::pool_definition(pool)?;
    let temp = LocalRoot::open(&export_local::user_temp_dir()?)?;
    let id = export::with_payload_archive(rclone, &policy, &temp, &payload, |archive| {
        check_cancel(cancel)?;
        output.check()?;
        output.empty()?;
        let mut id = None;
        output.child.install_new(name, |file| {
            export::write_verified(archive, &payload, &mut CheckedWriter { file, cancel })?;
            check_cancel(cancel)?;
            published(rclone, pool, path, revision)?;
            output.check()?;
            id = Some(export_local::identity(file)?);
            check_cancel(cancel)
        })?;
        id.context("missing Explorer copy identity")
    })?;
    Ok((
        Receipt {
            hash: payload.hash,
            size: payload.size,
        },
        id,
    ))
}
