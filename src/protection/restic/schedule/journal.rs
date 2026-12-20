//! Private, bounded checkpoint journal. The policy inode is the long-lived
//! owner lock, never the state inode which changes at every atomic commit.
use super::policy::{parent, Policy};
use super::state::Timeline;
use super::write_error;
use crate::backup::transfer::space;
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::ffi::CString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;

/// One reserved sibling, independent of the repository's leaf spelling.
pub(super) const DIRECTORY: &str = "rpool-restic-schedule-v1";
/// Immutable grant and lock inode.
const POLICY: &str = "policy";
/// Last committed state.
const STATE: &str = "state";
/// Never reuse an interrupted staging entry.
const PENDING: &str = "pending";
/// Maximum encoded bytes for any journal entry.
const LIMIT: usize = 64 * 1024;

/// Self-contained latest checkpoint. Only the timeline may be displayed.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    /// Progress and durable alerts.
    timeline: Timeline,
    /// Last accepted repository observation.
    generation: String,
    /// Commitment to the policy, identities and this checkpoint.
    checksum: String,
}

/// Integrity against accidental corruption/mix-ups, not authentication against
/// the account owner. Do not accept a policy replacement with identical text.
fn binding(dir: &LocalRoot, lock: &File, policy: &[u8]) -> Result<blake3::Hash> {
    let mut h = blake3::Hasher::new_derive_key("RPool restic scheduler v1");
    for file in [dir.directory(), lock] {
        let (device, node) = identity(file)?;
        h.update(&device.to_le_bytes());
        h.update(&node.to_le_bytes());
    }
    Ok(h.update(policy).finalize())
}

/// Canonical serialization prevents ambiguous field boundaries.
pub(super) fn checksum(key: blake3::Hash, time: &Timeline, generation: &str) -> Result<String> {
    let mut h = blake3::Hasher::new();
    h.update(key.as_bytes());
    h.update(&serde_json::to_vec(&(time, generation))?);
    Ok(h.finalize().to_hex().to_string())
}

/// Return the verified handle alongside its bounded contents.
fn read(dir: &LocalRoot, name: &str) -> Result<(File, Vec<u8>)> {
    dir.check_path()?;
    safe::owner_only(dir.directory(), true)?;
    let file = safe::file(dir, name)?.context("missing job entry")?;
    safe::owner_only(&file, false)?;
    let mut bytes = Vec::new();
    (&file).take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!((1..=LIMIT).contains(&bytes.len()), "job entry size");
    Ok((file, bytes))
}

/// Exclusive, owner-only creation relative to a pinned directory.
fn create(dir: &LocalRoot, name: &str, bytes: &[u8]) -> Result<File> {
    ensure!((1..=LIMIT).contains(&bytes.len()), "job entry size");
    dir.check_path()?;
    safe::owner_only(dir.directory(), true)?;
    let leaf = CString::new(name)?;
    // SAFETY: live pinned directory, constant single component and creation mode.
    let fd = unsafe {
        libc::openat(
            dir.directory().as_raw_fd(),
            leaf.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd == -1 {
        return Err(write_error::journal(std::io::Error::last_os_error()));
    }
    // SAFETY: openat returned a fresh owned descriptor.
    let mut file = unsafe { File::from_raw_fd(fd) };
    safe::owner_only(&file, false)?;
    file.write_all(bytes).map_err(write_error::journal)?;
    file.sync_all().map_err(write_error::journal)?;
    Ok(file)
}

/// Require directory metadata persistence before advancing the protocol.
fn sync(dir: &LocalRoot) -> Result<()> {
    // SAFETY: the directory guard holds the fd through this call.
    if unsafe { libc::fsync(dir.directory().as_raw_fd()) } != 0 {
        return Err(write_error::journal(std::io::Error::last_os_error()));
    }
    Ok(())
}

/// One observer or exclusive owner. The policy handle lives across sleeps.
pub(super) struct Journal {
    /// Validated standing grant.
    pub policy: Policy,
    /// In-memory transitions committed at each boundary.
    pub time: Timeline,
    /// Last accepted repository metadata fingerprint.
    pub generation: String,
    /// Pinned private directory outside the source and repository.
    dir: LocalRoot,
    /// The immutable file handle, exclusively locked for owners.
    lock: File,
    /// Unkeyed commitment to this precise policy and its location.
    key: blake3::Hash,
    /// Last observed bytes; absent only during initial creation.
    previous: Option<Vec<u8>>,
    /// Observers never publish state.
    owner: bool,
}

impl Journal {
    /// Local policy and directory identity, not a signing key or a grant.
    pub fn binding_id(&self) -> String {
        blake3::hash(self.key.as_bytes()).to_hex().to_string()
    }

    /// Keep the v1 checkpoint byte-compatible. No raw ID or ticket in the journal.
    fn saved_digest(&self, slot: u64, generation: &str, snapshot: &str) -> Result<String> {
        ensure!(
            slot != 0 && super::super::report::object_id(snapshot),
            "invalid save selection"
        );
        let data = serde_json::to_vec(&(
            "rpool.schedule.saved.v1",
            self.binding_id(),
            slot,
            generation,
            snapshot,
        ))?;
        Ok(blake3::hash(&data).to_hex().to_string())
    }

    /// Persist the per-slot witness before completing the checkpoint. Failure or
    /// interruption leaves intent or an explicit hold, not approval to replay.
    pub fn record_saved(&self, generation: &str, snapshot: &str) -> Result<()> {
        ensure!(
            self.owner && self.time.phase == super::state::Phase::Intent,
            "no local intent"
        );
        self.verify()?;
        let slot = self.time.last_attempt_slot.context("missing slot")?;
        let name = format!("save-{slot:016x}.pin");
        let expected = self.saved_digest(slot, generation, snapshot)?;
        let created = create(&self.dir, &name, expected.as_bytes())?;
        sync(&self.dir)?;
        let (file, actual) = read(&self.dir, &name)?;
        ensure!(
            identity(&file)? == identity(&created)? && actual == expected.as_bytes(),
            "save witness changed"
        );
        self.verify()
    }

    /// Old slots lacking a witness are observable but never exportable by guess.
    pub fn check_saved(&self, slot: u64, snapshot: &str) -> Result<()> {
        self.verify()?;
        ensure!(
            self.owner
                && self.time.phase == super::state::Phase::Ready
                && self.time.last_attempt_slot == Some(slot)
                && self.time.last_saved_slot == Some(slot),
            "expected the last completed slot"
        );
        self.check_witness(slot, &self.generation, snapshot)
    }

    /// Revalidate a previously frozen slot without requiring its old live files.
    pub fn check_witness(&self, slot: u64, generation: &str, snapshot: &str) -> Result<()> {
        self.verify()?;
        ensure!(
            self.owner && self.time.last_saved_slot.is_some_and(|saved| saved >= slot),
            "missing completed slot"
        );
        let (_, got) = read(&self.dir, &format!("save-{slot:016x}.pin"))?;
        ensure!(
            got == self.saved_digest(slot, generation, snapshot)?.as_bytes(),
            "saved selection mismatch"
        );
        Ok(())
    }

    /// Pre-intent preflight only. Never called by `commit`, `record_saved` or
    /// any step after durable intent, which must always attempt persistence.
    pub fn room(&self) -> std::result::Result<(), space::Fault> {
        space::journal(&self.dir)
    }

    /// Create once; no opening, resetting or repairing an existing job.
    pub fn enrol(policy: Policy, time: Timeline, generation: String) -> Result<Self> {
        let base = parent(&policy.repo)?;
        // A torn first checkpoint could never be reset, so refuse beforehand.
        space::journal(&base).map_err(super::super::Problem::Space)?;
        // Atomic create-only. Crashed/incomplete enrolments are never reset.
        let dir = base.create_child(DIRECTORY)?;
        sync(&base)?;
        let bytes = serde_json::to_vec(&policy)?;
        let lock = create(&dir, POLICY, &bytes)?;
        lock.try_lock().map_err(|_| anyhow::anyhow!("busy"))?;
        sync(&dir)?;
        let key = binding(&dir, &lock, &bytes)?;
        let mut job = Self {
            policy,
            time,
            generation,
            dir,
            lock,
            key,
            previous: None,
            owner: true,
        };
        job.commit()?;
        Ok(job)
    }

    /// Acquire ownership before loading mutable progress for a worker.
    pub fn open(repo: &Path, owner: bool) -> Result<Self> {
        let dir = safe::child(&parent(repo)?, DIRECTORY)?;
        let (lock, bytes) = read(&dir, POLICY)?;
        if owner {
            lock.try_lock().map_err(|_| anyhow::anyhow!("busy"))?;
        }
        let key = binding(&dir, &lock, &bytes)?;
        let policy: Policy = serde_json::from_slice(&bytes)?;
        policy.validate(repo)?;
        let (_, previous) = read(&dir, STATE)?;
        let state: Checkpoint = serde_json::from_slice(&previous)?;
        ensure!(
            state.checksum == checksum(key, &state.timeline, &state.generation)?,
            "invalid job checkpoint"
        );
        let job = Self {
            policy,
            time: state.timeline,
            generation: state.generation,
            dir,
            lock,
            key,
            previous: Some(previous),
            owner,
        };
        job.verify()?;
        Ok(job)
    }

    /// Check the lock name, immutable policy, and previous state on every
    /// heartbeat. Reject a torn pending write or rollback observed while live.
    pub fn verify(&self) -> Result<()> {
        let (file, bytes) = read(&self.dir, POLICY)?;
        ensure!(
            identity(&file)? == identity(&self.lock)?
                && binding(&self.dir, &file, &bytes)? == self.key
                && safe::metadata(&self.dir.path().join(PENDING))?.is_none(),
            "changed job or interrupted update"
        );
        if let Some(previous) = &self.previous {
            ensure!(&read(&self.dir, STATE)?.1 == previous, "changed state");
        } else {
            ensure!(
                safe::metadata(&self.dir.path().join(STATE))?.is_none(),
                "existing state"
            );
        }
        Ok(())
    }

    /// Publish the next checkpoint atomically and require durable read-back.
    pub fn commit(&mut self) -> Result<()> {
        ensure!(self.owner, "observer cannot write");
        self.verify()?;
        let bytes = serde_json::to_vec(&Checkpoint {
            timeline: self.time.clone(),
            generation: self.generation.clone(),
            checksum: checksum(self.key, &self.time, &self.generation)?,
        })?;
        let pending = create(&self.dir, PENDING, &bytes)?;
        sync(&self.dir)?;
        let (staged, actual) = read(&self.dir, PENDING)?;
        ensure!(
            identity(&pending)? == identity(&staged)? && actual == bytes,
            "staging"
        );
        let fd = self.dir.directory().as_raw_fd();
        let from = CString::new(PENDING)?;
        let to = CString::new(STATE)?;
        // SAFETY: both fixed names are terminated, with the same live dirfd.
        if unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) } != 0 {
            return Err(write_error::journal(std::io::Error::last_os_error()));
        }
        sync(&self.dir)?;
        #[cfg(target_os = "macos")]
        pending.sync_all().map_err(write_error::journal)?;
        self.previous = Some(bytes);
        self.verify()
    }
}
