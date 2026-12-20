//! Local, non-sensitive receipts and a non-blocking lock for read-only backup
//! checks (`verify-due`, `restore-drill`). A receipt names a snapshot ID, counts,
//! times and opaque digests. It never holds local paths, file names, provider or
//! remote names, keys or error text. Nothing here deletes, prunes or rewrites an
//! existing receipt; success receipts accumulate until a person removes them.
use super::model::{self, Entry, Snapshot};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const VERSION: u32 = 1;
/// Folder under the RPool configuration folder, separate from `backup-runs-v1`.
const ROOT: &str = "backup-checks-v1";
const RECEIPTS: &str = "receipts";
const LOCK: &str = "check.lock";
const LAST: &str = "last-attempt.json";
const LIMIT: u64 = 64 * 1024;

pub(super) const READABLE: &str = "payloads_readable";
pub(super) const RESTORED: &str = "restored_tree_matches_index";
pub(super) const UNESTABLISHED: &str = "not_established";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Verify,
    RestoreDrill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Ok,
    Failed,
}

/// Counts and digest of a checked snapshot.
pub(super) struct Totals {
    pub files: u64,
    pub directories: u64,
    pub logical_bytes: u64,
    pub unique_blobs: u64,
    pub digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub version: u32,
    pub kind: Kind,
    pub outcome: Outcome,
    /// Backup NAME (already restricted to lowercase letters, digits and hyphens).
    pub job: String,
    /// Exact snapshot ID or the word `latest`, as requested.
    pub requested: String,
    /// Snapshot actually selected; absent when selection itself failed.
    pub snapshot: Option<String>,
    pub started_unix: u64,
    pub finished_unix: u64,
    /// Coarse failed stage (fixed vocabulary); never an error message.
    pub stage: Option<String>,
    /// `payloads_readable`, `restored_tree_matches_index` or `not_established`.
    pub integrity: Option<String>,
    pub files: Option<u64>,
    pub directories: Option<u64>,
    pub logical_bytes: Option<u64>,
    pub unique_blobs: Option<u64>,
    /// Digest of paths, kinds, lengths and BLAKE3 values in the index tree.
    pub inventory_digest: Option<String>,
    /// Opaque label (hash) of the restore target; not the path.
    pub target_id: Option<String>,
}

impl Receipt {
    pub(super) fn begin(kind: Kind, job: &str, requested: &str, started: u64) -> Self {
        Self {
            version: VERSION,
            kind,
            outcome: Outcome::Failed,
            job: job.to_owned(),
            requested: requested.to_owned(),
            snapshot: None,
            started_unix: started,
            finished_unix: started,
            stage: None,
            integrity: None,
            files: None,
            directories: None,
            logical_bytes: None,
            unique_blobs: None,
            inventory_digest: None,
            target_id: None,
        }
    }

    pub(super) fn failed(mut self, snapshot: Option<&str>, stage: &str, now: u64) -> Self {
        self.outcome = Outcome::Failed;
        self.snapshot = snapshot.map(str::to_owned);
        self.stage = Some(stage.to_owned());
        self.integrity = Some(UNESTABLISHED.to_owned());
        self.finished_unix = now.max(self.started_unix);
        self
    }

    pub(super) fn passed(
        mut self,
        snapshot: &str,
        integrity: &str,
        totals: &Totals,
        target_id: Option<String>,
        now: u64,
    ) -> Self {
        self.outcome = Outcome::Ok;
        self.snapshot = Some(snapshot.to_owned());
        self.stage = None;
        self.integrity = Some(integrity.to_owned());
        self.files = Some(totals.files);
        self.directories = Some(totals.directories);
        self.logical_bytes = Some(totals.logical_bytes);
        self.unique_blobs = Some(totals.unique_blobs);
        self.inventory_digest = Some(totals.digest.clone());
        self.target_id = target_id;
        self.finished_unix = now.max(self.started_unix);
        self
    }
}

/// True if this receipt proves a successful check of exactly `snapshot` at or after
/// `since`. Receipts claiming to finish in the future are never trusted.
pub(super) fn satisfies(
    receipt: &Receipt,
    job: &str,
    kind: Kind,
    snapshot: &str,
    since: u64,
    now: u64,
) -> bool {
    receipt.version == VERSION
        && receipt.outcome == Outcome::Ok
        && receipt.kind == kind
        && receipt.job == job
        && receipt.snapshot.as_deref() == Some(snapshot)
        && receipt.finished_unix >= since
        && receipt.finished_unix <= now
}

/// Tree as an index states it: `None` for a folder, `(length, BLAKE3)` for a file.
pub(super) type Tree = BTreeMap<String, Option<(u64, String)>>;

pub(super) fn expected_tree(snapshot: &Snapshot) -> Tree {
    entries_tree(&snapshot.entries)
}

/// Project both journal and snapshot entries onto the same logical inventory.
pub(super) fn entries_tree(entries: &BTreeMap<String, Entry>) -> Tree {
    entries
        .iter()
        .map(|(path, entry)| {
            let leaf = match entry {
                Entry::Directory => None,
                Entry::File(blob) => Some((blob.size, blob.hash.clone())),
            };
            (path.clone(), leaf)
        })
        .collect()
}

/// Order-stable digest of the logical tree. Archive IDs are excluded, so relocation
/// or re-upload of the same content does not change it.
pub(super) fn inventory_digest(snapshot: &Snapshot) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rpool-backup-inventory-v1\0");
    for (path, entry) in &snapshot.entries {
        hasher.update(&(path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        match entry {
            Entry::Directory => {
                hasher.update(&[0]);
            }
            Entry::File(blob) => {
                hasher.update(&[1]);
                hasher.update(&blob.size.to_le_bytes());
                hasher.update(blob.hash.as_bytes());
            }
        }
    }
    hasher.finalize().to_hex().to_string()
}

/// Opaque correlation label for a restore target; a hash, never the path itself.
pub(super) fn target_id(path: &Path) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rpool-restore-target-v1\0");
    hasher.update(path.as_os_str().to_string_lossy().as_bytes());
    hasher.finalize().to_hex().as_str()[..32].to_owned()
}

pub(super) fn is_hex64(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_hex(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn now_ms() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

/// Milliseconds encoded in a canonical receipt file name `r-<16 hex>-<32 hex>.json`.
fn receipt_ms(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("r-")?.strip_suffix(".json")?;
    let (ms, random) = rest.split_once('-')?;
    if ms.len() == 16 && random.len() == 32 && is_hex(ms) && is_hex(random) {
        u64::from_str_radix(ms, 16).ok()
    } else {
        None
    }
}

/// Per pool/NAME check state. A locked handle serializes checks of one set; it does
/// not block `backup run-due`/`create`, which use a different lock.
pub(super) struct Checks {
    job: String,
    dir: PathBuf,
    _lock: Option<File>,
}

impl Checks {
    /// Take the exclusive check lock without waiting. Busy is an error, not a queue.
    pub(super) fn locked(pool: &str, job: &str) -> Result<Self> {
        let dir = prepare(pool, job, true)?.context("backup check folder unavailable")?;
        Self::open_at(dir, job, true)
    }

    /// Read-only view for listing receipts; creates nothing.
    pub(super) fn reader(pool: &str, job: &str) -> Result<Option<Self>> {
        prepare(pool, job, false)?
            .map(|dir| Self::open_at(dir, job, false))
            .transpose()
    }

    pub(super) fn open_at(dir: PathBuf, job: &str, lock: bool) -> Result<Self> {
        if !lock {
            return Ok(Self {
                job: job.to_owned(),
                dir,
                _lock: None,
            });
        }
        let file = open_lock(&dir.join(LOCK))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => bail!(
                "a backup check is already running for this pool and NAME; nothing was changed"
            ),
            Err(TryLockError::Error(error)) => return Err(error).context("lock backup check"),
        }
        real_dir(&dir.join(RECEIPTS), true)?;
        Ok(Self {
            job: job.to_owned(),
            dir,
            _lock: Some(file),
        })
    }

    /// Publish an immutable success receipt (no replacement). Returns its file name.
    pub(super) fn record_success(&self, receipt: &Receipt) -> Result<String> {
        ensure!(
            receipt.outcome == Outcome::Ok,
            "only successful checks get a receipt"
        );
        let bytes = serde_json::to_vec(receipt)?;
        let dir = self.dir.join(RECEIPTS);
        let random = crate::mount::namespace::random_id()?;
        let name = format!("r-{:016x}-{}.json", now_ms()?, &random[..32]);
        let mut temp = tempfile::NamedTempFile::new_in(&dir).context("stage check receipt")?;
        temp.write_all(&bytes).context("write check receipt")?;
        temp.as_file().sync_all().context("flush check receipt")?;
        temp.persist_noclobber(dir.join(&name))
            .map_err(|error| error.error)
            .context("publish check receipt")?;
        sync_dir(&dir)?;
        Ok(name)
    }

    /// Replace the single bounded "last attempt" record (success or failure).
    pub(super) fn record_attempt(&self, receipt: &Receipt) -> Result<()> {
        let bytes = serde_json::to_vec(receipt)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir).context("stage last attempt")?;
        temp.write_all(&bytes).context("write last attempt")?;
        temp.as_file().sync_all().context("flush last attempt")?;
        crate::utils::persist_replacing(temp, &self.dir.join(LAST))?;
        sync_dir(&self.dir)
    }

    pub(super) fn last_attempt(&self) -> Result<Option<Receipt>> {
        let path = self.dir.join(LAST);
        match fs::symlink_metadata(&path) {
            Ok(_) => Ok(Some(read_receipt(&path, &self.job)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).context("inspect last attempt"),
        }
    }

    /// Visit success receipts newest first, until `visit` returns false. A file with an
    /// unexpected name is ignored; an unreadable receipt is reported to `visit` as an error.
    pub(super) fn newest(&self, mut visit: impl FnMut(u64, Result<Receipt>) -> bool) -> Result<()> {
        let dir = self.dir.join(RECEIPTS);
        let listing = match fs::read_dir(&dir) {
            Ok(listing) => listing,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("list check receipts"),
        };
        let mut names = Vec::new();
        for item in listing {
            let name = item.context("list check receipts")?.file_name();
            if let Some((name, ms)) = name
                .to_str()
                .and_then(|name| receipt_ms(name).map(|ms| (name.to_owned(), ms)))
            {
                names.push((ms, name));
            }
        }
        names.sort_unstable_by(|a, b| b.cmp(a));
        for (ms, name) in names {
            if !visit(ms, read_receipt(&dir.join(&name), &self.job)) {
                break;
            }
        }
        Ok(())
    }

    /// Newest successful receipt for exactly `snapshot` finished within the period.
    /// Unreadable receipts are ignored (the check is then simply repeated), never deleted.
    pub(super) fn find_ok(
        &self,
        kind: Kind,
        snapshot: &str,
        since: u64,
        now: u64,
    ) -> Result<Option<Receipt>> {
        let mut found = None;
        self.newest(|ms, receipt| {
            // The file name time is never earlier than the recorded finish time.
            if ms / 1000 < since {
                return false;
            }
            match receipt {
                Ok(receipt) if satisfies(&receipt, &self.job, kind, snapshot, since, now) => {
                    found = Some(receipt);
                    false
                }
                Ok(_) => true,
                Err(error) => {
                    eprintln!("[backup] ignoring unreadable check receipt: {error:#}");
                    true
                }
            }
        })?;
        Ok(found)
    }
}

/// Print JSON lines for the `receipts` command. Local files only.
pub(super) fn print_receipts(pool: &str, job: &str, limit: usize, last: bool) -> Result<()> {
    ensure!(limit > 0, "--limit must be positive");
    let Some(checks) = Checks::reader(pool, job)? else {
        return Ok(());
    };
    if last {
        if let Some(receipt) = checks.last_attempt()? {
            println!("{}", serde_json::to_string(&receipt)?);
        }
        return Ok(());
    }
    let mut printed = 0usize;
    checks.newest(|_, receipt| {
        match receipt.and_then(|r| serde_json::to_string(&r).map_err(Into::into)) {
            Ok(line) => {
                println!("{line}");
                printed += 1;
            }
            Err(error) => eprintln!("[backup] ignoring unreadable check receipt: {error:#}"),
        }
        printed < limit
    })?;
    Ok(())
}

fn read_receipt(path: &Path, job: &str) -> Result<Receipt> {
    let meta = fs::symlink_metadata(path).context("inspect check receipt")?;
    ensure!(
        meta.is_file() && meta.len() <= LIMIT,
        "invalid check receipt file"
    );
    let mut bytes = Vec::new();
    File::open(path)
        .context("open check receipt")?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "check receipt too large");
    let receipt: Receipt = serde_json::from_slice(&bytes).context("decode check receipt")?;
    ensure!(
        receipt.version == VERSION && receipt.job == job,
        "unknown or misplaced check receipt"
    );
    Ok(receipt)
}

/// Resolve `<config>/backup-checks-v1/pool-<hash>/job-<NAME>`, creating it if asked.
fn prepare(pool: &str, job: &str, create: bool) -> Result<Option<PathBuf>> {
    model::check_job(job)?;
    let mut path = crate::config::app_config_dir()?;
    ensure!(path.is_dir(), "the RPool configuration folder does not exist");
    for part in [
        ROOT.to_owned(),
        format!("pool-{}", blake3::hash(pool.as_bytes()).to_hex()),
        format!("job-{job}"),
    ] {
        path.push(part);
        if !real_dir(&path, create)? {
            return Ok(None);
        }
    }
    Ok(Some(path))
}

/// A real (non-link) folder; created owner-only when `create`.
fn real_dir(path: &Path, create: bool) -> Result<bool> {
    for _ in 0..2 {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                ensure!(meta.is_dir(), "backup check path is not a real folder");
                return Ok(true);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !create {
                    return Ok(false);
                }
                match make_dir(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error).context("create backup check folder"),
                }
            }
            Err(error) => return Err(error).context("inspect backup check folder"),
        }
    }
    bail!("backup check folder could not be created")
}

fn make_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    fs::DirBuilder::new().create(path)
}

fn open_lock(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).context("open backup check lock")?;
    ensure!(
        file.metadata()?.is_file(),
        "backup check lock is not a regular file"
    );
    Ok(file)
}

fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir)
        .and_then(|handle| handle.sync_all())
        .context("flush backup check folder")?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}
