//! Per-pool/NAME execution journal. A set lock serializes activation and
//! updates. Each run has its own state and sidecars; the current pointer is
//! changed only after the first state of a new generation is durable.

use super::model::{self, Entry, INDEX_LIMIT};
use crate::drive_history::export_local::{identity, LocalRoot};
use anyhow::{bail, ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Component, Path};
use std::sync::Mutex;

const JOURNALS: &str = "backup-runs-v1";
/// Transfer plans never share a pointer or sidecars with native backup jobs.
const TRANSFERS: &str = "transfer-runs-v1";
const LOCK: &str = "set.lock";
const CURRENT: &str = "current.json";
/// Separate evidence. Retiring never rewrites an old plan as completed.
const RETIRED: &str = "retired-v1.json";
const STATE: &str = "state.json";
const STATE_LIMIT: u64 = 2 * INDEX_LIMIT;

mod inspect;

/// A local snapshot, not live progress. Never initializes a profile, set,
/// lock or generation, or reads through an active writer's lock.
pub(super) fn inspect_current(pool: &str, job: &str) -> Result<Option<State>> {
    inspect::read_in(&crate::config::app_config_dir()?, pool, job)
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub version: u32,
    pub id: String,
    pub source_identity: (u64, u64),
    pub policy: String,
    pub tree_hash: String,
    pub entries: BTreeMap<String, Entry>,
    pub completed: bool,
    pub reused_files: usize,
    /// Absent in native journals; present only in the isolated transfer namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer: Option<Delivery>,
}

/// Approval frozen before returning from plan, with a write-ahead dispatch bit.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Delivery {
    /// Non-secret plan token, compared with the independently held copy.
    pub ticket: String,
    /// Set before attempting a write; only explicit resume can proceed thereafter.
    pub dispatched: bool,
}

impl State {
    fn validate(&self, job: &str) -> Result<()> {
        ensure!(
            match &self.transfer {
                Some(delivery) =>
                    model::transfer_job(job)
                        && self.version == 2
                        && (!self.completed || delivery.dispatched),
                None => !model::transfer_job(job),
            },
            "backup journal namespace mismatch"
        );
        ensure!(
            matches!(self.version, 1 | 2),
            "unsupported backup run journal version"
        );
        ensure!(
            model::snapshot_id(job, &self.id),
            "invalid backup run snapshot ID"
        );
        Ok(())
    }
}

/// Immutable portion of the state after the first save. A failed publication
/// can have taken effect; require reopening this run before any further use.
#[derive(Default)]
struct Phase {
    header: Option<(String, String, String)>,
    completed: bool,
    failed: bool,
}

impl Phase {
    fn record(state: &State) -> Self {
        Self {
            header: Some((
                state.id.clone(),
                state.policy.clone(),
                state.tree_hash.clone(),
            )),
            completed: state.completed,
            failed: false,
        }
    }

    fn check(&self, state: &State) -> Result<()> {
        if let Some((id, policy, tree)) = &self.header {
            ensure!(
                id == &state.id && policy == &state.policy && tree == &state.tree_hash,
                "backup run identity, policy or source tree changed"
            );
        }
        Ok(())
    }
}

pub(super) struct Run {
    dir: LocalRoot,
    set: LocalRoot,
    _ancestors: [LocalRoot; 3],
    lock: File,
    job: String,
    generation: String,
    source_identity: (u64, u64),
    phase: Mutex<Phase>,
}

#[derive(Clone, Copy, PartialEq)]
enum Opening {
    Create,
    Resume,
    Scheduled,
    /// Reopen an unfinished transfer or plan a fresh run.
    TransferPlan,
    /// Dispatch and resume may only open an existing plan.
    TransferExisting,
}

// Encode the exact resolved label, not a provider path or case-folded name.
fn pool_dir(pool: &str) -> String {
    format!("pool-{}", blake3::hash(pool.as_bytes()).to_hex())
}

fn current(set: &LocalRoot, job: &str) -> Result<Option<(String, LocalRoot, State)>> {
    let Some(name) = read_json::<String>(set, CURRENT, 128)? else {
        return Ok(None);
    };
    ensure!(generation_name(&name), "invalid backup run generation name");
    let dir = child(set, &name)?.context("active backup run directory is missing")?;
    let state: State =
        read_json(&dir, STATE, STATE_LIMIT)?.context("active backup run state is missing")?;
    state.validate(job)?;
    Ok(Some((name, dir, state)))
}

impl Run {
    pub(super) fn open(root: &LocalRoot, pool: &str, job: &str, resume: bool) -> Result<Self> {
        let config = crate::config::app_config_dir()?;
        Self::open_in(root, &config, pool, job, resume)
    }

    fn open_in(
        root: &LocalRoot,
        config: &Path,
        pool: &str,
        job: &str,
        resume: bool,
    ) -> Result<Self> {
        let mode = if resume {
            Opening::Resume
        } else {
            Opening::Create
        };
        Self::open_mode(root, config, pool, job, mode)
    }

    /// Always open the current run if present, even when completed. The
    /// caller must verify its binding and time before advancing under lock.
    pub(super) fn open_scheduled(root: &LocalRoot, pool: &str, job: &str) -> Result<Self> {
        let config = crate::config::app_config_dir()?;
        Self::open_mode(root, &config, pool, job, Opening::Scheduled)
    }

    /// Lock the dedicated transfer set. Only an explicit plan may allocate a run.
    pub(super) fn open_transfer(
        root: &LocalRoot,
        pool: &str,
        job: &str,
        planning: bool,
    ) -> Result<Self> {
        let mode = if planning {
            Opening::TransferPlan
        } else {
            Opening::TransferExisting
        };
        Self::open_mode(root, &crate::config::app_config_dir()?, pool, job, mode)
    }

    fn open_mode(
        root: &LocalRoot,
        config: &Path,
        pool: &str,
        job: &str,
        mode: Opening,
    ) -> Result<Self> {
        let resume = matches!(mode, Opening::Resume | Opening::TransferExisting);
        let scope = if matches!(mode, Opening::TransferPlan | Opening::TransferExisting) {
            ensure!(model::transfer_job(job), "invalid transfer job");
            TRANSFERS
        } else {
            model::check_job(job)?;
            JOURNALS
        };
        root.check_path()?;
        let source_identity = identity(root.directory())?;
        let config = open_config(config)?;
        let pool_dir = pool_dir(pool);
        let job_dir = format!("job-{job}");
        let journals = set_child(&config, scope, resume)?;
        let pool = set_child(&journals, &pool_dir, resume)?;
        let set = set_child(&pool, &job_dir, resume)?;
        let lock = lock_set(&set, resume)?;
        let previous = current(&set, job)?;
        if let Some((_, dir, _)) = &previous {
            disk::sync_dir(dir)?;
        }
        let retired = match (&previous, scope == TRANSFERS) {
            (Some((_, dir, state)), true) => is_retired(dir, state)?,
            _ => false,
        };
        ensure!(
            !retired || mode == Opening::TransferPlan,
            "transfer plan was retired"
        );
        let scheduled = mode == Opening::Scheduled;
        // Replanning reopens only the identical unfinished, unretired plan.
        let pending = mode == Opening::TransferPlan
            && !retired
            && previous
                .as_ref()
                .is_some_and(|(_, _, state)| !state.completed);
        let (generation, dir, phase) = if resume || pending || (scheduled && previous.is_some()) {
            let (generation, dir, state) = previous.context("no backup run to resume")?;
            ensure!(
                state.source_identity == source_identity,
                "backup run belongs to a different source folder"
            );
            (generation, dir, Phase::record(&state))
        } else {
            ensure!(
                previous
                    .as_ref()
                    .is_none_or(|(_, _, state)| state.completed || retired),
                "an unfinished backup run exists; use backup resume"
            );
            match previous {
                None => check_unpublished(&set)?,
                Some((_, _, state)) if state.version == 2 => {
                    state.validate_strict(job)?;
                }
                _ => (),
            }
            new_generation(&set)?
        };
        root.check_path()?;
        Ok(Self {
            dir,
            set,
            _ancestors: [pool, journals, config],
            lock,
            job: job.to_owned(),
            generation,
            source_identity,
            phase: Mutex::new(phase),
        })
    }

    /// Consume the verified, completed handle without releasing its set lock.
    /// CURRENT remains unchanged until the successor's first successful save.
    pub(super) fn advance(mut self) -> Result<Self> {
        {
            let phase = self
                .phase
                .lock()
                .map_err(|_| anyhow::anyhow!("backup run journal lock poisoned"))?;
            self.check(&phase)?;
            ensure!(phase.completed, "cannot advance an unfinished backup run");
        }
        let (generation, dir, phase) = new_generation(&self.set)?;
        self.generation = generation;
        self.dir = dir;
        self.phase = Mutex::new(phase);
        Ok(self)
    }

    /// The pinned generation folder. Save the initial state successfully
    /// before creating sidecars or starting remote work in this generation.
    pub(super) fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Mark only a never-dispatched generation. The set remains locked through sync.
    pub(super) fn retire(self, ticket: &str) -> Result<()> {
        let state = self.load()?.context("no active plan")?;
        let delivery = state.transfer.as_ref().context("not a transfer")?;
        ensure!(
            !state.completed && !delivery.dispatched && delivery.ticket == ticket,
            "only an exact, never-sent plan can be retired"
        );
        ensure!(!is_retired(&self.dir, &state)?, "already retired");
        let digest = blake3::hash(ticket.as_bytes()).to_hex().to_string();
        write_bytes(&self.dir, RETIRED, &serde_json::to_vec(&digest)?)?;
        ensure!(is_retired(&self.dir, &state)?, "retirement not confirmed");
        check_lock(&self.set, &self.lock)
    }

    pub(super) fn load(&self) -> Result<Option<State>> {
        let phase = self
            .phase
            .lock()
            .map_err(|_| anyhow::anyhow!("backup run journal lock poisoned"))?;
        self.check(&phase)?;
        let state: Option<State> = read_json(&self.dir, STATE, STATE_LIMIT)?;
        ensure!(
            state.is_some() == phase.header.is_some(),
            "backup run journal disappeared or changed"
        );
        if let Some(state) = &state {
            self.validate(state)?;
            phase.check(state)?;
            ensure!(
                state.completed == phase.completed,
                "backup run completion changed"
            );
        }
        Ok(state)
    }

    pub(super) fn save(&self, state: &State) -> Result<()> {
        let mut phase = self
            .phase
            .lock()
            .map_err(|_| anyhow::anyhow!("backup run journal lock poisoned"))?;
        self.check(&phase)?;
        ensure!(!phase.completed, "completed backup run state is immutable");
        self.validate(state)?;
        phase.check(state)?;
        let bytes = serde_json::to_vec(state)?;
        ensure!(
            bytes.len() as u64 <= STATE_LIMIT,
            "backup run journal exceeds size limit"
        );
        // If a replace succeeded but a later flush failed, its outcome is not
        // safe to infer in this handle. The next open reads what survived.
        phase.failed = true;
        write_bytes(&self.dir, STATE, &bytes)?;
        if phase.header.is_none() {
            write_bytes(&self.set, CURRENT, &serde_json::to_vec(&self.generation)?)?;
        }
        *phase = Phase::record(state);
        Ok(())
    }

    fn check(&self, phase: &Phase) -> Result<()> {
        ensure!(
            !phase.failed,
            "backup run publication not confirmed; reopen the journal"
        );
        self.dir.check_path()?;
        check_lock(&self.set, &self.lock)
    }

    fn validate(&self, state: &State) -> Result<()> {
        state.validate(&self.job)?;
        ensure!(
            state.source_identity == self.source_identity,
            "backup run belongs to a different source folder"
        );
        Ok(())
    }
}

fn is_retired(dir: &LocalRoot, state: &State) -> Result<bool> {
    let Some(pin) = read_json::<String>(dir, RETIRED, 96)? else {
        return Ok(false);
    };
    let delivery = state.transfer.as_ref().context("missing transfer record")?;
    ensure!(
        !state.completed
            && !delivery.dispatched
            && blake3::hash(delivery.ticket.as_bytes()).to_hex().as_str() == pin,
        "ambiguous transfer retirement"
    );
    Ok(true)
}

/// Read existing transfer sets only. The caller holds the repository config
/// inode lock shared with plan/send/resume. No new run, lock file or pointer
/// is created here. Unknown state blocks local capture rather than changing a
/// generation whose delivery might still need reconciliation.
pub(super) fn allow_capture(root: &LocalRoot, config: &Path) -> Result<()> {
    let config = open_config(config)?;
    let Some(runs) = child(&config, TRANSFERS)? else {
        return Ok(());
    };
    let source = identity(root.directory())?;
    let mut examined = 0usize;
    for (i, item) in fs::read_dir(runs.path())?.enumerate() {
        ensure!(i < 256, "transfer pool budget exceeded");
        let name = item?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid pool directory"))?;
        ensure!(
            name.strip_prefix("pool-").is_some_and(digest),
            "invalid pool directory"
        );
        let pool = child(&runs, &name)?.context("missing transfer pool")?;
        for entry in fs::read_dir(pool.path())? {
            examined += 1;
            ensure!(examined <= 1024, "transfer job budget exceeded");
            let name = entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid job directory"))?;
            let job = name
                .strip_prefix("job-")
                .filter(|j| model::transfer_job(j))
                .context("invalid transfer job")?;
            let set = child(&pool, &name)?.context("missing transfer job")?;
            let lock = lock_set(&set, true)?;
            match current(&set, job)? {
                Some((_, dir, state)) => {
                    let retired = is_retired(&dir, &state)?;
                    ensure!(
                        state.source_identity != source || state.completed || retired,
                        "unfinished delivery: reconcile or retire its unsent plan first"
                    );
                    dir.check_path()?;
                }
                None => check_unpublished(&set)?,
            }
            check_lock(&set, &lock)?;
        }
        pool.check_path()?;
    }
    runs.check_path()?;
    config.check_path()?;
    root.check_path()
}

fn new_generation(set: &LocalRoot) -> Result<(String, LocalRoot, Phase)> {
    let name = format!("run-{}", crate::mount::namespace::random_id()?);
    let dir = create_child(set, &name)?;
    Ok((name, dir, Phase::default()))
}

/// No CURRENT: an empty generation can remain after a failed initial scan or
/// plan. Anything else might be a lost pointer to a dispatched run. Never
/// select a generation by directory order or infer completion from sidecars.
fn check_unpublished(set: &LocalRoot) -> Result<()> {
    const AMBIGUOUS: &str = "backup journal has records but no current run; not starting a new run";
    set.check_path()?;
    for item in fs::read_dir(set.path())? {
        let name = item?.file_name();
        if name == LOCK {
            continue;
        }
        let name = name
            .to_str()
            .filter(|s| generation_name(s))
            .context(AMBIGUOUS)?;
        let dir = child(set, name)?.context(AMBIGUOUS)?;
        ensure!(fs::read_dir(dir.path())?.next().is_none(), "{AMBIGUOUS}");
        dir.check_path()?;
    }
    set.check_path()
}

fn generation_name(name: &str) -> bool {
    name.strip_prefix("run-").is_some_and(digest)
}

fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn open_config(path: &Path) -> Result<LocalRoot> {
    ensure!(
        path.is_absolute()
            && path
                .components()
                .all(|c| !matches!(c, Component::ParentDir)),
        "backup run configuration folder must be absolute without '..'"
    );
    let path = path.components().collect::<std::path::PathBuf>();
    let check = || -> Result<()> {
        for ancestor in path.ancestors() {
            let metadata = fs::symlink_metadata(ancestor)?;
            ensure!(
                metadata.is_dir() && !disk::is_link(&metadata),
                "backup run configuration path contains a link or junction"
            );
        }
        Ok(())
    };
    check()?;
    let root = LocalRoot::open(&path).context("open local configuration folder for backup runs")?;
    check()?;
    let seen = LocalRoot::open(&path)?;
    ensure!(
        identity(root.directory())? == identity(seen.directory())?,
        "configuration folder changed"
    );
    Ok(root)
}

fn create_child(parent: &LocalRoot, name: &str) -> Result<LocalRoot> {
    let dir = parent.create_child(name)?;
    disk::verify_private(dir.directory(), Access::Directory)?;
    disk::sync_dir(parent)?;
    Ok(dir)
}

fn child(parent: &LocalRoot, name: &str) -> Result<Option<LocalRoot>> {
    parent.check_path()?;
    let Some(pinned) = open_optional(parent, name, Access::Directory)? else {
        return Ok(None);
    };
    let dir = LocalRoot::open(&parent.path().join(name))?;
    ensure!(
        identity(&pinned)? == identity(dir.directory())?,
        "backup run directory changed"
    );
    Ok(Some(dir))
}

fn set_child(parent: &LocalRoot, name: &str, resume: bool) -> Result<LocalRoot> {
    let dir = match child(parent, name)? {
        Some(dir) => dir,
        None => {
            ensure!(!resume, "no backup run to resume");
            match parent.create_child(name) {
                Ok(dir) => {
                    disk::verify_private(dir.directory(), Access::Directory)?;
                    dir
                }
                Err(error) if io_kind(&error) == Some(io::ErrorKind::AlreadyExists) => {
                    child(parent, name)?.context("backup run directory disappeared")?
                }
                Err(error) => return Err(error),
            }
        }
    };
    // A concurrent initializer may have created this child but not synced it.
    disk::sync_dir(parent)?;
    Ok(dir)
}

#[derive(Clone, Copy)]
enum Access {
    Directory,
    Read,
    Lock,
    New,
}

fn open_optional(parent: &LocalRoot, name: &str, access: Access) -> Result<Option<File>> {
    match disk::open(parent, name, access) {
        Ok(file) => {
            disk::verify_private(&file, access)?;
            ensure!(
                identity(&file)?.0 == identity(parent.directory())?.0,
                "backup run entry crosses a filesystem boundary"
            );
            Ok(Some(file))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("open backup run entry {name}")),
    }
}

fn io_kind(error: &anyhow::Error) -> Option<io::ErrorKind> {
    error.downcast_ref::<io::Error>().map(io::Error::kind)
}

// Dispatch markers live alongside STATE and use the same pinned directory,
// no-follow opens, owner/ACL, type, link-count and volume checks.
pub(super) fn receipt_directory(path: &Path) -> Result<LocalRoot> {
    let parent = LocalRoot::open(path.parent().context("missing backup receipt parent")?)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid backup receipt directory")?;
    child(&parent, name)?.context("missing backup receipt directory")
}

pub(super) fn receipt_file(dir: &LocalRoot, name: &str) -> Result<Option<File>> {
    ensure!(
        name.strip_suffix(".json").is_some_and(digest),
        "invalid backup receipt name"
    );
    dir.check_path()?;
    let file = open_optional(dir, name, Access::Read)?;
    dir.check_path()?;
    Ok(file)
}

pub(super) fn receipt_temp(dir: &LocalRoot) -> Result<tempfile::NamedTempFile> {
    dir.check_path()?;
    let name = format!("tmp-{}", crate::mount::namespace::random_id()?);
    let file = disk::open(dir, &name, Access::New)?;
    let path = tempfile::TempPath::try_from_path(dir.path().join(name))?;
    let temp = tempfile::NamedTempFile::from_parts(file, path);
    disk::verify_private(temp.as_file(), Access::New)?;
    Ok(temp)
}

fn lock_set(set: &LocalRoot, resume: bool) -> Result<File> {
    let lock = match open_optional(set, LOCK, Access::Lock)? {
        Some(file) => file,
        None => {
            ensure!(!resume, "no backup run to resume (set lock is missing)");
            // Never replace the lock for a set that already had published state.
            // A concurrent first initializer can create the lock and publish
            // in this interval; in that case reopen its existing lock.
            if open_optional(set, CURRENT, Access::Read)?.is_none() {
                check_unpublished(set)?;
                match disk::open(set, LOCK, Access::New) {
                    Ok(file) => {
                        disk::verify_private(&file, Access::New)?;
                        file
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        open_optional(set, LOCK, Access::Lock)?
                            .context("backup set lock disappeared")?
                    }
                    Err(e) => return Err(e).context("create backup set lock"),
                }
            } else {
                open_optional(set, LOCK, Access::Lock)?
                    .context("published backup set lock is missing")?
            }
        }
    };
    lock_result(lock.try_lock())?;
    check_lock(set, &lock)?;
    disk::sync_dir(set)?;
    Ok(lock)
}

fn lock_result(result: std::result::Result<(), TryLockError>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(TryLockError::WouldBlock) => bail!("backup set is already running"),
        Err(TryLockError::Error(error)) => Err(error).context("lock backup set"),
    }
}

fn check_lock(set: &LocalRoot, lock: &File) -> Result<()> {
    set.check_path()?;
    let seen = open_optional(set, LOCK, Access::Read)?.context("backup set lock disappeared")?;
    ensure!(
        identity(lock)? == identity(&seen)?,
        "backup set lock was replaced"
    );
    Ok(())
}

fn read_json<T: DeserializeOwned>(dir: &LocalRoot, name: &str, limit: u64) -> Result<Option<T>> {
    dir.check_path()?;
    let Some(file) = open_optional(dir, name, Access::Read)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "backup run entry {name} exceeds size limit"
    );
    let value = serde_json::from_slice(&bytes)
        .with_context(|| format!("invalid backup run entry {name}"))?;
    Ok(Some(value))
}

fn write_bytes(dir: &LocalRoot, name: &str, bytes: &[u8]) -> Result<()> {
    dir.check_path()?;
    let temporary = format!("tmp-{}", crate::mount::namespace::random_id()?);
    let mut file = disk::open(dir, &temporary, Access::New)
        .context("create private backup journal temporary")?;
    let result = (|| -> Result<()> {
        disk::verify_private(&file, Access::New)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(windows)]
        drop(file);
        dir.check_path()?;
        // Reject malformed existing objects (including links); never unlink
        // the old record as a fallback for failed replacement.
        drop(open_optional(dir, name, Access::Read)?);
        disk::replace(dir, &temporary, name)?;
        disk::sync_dir(dir)?;
        // Darwin fsync schedules metadata persistence; the open file handle
        // permits a device flush (F_FULLFSYNC) after that directory update.
        #[cfg(target_os = "macos")]
        file.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        disk::remove_temp(dir, &temporary);
    }
    result.with_context(|| format!("save backup run entry {name}"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod disk {
    use super::*;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::MetadataExt;

    fn leaf(name: &str) -> io::Result<CString> {
        CString::new(name).map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))
    }

    pub(super) fn open(dir: &LocalRoot, name: &str, access: Access) -> io::Result<File> {
        let name = leaf(name)?;
        let flags = match access {
            Access::Directory => libc::O_RDONLY | libc::O_DIRECTORY,
            Access::Read => libc::O_RDONLY,
            Access::Lock => libc::O_RDWR,
            Access::New => libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
        };
        // SAFETY: names are generated, terminated single components, and the pinned fd is live.
        let fd = unsafe {
            libc::openat(
                dir.directory().as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
                0o600 as libc::c_int,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a successful openat returns an owned descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn is_link(metadata: &Metadata) -> bool {
        metadata.file_type().is_symlink()
    }

    pub(super) fn verify_private(file: &File, access: Access) -> Result<()> {
        let md = file.metadata()?;
        let kind = if matches!(access, Access::Directory) {
            md.is_dir()
        } else {
            md.is_file() && md.nlink() == 1
        };
        // SAFETY: geteuid has no arguments.
        let user = unsafe { libc::geteuid() };
        ensure!(
            kind && md.uid() == user && md.mode() & 0o077 == 0,
            "backup run entry is not owner-only"
        );
        #[cfg(target_os = "macos")]
        verify_no_acl(file)?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn verify_no_acl(file: &File) -> Result<()> {
        use std::ffi::c_void;
        use std::ptr::null_mut;
        unsafe extern "C" {
            fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> *mut c_void;
            fn acl_get_entry(
                acl: *mut c_void,
                entry: libc::c_int,
                out: *mut *mut c_void,
            ) -> libc::c_int;
            fn acl_free(acl: *mut c_void) -> libc::c_int;
        }
        const EXTENDED: libc::c_int = 0x100;
        const FIRST: libc::c_int = 0;
        // SAFETY: the fd is pinned and the constant is Darwin ACL_TYPE_EXTENDED.
        let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), EXTENDED) };
        if acl.is_null() {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(libc::ENOENT | libc::ENOATTR) => Ok(()), // No extended ACL.
                _ => Err(error).context("read backup run entry ACL"),
            };
        }
        let mut entry = null_mut();
        // SAFETY: acl is owned here and entry is a writable out pointer.
        let result = unsafe { acl_get_entry(acl, FIRST, &mut entry) };
        let error = io::Error::last_os_error();
        // SAFETY: release the single owned ACL allocation.
        unsafe { acl_free(acl) };
        // The kernel supplied the ACL; an invalid FIRST index means zero entries.
        ensure!(
            result == -1 && error.raw_os_error() == Some(libc::EINVAL),
            "backup run entry has an extended ACL"
        );
        Ok(())
    }

    pub(super) fn sync_dir(dir: &LocalRoot) -> io::Result<()> {
        // SAFETY: fsync takes a live directory descriptor.
        if unsafe { libc::fsync(dir.directory().as_raw_fd()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn replace(dir: &LocalRoot, from: &str, to: &str) -> io::Result<()> {
        let (from, to) = (leaf(from)?, leaf(to)?);
        let fd = dir.directory().as_raw_fd();
        // SAFETY: one live pinned fd and two terminated names; renameat follows neither leaf.
        if unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn remove_temp(dir: &LocalRoot, name: &str) {
        if let Ok(name) = CString::new(name) {
            // SAFETY: live pinned fd and a generated name; unlinkat follows no link.
            unsafe { libc::unlinkat(dir.directory().as_raw_fd(), name.as_ptr(), 0) };
        }
    }
}

#[cfg(windows)]
mod disk {
    use super::*;
    use crate::drive_history::export_local::{create_windows_private_file_at, process_user_sid};
    use std::fs::OpenOptions;
    use std::os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    };
    use std::ptr::{addr_of_mut, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::{
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        *,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, MoveFileExW, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ, FILE_SHARE_WRITE, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    pub(super) fn open(dir: &LocalRoot, name: &str, access: Access) -> io::Result<File> {
        // Peer lock handles (including read-only inspection) must coexist
        // with a writer so LockFileEx, not sharing mode, decides contention.
        // Never share deletion. Refuse concurrent writers on record reads.
        let share_mode = match access {
            Access::Read if name != LOCK => FILE_SHARE_READ,
            Access::New if name != LOCK => 0,
            _ => FILE_SHARE_READ | FILE_SHARE_WRITE,
        };
        let flags = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS;
        let path = dir.path().join(name);
        let write = match access {
            Access::New => return create_windows_private_file_at(&path, share_mode, flags),
            Access::Lock => true,
            Access::Directory | Access::Read => false,
        };
        OpenOptions::new()
            .read(true)
            .write(write)
            .share_mode(share_mode)
            .custom_flags(flags)
            .open(path)
    }

    pub(super) fn is_link(metadata: &Metadata) -> bool {
        metadata.file_type().is_symlink()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    pub(super) fn verify_private(file: &File, access: Access) -> Result<()> {
        let md = file.metadata()?;
        let directory = matches!(access, Access::Directory);
        let kind = if directory { md.is_dir() } else { md.is_file() };
        ensure!(
            kind && !is_link(&md),
            "backup run entry is a link, junction or wrong type"
        );
        if !directory {
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: file owns the handle and info is a writable output.
            if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) } == 0 {
                return Err(io::Error::last_os_error().into());
            }
            ensure!(info.nNumberOfLinks == 1, "backup run file has hard links");
        }
        verify_acl(file, access)
    }

    struct Descriptor(PSECURITY_DESCRIPTOR);
    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: released exactly once with the required allocator.
            unsafe { LocalFree(self.0.cast()) };
        }
    }

    fn known_sid(kind: WELL_KNOWN_SID_TYPE) -> Result<[u32; 17]> {
        let mut sid = [0_u32; 17]; // SECURITY_MAX_SID_SIZE, suitably aligned.
        let mut size = std::mem::size_of_val(&sid) as u32;
        // SAFETY: sid points to size writable bytes and the SID is not domain-relative.
        if unsafe { CreateWellKnownSid(kind, null_mut(), sid.as_mut_ptr().cast(), &mut size) } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(sid)
    }

    fn verify_acl(file: &File, access: Access) -> Result<()> {
        let (mut owner, mut dacl, mut descriptor) = (null_mut(), null_mut(), null_mut());
        // SAFETY: outputs borrow the descriptor allocation, owned here on success.
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle().cast(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32)).context("read backup run ACL");
        }
        let descriptor = Descriptor(descriptor);
        ensure!(
            !owner.is_null() && !dacl.is_null(),
            "backup run entry lacks an owner-only ACL"
        );
        // Older files may inherit the protected parent ACL. Newly created
        // files must have their own protected DACL before first use.
        if matches!(access, Access::Directory | Access::New) {
            let (mut control, mut revision) = (0, 0);
            // SAFETY: the descriptor and both outputs are valid.
            if unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) }
                == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            ensure!(
                control & SE_DACL_PROTECTED != 0,
                "backup run entry inherits an untrusted ACL"
            );
        }
        let mut current = process_user_sid()?;
        // SAFETY: owner and current are valid SIDs for their owning buffers' lifetimes.
        ensure!(
            unsafe { EqualSid(owner, current.as_mut_ptr().cast()) } != 0,
            "backup run entry belongs to another user"
        );
        let mut system = known_sid(WinLocalSystemSid)?;
        let mut owner_rights = known_sid(WinCreatorOwnerRightsSid)?;
        let mut info = ACL_SIZE_INFORMATION::default();
        // SAFETY: dacl is inside the live descriptor and info is a sized output.
        if unsafe {
            GetAclInformation(
                dacl,
                addr_of_mut!(info).cast(),
                std::mem::size_of_val(&info) as u32,
                AclSizeInformation,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        for i in 0..info.AceCount {
            let mut ace = null_mut();
            // SAFETY: the ACL is live and ace is a writable out pointer.
            if unsafe { GetAce(dacl, i, &mut ace) } == 0 {
                return Err(io::Error::last_os_error().into());
            }
            // SAFETY: GetAce returned a pointer into the system descriptor.
            let header = unsafe { &*ace.cast::<ACE_HEADER>() };
            let sid_offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
            ensure!(
                header.AceType == 0 && usize::from(header.AceSize) >= sid_offset + 8,
                "backup run entry has an unexpected ACL entry"
            ); // ACCESS_ALLOWED_ACE_TYPE
            if matches!(access, Access::Directory) {
                let inherited = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
                ensure!(
                    u32::from(header.AceFlags) & inherited == inherited,
                    "backup run directory lacks private child inheritance"
                );
            }
            // SAFETY: the access-allowed layout and SID header fit within AceSize.
            let sid = unsafe { ace.cast::<u8>().add(sid_offset) };
            let subauthorities = unsafe { *sid.add(1) };
            ensure!(
                usize::from(header.AceSize) >= sid_offset + 8 + 4 * usize::from(subauthorities),
                "backup run entry has a malformed ACL SID"
            );
            // SAFETY: the SIDs and their backing buffers are live and bounded.
            let private = unsafe {
                IsValidSid(sid.cast()) != 0
                    && (EqualSid(sid.cast(), owner) != 0
                        || EqualSid(sid.cast(), owner_rights.as_mut_ptr().cast()) != 0
                        || EqualSid(sid.cast(), system.as_mut_ptr().cast()) != 0)
            };
            ensure!(private, "backup run entry grants access to another user");
        }
        Ok(())
    }

    pub(super) fn sync_dir(_: &LocalRoot) -> io::Result<()> {
        // Windows does not expose a regular user directory fsync equivalent.
        // Publication below uses a same-volume, write-through rename.
        Ok(())
    }

    pub(super) fn replace(dir: &LocalRoot, from: &str, to: &str) -> io::Result<()> {
        let wide = |name: &str| {
            dir.path()
                .join(name)
                .as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<u16>>()
        };
        let (from, to) = (wide(from), wide(to));
        // SAFETY: terminated paths under the live pinned directory. No copy fallback.
        if unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn remove_temp(dir: &LocalRoot, name: &str) {
        if dir.check_path().is_ok() {
            let _ = fs::remove_file(dir.path().join(name));
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod disk {
    use super::*;

    pub(super) fn open(_: &LocalRoot, _: &str, _: Access) -> io::Result<File> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub(super) fn is_link(md: &Metadata) -> bool {
        md.file_type().is_symlink()
    }
    pub(super) fn verify_private(_: &File, _: Access) -> Result<()> {
        bail!("backup journal unsupported")
    }
    pub(super) fn sync_dir(_: &LocalRoot) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub(super) fn replace(_: &LocalRoot, _: &str, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub(super) fn remove_temp(_: &LocalRoot, _: &str) {}
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const JOB: &str = "photos";

    fn fixture() -> (tempfile::TempDir, PathBuf, LocalRoot) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        let config = path.join("config");
        let source = path.join("source");
        fs::create_dir(&config).unwrap();
        fs::create_dir(&source).unwrap();
        (temp, config, LocalRoot::open(&source).unwrap())
    }

    fn state(root: &LocalRoot) -> State {
        State {
            version: 1,
            id: model::new_snapshot_id(JOB).unwrap(),
            source_identity: identity(root.directory()).unwrap(),
            policy: blake3::hash(b"policy").to_hex().to_string(),
            tree_hash: blake3::hash(b"{}").to_hex().to_string(),
            entries: BTreeMap::new(),
            completed: false,
            reused_files: 0,
            transfer: None,
        }
    }

    #[test]
    fn only_explicit_planning_can_start_an_isolated_transfer_generation() {
        let (_temp, config, root) = fixture();
        let job = format!("r3-{}", "a".repeat(32));
        let open = |mode| Run::open_mode(&root, &config, "pool", &job, mode);
        assert!(open(Opening::Create).is_err());
        assert!(open(Opening::TransferExisting).is_err());
        let run = open(Opening::TransferPlan).unwrap();
        assert!(run.path().starts_with(config.join(TRANSFERS)));
        let mut plan = state(&root);
        plan.id = model::new_snapshot_id(&job).unwrap();
        plan.version = 2;
        assert!(run.save(&plan).is_err());
        plan.transfer = Some(Delivery {
            ticket: "synthetic".into(),
            dispatched: false,
        });
        run.save(&plan).unwrap();
        let original = run.path().to_owned();
        assert!(open(Opening::TransferExisting).is_err());
        drop(run);
        assert_eq!(open(Opening::TransferPlan).unwrap().path(), original);
        let run = open(Opening::TransferExisting).unwrap();
        plan.transfer.as_mut().unwrap().dispatched = true;
        run.save(&plan).unwrap();
        plan.completed = true;
        run.save(&plan).unwrap();
        drop(run);
        assert_eq!(open(Opening::TransferExisting).unwrap().path(), original);
        assert_ne!(open(Opening::TransferPlan).unwrap().path(), original);
        // Native inspection never reads the isolated transfer namespace.
        assert!(inspect::read_in(&config, "pool", &job).is_err());
    }

    #[test]
    fn capture_barrier_preserves_retired_and_dispatched_generations() {
        let (_temp, config, root) = fixture();
        let job = format!("r3-{}", "b".repeat(32));
        let open = |mode| Run::open_mode(&root, &config, "test", &job, mode);
        allow_capture(&root, &config).unwrap();
        assert!(!config.join(TRANSFERS).exists());
        let run = open(Opening::TransferPlan).unwrap();
        let mut plan = state(&root);
        plan.id = model::new_snapshot_id(&job).unwrap();
        plan.version = 2;
        plan.transfer = Some(Delivery {
            ticket: "first".into(),
            dispatched: false,
        });
        run.save(&plan).unwrap();
        let original = run.path().to_owned();
        let bytes = fs::read(original.join(STATE)).unwrap();
        assert!(run.retire("other").is_err());
        assert!(allow_capture(&root, &config).is_err());
        open(Opening::TransferExisting)
            .unwrap()
            .retire("first")
            .unwrap();
        assert!(open(Opening::TransferExisting).is_err());
        allow_capture(&root, &config).unwrap();
        let next = open(Opening::TransferPlan).unwrap();
        assert_ne!(original, next.path());
        plan.id = model::new_snapshot_id(&job).unwrap();
        plan.transfer = Some(Delivery {
            ticket: "second".into(),
            dispatched: true,
        });
        next.save(&plan).unwrap();
        assert!(next.retire("second").is_err());
        assert!(allow_capture(&root, &config).is_err());
        let next = open(Opening::TransferExisting).unwrap();
        plan.completed = true;
        next.save(&plan).unwrap();
        drop(next);
        allow_capture(&root, &config).unwrap();
        assert_eq!(fs::read(original.join(STATE)).unwrap(), bytes);
    }

    #[test]
    fn inspection_is_local_read_only_and_never_bypasses_a_writer() {
        let (_temp, config, root) = fixture();
        let inspect = || inspect::read_in(&config, "pool", JOB);
        let missing = config.join("absent");
        assert!(inspect::read_in(&missing, "pool", JOB).is_err());
        assert!(!missing.exists());
        assert!(inspect().unwrap().is_none());
        assert!(!config.join(JOURNALS).exists());
        let open = || Run::open_in(&root, &config, "pool", JOB, false);
        let run = open().unwrap();
        let set = run.set.path().to_owned();
        let lock = set.join(LOCK);
        assert!(inspect().unwrap_err().to_string().contains("already running"));
        #[cfg(windows)]
        assert!(fs::remove_file(&lock).is_err());
        drop(run);
        let before = fs::read_dir(&set).unwrap().count();
        assert!(inspect().unwrap().is_none());
        assert!(!set.join(CURRENT).exists());
        assert_eq!(fs::read_dir(&set).unwrap().count(), before);
        let run = open().unwrap();
        let mut saved = state(&root);
        saved.version = 2;
        run.save(&saved).unwrap();
        assert!(inspect().unwrap_err().to_string().contains("already running"));
        assert!(inspect::read_in(&config, "pool", "other").unwrap().is_none());
        assert!(!set.with_file_name("job-other").exists());
        let state_path = run.path().join(STATE);
        drop(run);
        let pointer = fs::read(set.join(CURRENT)).unwrap();
        let bytes = fs::read(&state_path).unwrap();
        drop(root);
        let seen = inspect().unwrap().unwrap();
        assert_eq!(seen.id, saved.id);
        assert!(!seen.completed);
        assert_eq!(fs::read(&state_path).unwrap(), bytes);
        assert_eq!(fs::read(set.join(CURRENT)).unwrap(), pointer);
        fs::remove_file(&lock).unwrap();
        assert!(inspect().is_err());
        assert!(!lock.exists());
    }

    #[test]
    fn inspection_rejects_non_strict_or_inconsistent_plans_and_invalid_pointers() {
        let (_temp, config, root) = fixture();
        let inspect = || inspect::read_in(&config, "pool", JOB);
        let open = || Run::open_in(&root, &config, "pool", JOB, false);
        let run = open().unwrap();
        let mut saved = state(&root);
        saved.completed = true;
        run.save(&saved).unwrap();
        let path = run.path().join(STATE);
        let pointer = run.set.path().join(CURRENT);
        drop(run);
        assert!(inspect().is_err());
        saved.version = 2;
        fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(inspect().unwrap().unwrap().completed);
        saved.entries.insert("changed".into(), Entry::Directory);
        fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(inspect().is_err());
        assert!(open().is_err());
        saved.entries.clear();
        fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
        fs::write(&pointer, br#""../other""#).unwrap();
        assert!(inspect().is_err());
        assert!(open().is_err());
        assert_eq!(fs::read(pointer).unwrap().as_slice(), br#""../other""#);
    }

    #[test]
    fn locks_resumes_and_keeps_completed_generations() {
        let (_temp, config, root) = fixture();
        let open = |resume| Run::open_in(&root, &config, "pool", JOB, resume);
        assert!(open(true).is_err());
        let run = open(false).unwrap();
        assert!(run.load().unwrap().is_none());
        assert!(open(false)
            .err()
            .unwrap()
            .to_string()
            .contains("already running"));
        let other_pool = Run::open_in(&root, &config, "other-pool", JOB, false).unwrap();
        assert_ne!(run.path(), other_pool.path());

        let mut saved = state(&root);
        run.save(&saved).unwrap();
        let old_dir = run.path().to_owned();
        let old_sidecar = old_dir.join("example-sidecar");
        fs::write(&old_sidecar, b"receipt").unwrap();
        drop(run);
        assert!(open(false)
            .err()
            .unwrap()
            .to_string()
            .contains("unfinished"));

        let run = open(true).unwrap();
        assert_eq!(run.path(), &old_dir);
        saved = run.load().unwrap().unwrap();
        saved.completed = true;
        saved.reused_files = 7;
        run.save(&saved).unwrap();
        assert!(run.save(&saved).is_err());
        drop(run);
        assert_eq!(open(true).unwrap().load().unwrap().unwrap().reused_files, 7);

        let abandoned = open(false).unwrap();
        assert_ne!(abandoned.path(), &old_dir);
        // Simulate stopping after writing the first journal but before publishing its pointer.
        write_bytes(
            &abandoned.dir,
            STATE,
            &serde_json::to_vec(&state(&root)).unwrap(),
        )
        .unwrap();
        drop(abandoned);
        assert_eq!(open(true).unwrap().path(), &old_dir);
        let next = open(false).unwrap();
        next.save(&state(&root)).unwrap();
        let next_dir = next.path().to_owned();
        drop(next);
        assert_eq!(open(true).unwrap().path(), &next_dir);
        assert_eq!(fs::read(old_sidecar).unwrap().as_slice(), b"receipt");
        assert_eq!(
            serde_json::from_slice::<State>(&fs::read(old_dir.join(STATE)).unwrap())
                .unwrap()
                .id,
            saved.id
        );
    }

    #[test]
    fn scheduled_keeps_the_lock_and_dispatches_until_a_completed_run_advances() {
        use super::super::receipts::Receipts;

        let (_temp, config, root) = fixture();
        let scheduled = || Run::open_mode(&root, &config, "pool", JOB, Opening::Scheduled);
        let busy = || {
            for mode in [Opening::Scheduled, Opening::Create, Opening::Resume] {
                assert!(Run::open_mode(&root, &config, "pool", JOB, mode)
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("already running"));
            }
        };
        // An unsuccessful scan before first save left no dispatchable state.
        drop(scheduled().unwrap());
        let run = scheduled().unwrap();
        assert!(run.load().unwrap().is_none());
        busy();
        let mut saved = state(&root);
        saved.version = 2;
        run.save(&saved).unwrap();
        let generation = run.generation.clone();
        let receipts = Receipts::open(run.path()).unwrap();
        assert!(receipts.claim("opaque-object", 4, "digest").unwrap());
        #[cfg(windows)]
        {
            let id = blake3::hash(b"opaque-object").to_hex();
            let marker = receipt_file(&run.dir, &format!("{id}.json")).unwrap().unwrap();
            // Unlike legacy inherited markers, new ones require a protected DACL.
            disk::verify_private(&marker, Access::New).unwrap();
        }
        drop(run);

        let run = scheduled().unwrap();
        assert_eq!(run.load().unwrap().unwrap().id, saved.id);
        let reopened = Receipts::open(run.path()).unwrap();
        assert!(reopened.has_dispatch("opaque-object", 4, "digest").unwrap());
        assert!(!reopened.claim("opaque-object", 4, "digest").unwrap());
        assert!(run.advance().is_err());

        let run = scheduled().unwrap();
        saved.completed = true;
        run.save(&saved).unwrap();
        drop(run);
        let run = scheduled().unwrap();
        assert_eq!(run.generation, generation);
        busy();
        let next = run.advance().unwrap();
        busy();
        assert!(next.load().unwrap().is_none());
        assert_ne!(next.generation, generation);
        let current = || read_json::<String>(&next.set, CURRENT, 128).unwrap().unwrap();
        assert_eq!(current(), generation);
        let mut successor = state(&root);
        successor.version = 2;
        next.save(&successor).unwrap();
        assert_eq!(current(), next.generation);
        drop(next);
        assert_eq!(scheduled().unwrap().load().unwrap().unwrap().id, successor.id);
    }

    #[test]
    fn scheduled_rejects_a_changed_source_and_lost_or_corrupt_current_run() {
        let (_temp, config, root) = fixture();
        let scheduled = || Run::open_mode(&root, &config, "pool", JOB, Opening::Scheduled);
        let run = scheduled().unwrap();
        let mut saved = state(&root);
        saved.version = 2;
        saved.completed = true;
        run.save(&saved).unwrap();
        let set = run.set.path().to_owned();
        let path = run.path().join(STATE);
        drop(run);
        let other = config.parent().unwrap().join("other");
        fs::create_dir(&other).unwrap();
        let other = LocalRoot::open(&other).unwrap();
        assert!(Run::open_mode(&other, &config, "pool", JOB, Opening::Scheduled).is_err());
        let count = fs::read_dir(&set).unwrap().count();
        fs::write(&path, b"malformed").unwrap();
        assert!(scheduled().is_err());
        fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
        fs::remove_file(set.join(CURRENT)).unwrap();
        assert!(scheduled().is_err());
        assert!(Run::open_in(&root, &config, "pool", JOB, false).is_err());
        assert!(inspect::read_in(&config, "pool", JOB).is_err());
        assert_eq!(fs::read_dir(&set).unwrap().count(), count - 1);
        assert!(!set.join(CURRENT).exists());
        fs::remove_file(set.join(LOCK)).unwrap();
        assert!(Run::open_in(&root, &config, "pool", JOB, false).is_err());
        assert!(!set.join(LOCK).exists());
        assert_eq!(fs::read_dir(&set).unwrap().count(), count - 2);
    }

    #[test]
    fn refuses_wrong_source_corrupt_state_and_missing_lock() {
        let (_temp, config, root) = fixture();
        let open = |resume| Run::open_in(&root, &config, "pool", JOB, resume);
        let run = open(false).unwrap();
        run.save(&state(&root)).unwrap();
        let state_path = run.path().join(STATE);
        let lock_path = run.set.path().join(LOCK);
        drop(run);

        let other = config.parent().unwrap().join("other");
        fs::create_dir(&other).unwrap();
        let other = LocalRoot::open(&other).unwrap();
        assert!(Run::open_in(&other, &config, "pool", JOB, true).is_err());

        fs::write(&state_path, b"malformed").unwrap();
        assert!(open(true).is_err());
        assert!(open(false).is_err());
        assert_eq!(fs::read(&state_path).unwrap().as_slice(), b"malformed");

        fs::remove_file(&lock_path).unwrap();
        assert!(open(false).is_err());
        assert!(!lock_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_journal_directory_link_and_accepts_neither_widened_mode_nor_hard_link() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let (_temp, config, root) = fixture();
        let open = |resume| Run::open_in(&root, &config, "pool", JOB, resume);
        let journals = config.join(JOURNALS);
        symlink(root.path(), &journals).unwrap();
        assert!(open(false).is_err());
        fs::remove_file(&journals).unwrap();
        let run = open(false).unwrap();
        run.save(&state(&root)).unwrap();
        let path = run.path().join(STATE);
        drop(run);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(open(true).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&path, config.join("extra-link")).unwrap();
        assert!(open(true).is_err());
    }
}
