//! Manual, separately confirmed freeze of one reconciled scheduled generation
//! into a NEW private wrapper. The byte-exact encrypted copy is independent of
//! later live captures and may be transferred on its own. A freeze is neither a
//! restore test nor remote protection, and it never touches a remote.
//!
//! Lock order: originating journal owner, live repository config inode, shared
//! profile location lease, then the staged copy's config inode. All are
//! try-locks; a busy holder refuses instead of waiting.
use super::super::{
    checkpoint, delivery, inventory, paths, report::object_id, restore, session::Session, Action,
    Problem, Request,
};
use super::journal::{Journal, DIRECTORY};
use super::policy::{boot, parent as dedicated_parent};
use super::state::Phase;
use crate::backup::transfer::{self, space, Tree};
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use crate::utils::now_unix;
use anyhow::{ensure, Context, Result};
use record::{Marker, Plan};
use serde_json::{json, Value};
use std::ffi::CString;
use std::fmt;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Pure approval and marker commitments.
mod record;
#[cfg(test)]
mod tests;

/// Fixed wrapper entry holding the encrypted repository copy.
pub(in crate::protection::restic) const REPOSITORY: &str = "rpool-frozen-repo-v1";
/// Fixed private sibling marker, outside the transferred repository tree.
pub(in crate::protection::restic) const MARKER: &str = "frozen.json";

/// Sanitized outcomes. Never carry a path, a system error or restic output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// Nothing was created.
    Refused,
    /// A protected staged file cannot be linked across volumes.
    #[cfg(target_os = "macos")]
    StagingVolume,
    /// A private staging folder may exist beside the requested destination.
    Partial,
    /// The approval was consumed; a capacity check or allocation then failed.
    PartialSpace,
    /// The wrapper may have been installed without full read-back.
    Unconfirmed,
    /// A marked wrapper failed its checks; nothing was sent.
    Marker,
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Refused => "Freeze refused before any write. Check a ready, reconciled slot, exclusive job ownership, clock, boot session, distinct new destination and a fresh approval.",
            #[cfg(target_os = "macos")]
            Self::StagingVolume => "Cannot verify same-volume staging. Choose a protected destination on the volume of the private temporary folder. No copy was started.",
            Self::PartialSpace => "Copy stopped: insufficient or unverifiable local space or quota. The approval was consumed. Preserve any incomplete folder, inspect it and use a new destination and preview. Nothing was sent.",
            Self::Partial => "Freeze did not complete. Preserve any private incomplete staging folder beside the destination for inspection; do not reuse, repair or delete it as a workaround. Review a fresh preview with a new destination.",
            Self::Unconfirmed => "Frozen copy publication is not confirmed. Preserve the destination and the journal; inspect before any transfer or new freeze.",
            Self::Marker => "Frozen copy refused: its private marker, wrapper, selection or originating job does not match, or the job is busy. Nothing was sent.",
        })
    }
}
impl std::error::Error for Stop {}

/// Once staging is authorized an allocation error is never a clean refusal.
fn partial(error: anyhow::Error) -> Stop {
    let capacity = error.chain().any(|cause| {
        cause.is::<space::Fault>()
            || cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(io.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
                    || io.get_ref().is_some_and(|inner| inner.is::<space::Fault>())
            })
    });
    if capacity {
        Stop::PartialSpace
    } else {
        Stop::Partial
    }
}

#[cfg(test)]
#[test]
fn space_loss_after_a_claim_never_becomes_a_clean_refusal() {
    for code in [libc::ENOSPC, libc::EDQUOT] {
        let error = anyhow::Error::new(std::io::Error::from_raw_os_error(code));
        assert_eq!(partial(error.context("staging")), Stop::PartialSpace);
    }
    assert_eq!(partial(space::Fault::Unknown.into()), Stop::PartialSpace);
    assert_eq!(partial(anyhow::anyhow!("unrelated")), Stop::Partial);
}

/// Keep only fixed public vocabularies.
fn public(error: anyhow::Error) -> anyhow::Error {
    if let Some(stop) = error.downcast_ref::<Stop>() {
        return anyhow::Error::new(*stop);
    }
    if let Some(problem) = error.downcast_ref::<Problem>() {
        return anyhow::Error::new(*problem);
    }
    anyhow::Error::new(Stop::Refused)
}

/// Missing proof of the recorded kernel session is a discontinuity.
fn same_boot(job: &Journal) -> Option<bool> {
    boot()
        .ok()
        .map(|current| current == job.time.renewed_boot.as_deref().unwrap_or(&job.policy.boot))
}

/// A clean slot whose save was reconciled under the original owner, clock,
/// boot session, profile and unchanged repository generation.
fn settled(job: &Journal, slot: u64, snapshot: &str) -> Result<()> {
    job.verify()?;
    let mut view = job.time.clone();
    ensure!(
        job.time.phase == Phase::Ready
            && job.time.last_attempt_slot == Some(slot)
            && job.time.last_saved_slot == Some(slot)
            && view.observe(now_unix(), same_boot(job)),
        "not a settled slot"
    );
    ensure!(
        job.policy.profile() == super::profile()?,
        "different profile"
    );
    job.check_saved(slot, snapshot)?;
    ensure!(
        job.policy.generation()? == job.generation,
        "changed generation"
    );
    Ok(())
}

/// Read-only listing request with the enrolled tool and credential handle.
fn request(job: &Journal, repository: PathBuf) -> Request {
    let inputs = &job.policy.inputs;
    Request {
        executable: inputs.executable.clone(),
        sha256: inputs.sha256.clone(),
        password_file: inputs.password_file.clone(),
        repository,
        action: Action::Snapshots,
    }
}

/// A NEW name below a protected parent, disjoint from every live input,
/// the dedicated job parent and any other frozen wrapper.
fn destination(live: &Session<'_>, job: &Journal, to: &Path) -> Result<(LocalRoot, String)> {
    let parent = live.selection.unused_output(to)?;
    let leaf = to
        .file_name()
        .and_then(|n| n.to_str())
        .context("leaf")?
        .to_owned();
    let target = parent.path().join(&leaf);
    let base = dedicated_parent(&job.policy.repo)?;
    let source = safe::directory(&job.policy.inputs.source)?;
    let repo = live.selection.repository();
    let journal = base.path().join(DIRECTORY);
    for other in [repo.path(), source.path(), journal.as_path(), base.path()] {
        ensure!(
            !paths::inside(&target, other) && !paths::inside(other, &target),
            "mixed target"
        );
    }
    let here = identity(parent.directory())?;
    for other in [base.directory(), repo.directory(), source.directory()] {
        ensure!(identity(other)? != here, "mixed target");
    }
    ensure!(
        !parent
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(REPOSITORY))
            && safe::metadata(&parent.path().join(MARKER))?.is_none()
            && target.to_str().is_some_and(|t| t.len() <= 4096),
        "nested wrapper"
    );
    parent.check_path()?;
    // LocalRoot::install_new stages each file under the protected Darwin
    // temp root, then links it. Reject a different volume before any claim.
    #[cfg(target_os = "macos")]
    crate::drive_history::export_local::user_temp_dir()
        .and_then(|path| LocalRoot::open(&path))
        .and_then(|temp| parent.check_staging_volume(&temp))
        .map_err(|_| Stop::StagingVolume)?;
    Ok((parent, leaf))
}

/// Every copied entry is private and unlinked: no hard link to a live inode.
fn private_tree(root: &LocalRoot, tree: &Tree, cancel: &AtomicBool) -> Result<()> {
    safe::owner_only(root.directory(), true)?;
    // The verified restic layout is parent-first in Tree order. Keep just
    // the current ancestor chain, not all 256 pack directories at once.
    let mut dirs: Vec<(&str, LocalRoot)> = Vec::new();
    for (name, entry) in tree {
        checkpoint(cancel)?;
        let (base, leaf) = name.rsplit_once('/').unwrap_or(("", name.as_str()));
        while dirs.last().is_some_and(|(path, _)| *path != base) {
            dirs.pop();
        }
        let opened = {
            let dir = if base.is_empty() {
                root
            } else {
                &dirs.last().context("parent")?.1
            };
            match entry {
                None => Some(safe::child(dir, leaf)?),
                Some((size, _)) => {
                    let file = safe::file(dir, leaf)?.context("missing")?;
                    safe::owner_only(&file, false)?;
                    ensure!(file.metadata()?.len() == *size, "length");
                    None
                }
            }
        };
        if let Some(child) = opened {
            safe::owner_only(child.directory(), true)?;
            dirs.push((name.as_str(), child));
        }
    }
    root.check_path()
}

/// Exactly the marker and the repository; no mixed or leftover entries.
fn entries(wrapper: &LocalRoot) -> Result<()> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(wrapper.path())? {
        names.push(entry?.file_name());
        ensure!(names.len() <= 2, "extra wrapper entry");
    }
    names.sort();
    ensure!(names == [MARKER, REPOSITORY], "wrapper entries");
    wrapper.check_path()
}

/// Read-only, owner-only, exclusive creation relative to the pinned wrapper.
fn write_marker(dir: &LocalRoot, bytes: &[u8]) -> Result<()> {
    dir.check_path()?;
    safe::owner_only(dir.directory(), true)?;
    let leaf = CString::new(MARKER)?;
    // SAFETY: live pinned directory, constant single component and mode.
    let fd = unsafe {
        libc::openat(
            dir.directory().as_raw_fd(),
            leaf.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o400 as libc::c_uint,
        )
    };
    if fd == -1 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: openat returned a fresh owned descriptor.
    let mut file = unsafe { File::from_raw_fd(fd) };
    safe::owner_only(&file, false)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    dir.directory().sync_all()?;
    Ok(())
}

/// Bounded, private, read-only and intact.
fn read_marker(dir: &LocalRoot) -> Result<Marker> {
    dir.check_path()?;
    safe::owner_only(dir.directory(), true)?;
    let file = safe::file(dir, MARKER)?.context("missing marker")?;
    safe::owner_only(&file, false)?;
    ensure!(file.metadata()?.permissions().readonly(), "writable marker");
    let mut bytes = Vec::new();
    (&file)
        .take(record::LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    Marker::decode(&bytes)
}

/// Copy, fully re-verify the staged repository with restic and bytes, record
/// the marker, and recheck the live grant. The caller holds all locks.
fn fill(
    job: &Journal,
    live: &Session<'_>,
    stage: &LocalRoot,
    generation: &delivery::Generation,
    mut marker: Marker,
) -> Result<Marker> {
    safe::owner_only(stage.directory(), true)?;
    let inner = stage.create_child(REPOSITORY)?;
    transfer::copy_verified(
        live.selection.repository(),
        &inner,
        &generation.tree,
        live.cancel,
    )?;
    private_tree(&inner, &generation.tree, live.cancel)?;
    let marker = {
        let mut req = live.req.clone();
        req.repository = inner.path().to_path_buf();
        let frozen = Session::open(&req, live.cancel)?;
        let _lock = frozen.exclusive()?;
        let copy = delivery::verify(&frozen, &marker.snapshot)?;
        ensure!(
            copy.tree == generation.tree
                && copy.files == generation.files
                && copy.bytes == generation.bytes
                && copy.snapshots == generation.snapshots,
            "copy differs"
        );
        marker.wrapper = identity(stage.directory())?;
        marker.root = identity(inner.directory())?;
        let marker = marker.seal()?;
        write_marker(stage, &marker.encode()?)?;
        ensure!(read_marker(stage)? == marker, "marker read-back");
        entries(stage)?;
        ensure!(
            transfer::scan(&inner, live.cancel)? == generation.tree,
            "copy changed"
        );
        private_tree(&inner, &generation.tree, live.cancel)?;
        frozen.stable()?;
        marker
    };
    stage.directory().sync_all()?;
    live.stable()?;
    settled(job, marker.slot, &marker.snapshot)?;
    stage.check_path()?;
    Ok(marker)
}

/// Read back the published wrapper by name and physical identity.
fn installed(
    parent: &LocalRoot,
    leaf: &str,
    marker: &Marker,
    tree: &Tree,
    job: &Journal,
    cancel: &AtomicBool,
) -> Result<()> {
    let wrapper = safe::child(parent, leaf)?;
    let root = safe::child(&wrapper, REPOSITORY)?;
    ensure!(
        identity(wrapper.directory())? == marker.wrapper
            && identity(root.directory())? == marker.root
            && wrapper.path().to_str() == Some(marker.bundle.as_str()),
        "installed identity"
    );
    ensure!(read_marker(&wrapper)? == *marker, "installed marker");
    entries(&wrapper)?;
    ensure!(transfer::scan(&root, cancel)? == *tree, "installed tree");
    job.verify()
}

/// Public counts only: no paths, IDs, selections or diagnostics.
fn summary(
    operation: &str,
    slot: u64,
    generation: &delivery::Generation,
    approval: Option<String>,
) -> Value {
    let mut out = json!({
        "schema": "rpool.restic.freeze.v1",
        "operation": operation,
        "slot": slot,
        "files": generation.files,
        "snapshots": generation.snapshots,
        "bytes": generation.bytes,
        "remote_verified": false,
        "restore_verified": false,
    });
    if let Some(approval) = approval {
        out["approval"] = json!(approval);
    }
    out
}

/// Shared preview and freeze path; writes only after the exact confirmation.
fn run(
    repo: &Path,
    slot: u64,
    snapshot: &str,
    to: &Path,
    confirm: Option<(&str, u64)>,
) -> Result<Value> {
    let started = now_unix();
    let job = Journal::open(repo, true)?;
    settled(&job, slot, snapshot)?;
    let req = request(&job, job.policy.repo.clone());
    let cancel = AtomicBool::new(false);
    let live = Session::open(&req, &cancel)?;
    let _live_lock = live.exclusive()?;
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Busy)?;
    let root = live.selection.repository();
    ensure!(
        inventory::observe(root, &cancel)?.to_hex().to_string() == job.generation,
        Problem::Changed
    );
    let (parent, leaf) = destination(&live, &job, to)?;
    let generation = delivery::verify(&live, snapshot)?;
    settled(&job, slot, snapshot)?;
    live.stable()?;
    let owner = job.binding_id();
    ensure!(record::owner_id(&owner), "owner binding");
    let tree = record::tree_digest(&generation.tree)?;
    let target = parent.path().join(&leaf);
    let bundle = target.to_str().context("target")?.to_owned();
    let live_path = job.policy.repo.to_str().context("repo")?.to_owned();
    let effective_boot = job.time.renewed_boot.as_deref().unwrap_or(&job.policy.boot);
    let origin = identity(root.directory())?;
    let profile = job.policy.profile();
    let plan = Plan {
        slot,
        snapshot,
        owner: &owner,
        profile,
        checkpoint: &job.generation,
        boot: effective_boot,
        tree: &tree,
        counts: (generation.snapshots, generation.files, generation.bytes),
        sha256: &job.policy.inputs.sha256,
        repo: &job.policy.repo,
        origin,
        to,
        target: &target,
        parent: identity(parent.directory())?,
    };
    let now = now_unix();
    ensure!(now >= started, "clock");
    // Volatile availability is not a token or marker input. Verify again
    // on confirmation while still holding the original owner and repo locks.
    let admit = || -> Result<()> {
        parent.check_path()?;
        ensure!(safe::metadata(to)?.is_none(), "existing destination");
        space::Demand::tree(&generation.tree)
            .and_then(|need| need.check(&parent))
            .map_err(Problem::Space)?;
        Ok(())
    };
    let Some((token, issued)) = confirm else {
        admit()?;
        let approval = record::approval(&plan, now)?;
        return Ok(summary("freeze-preview", slot, &generation, Some(approval)));
    };
    // Age is judged when the confirmation arrives; the commitment is checked
    // again here against a fresh full verification under the same locks.
    ensure!(
        record::within(issued, started) && record::approval(&plan, issued)? == token,
        Problem::Changed
    );
    let marker = Marker {
        schema: record::SCHEMA.to_owned(),
        repository: REPOSITORY.to_owned(),
        origin,
        generation: job.generation.clone(),
        config: record::config(&generation.tree)?,
        tree,
        files: generation.files,
        bytes: generation.bytes,
        snapshots: generation.snapshots,
        snapshot: snapshot.to_owned(),
        slot,
        profile,
        live: live_path,
        owner,
        bundle,
        wrapper: (0, 0),
        root: (0, 0),
        checksum: String::new(),
    };
    checkpoint(&cancel)?;
    admit()?;
    // A destination name may become free again. Fence an approval in the local
    // profile before staging, even if the eventual result cannot be confirmed.
    crate::assistant::reserve_preview(&format!("schedule-freeze-v1:{token}"))
        .map_err(|_| Problem::Consent)?;
    // Never delete staging evidence on any failure.
    let pending = format!("rpool-incomplete-{}", crate::monitor::registry::new_id());
    let stage = parent.create_child(&pending).map_err(partial)?;
    let marker = fill(&job, &live, &stage, &generation, marker).map_err(partial)?;
    restore::finalize(&parent, &stage, &pending, &leaf).map_err(|problem| {
        if problem == Problem::Unconfirmed {
            Stop::Unconfirmed
        } else {
            Stop::Partial
        }
    })?;
    installed(&parent, &leaf, &marker, &generation.tree, &job, &cancel)
        .map_err(|_| Stop::Unconfirmed)?;
    Ok(summary("frozen", slot, &generation, None))
}

/// Preview (no confirmation, no writes) or freeze one reconciled scheduled
/// slot to the NEW wrapper `to`. The confirmation is the preview approval,
/// valid for at most 15 minutes and bound to the generation, full tree, ID,
/// slot, profile, owner, exact paths and destination parent identity.
pub(in crate::protection::restic) fn prepare(
    repo: &Path,
    slot: u64,
    snapshot: &str,
    to: &Path,
    confirmation: Option<&str>,
) -> Result<Value> {
    ensure!(super::ENABLED, Problem::Disabled);
    let confirm = match confirmation {
        Some(token) => {
            let issued = record::issued(token)
                .ok()
                .filter(|issued| record::within(*issued, now_unix()))
                .ok_or(Problem::Consent)?;
            Some((token, issued))
        }
        None => None,
    };
    ensure!(object_id(snapshot), Problem::Consent);
    run(repo, slot, snapshot, to, confirm).map_err(public)
}

/// Holds the originating journal owner lock for the whole delivery. The
/// obsolete live generation is never read or required; later saves are fine.
pub(in crate::protection::restic) struct Guard {
    /// Originating owner lock, released only when the send completes.
    _job: Journal,
    /// Pinned wrapper holding the checked marker.
    _wrapper: LocalRoot,
}

/// Full marker, wrapper, selection and originating owner checks.
fn admit(root: &LocalRoot, snapshot: &str, tree: &Tree) -> Result<Guard> {
    ensure!(object_id(snapshot), "snapshot");
    root.check_path()?;
    safe::owner_only(root.directory(), true)?;
    let wrapper = safe::directory(root.path().parent().context("wrapper")?)?;
    entries(&wrapper)?;
    let marker = read_marker(&wrapper)?;
    let current = safe::child(&wrapper, REPOSITORY)?;
    let id = identity(root.directory())?;
    ensure!(
        root.path() == wrapper.path().join(REPOSITORY)
            && identity(current.directory())? == id
            && marker.root == id
            && marker.wrapper == identity(wrapper.directory())?
            && wrapper.path().to_str() == Some(marker.bundle.as_str())
            && marker.covers(snapshot, tree)?,
        "frozen selection"
    );
    let job = Journal::open(Path::new(&marker.live), true)?;
    ensure!(
        job.binding_id() == marker.owner
            && job.policy.profile() == marker.profile
            && super::profile()? == marker.profile
            && job.time.last_saved_slot.is_some_and(|s| s >= marker.slot),
        "originating job"
    );
    job.check_witness(marker.slot, &marker.generation, &marker.snapshot)?;
    ensure!(read_marker(&wrapper)? == marker, "marker changed");
    entries(&wrapper)?;
    root.check_path()?;
    Ok(Guard {
        _job: job,
        _wrapper: wrapper,
    })
}

/// `None` for an ordinary repository root. A reserved leaf or sibling marker
/// requires a scheduler build and an intact, matching wrapper; the returned
/// guard must outlive the entire send. The caller already holds the frozen
/// repository's config try-lock; this only try-locks the originating journal.
pub(in crate::protection::restic) fn guard(
    root: &LocalRoot,
    snapshot: &str,
    tree: &Tree,
) -> Result<Option<Guard>> {
    let leaf = root.path().file_name().and_then(|n| n.to_str());
    let wrapper = root.path().parent().ok_or(Stop::Marker)?;
    let marked = safe::metadata(&wrapper.join(MARKER))
        .map_err(|_| Stop::Marker)?
        .is_some();
    if !record::reserved(leaf, marked) {
        return Ok(None);
    }
    ensure!(super::ENABLED, Problem::Disabled);
    admit(root, snapshot, tree)
        .map(Some)
        .map_err(|_| Stop::Marker.into())
}
