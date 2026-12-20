//! Private, authenticated drill evidence for one repository identity and pool.
//!
//! Historical only: a receipt records that the caller once observed a
//! successful restore or a separately verified remote recovery. It never shows
//! that a remote copy still exists. The newest receipts, or the whole book, can
//! be deleted without local detection; retention callers must therefore require
//! at least one valid drill and treat every error as "no evidence".
//!
//! One explicit, existing, owner-only directory holds exactly one book: one
//! repository config (byte-identical frozen or recovered copies share it), one
//! pool and one independently held 32-byte key. Anything else in the directory,
//! including another book, fails closed. Opening and reading never create,
//! repair or delete files and never touch the repository lock.
#[cfg(test)]
mod tests;

use super::super::{paths, report, schedule, Problem};
use crate::backup::transfer;
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

/// On-disk receipt format; unknown versions never read as clean.
const VERSION: u8 = 1;
/// Largest accepted receipt, checked before allocation or parsing.
const MAX_BYTES: u64 = 1024;
/// Largest accepted book, checked before any receipt is opened.
pub(super) const MAX_ENTRIES: usize = 4096;
/// Same bound as the strict transfer inventory for a restic config.
const CONFIG_LIMIT: u64 = 1_048_576;
/// Receipt names: this prefix plus 64 lowercase hex digits of a keyed hash.
const PREFIX: &str = "ev1-";
/// Separates the authenticated payload from every other keyed BLAKE3 use.
const DOMAIN: &str = "RPool restic assurance evidence v1";
/// Key derivation context for receipt MACs.
const MAC_CONTEXT: &str = "RPool restic assurance evidence receipt MAC v1";
/// Key derivation context for opaque receipt names.
const NAME_CONTEXT: &str = "RPool restic assurance evidence receipt name v1";
/// Reserved transfer-only payload leaf; evidence never lives in or under it.
const FROZEN: &str = "rpool-frozen-repo-v1";

/// One verified drill. Create only after an actual successful restore or a
/// separately verified remote recovery of exactly this snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Entry {
    /// Full restic snapshot ID, never a prefix or `latest`.
    pub(super) snapshot: String,
    /// Unix seconds of the verified drill; never in the future.
    pub(super) at: u64,
    /// What was actually proven.
    pub(super) kind: Kind,
}

/// The two non-interchangeable drill kinds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    /// The local repository restored this snapshot into a new folder.
    Rehearsed,
    /// A separately verified recovery from this exact RPool archive.
    Remote {
        /// Full RPool index ID, never a ticket.
        archive: String,
    },
}

impl Kind {
    /// The only optional field of a receipt.
    fn archive(&self) -> Option<&str> {
        match self {
            Self::Rehearsed => None,
            Self::Remote { archive } => Some(archive),
        }
    }
}

/// Compact, byte-canonical JSON. No pool, path, config digest, key or ticket:
/// those are bound only through the MAC.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    /// Must equal [`VERSION`].
    version: u8,
    /// 1-based position; the book must be contiguous.
    seq: u32,
    /// MAC of the previous receipt, or 64 zeros for the first.
    prev: String,
    /// Full snapshot ID.
    snapshot: String,
    /// Unix seconds.
    at: u64,
    /// Present only for a remote recovery.
    archive: Option<String>,
    /// Lowercase hex keyed BLAKE3 over the complete binding.
    mac: String,
}

/// A verified receipt and its chain position.
struct Link {
    seq: u32,
    prev: String,
    mac: String,
    entry: Entry,
}

/// Open evidence book. Holds directory and repository handles plus derived
/// subkeys only; the raw key is zeroized after derivation.
pub(super) struct Book {
    /// Pinned, owner-only evidence directory.
    dir: LocalRoot,
    /// Pinned repository root, used only to reread its config.
    repo: LocalRoot,
    /// Unkeyed BLAKE3 of the repository config bytes at open.
    config: blake3::Hash,
    /// Exact, case-sensitive pool label.
    pool: String,
    /// Derived receipt MAC key.
    mac_key: Zeroizing<[u8; 32]>,
    /// Derived receipt name key.
    name_key: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for Book {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EvidenceBook([private])")
    }
}

impl Book {
    /// Validate and pin all inputs. No file is created, locked or modified.
    pub(super) fn open(
        directory: &Path,
        key_file: &Path,
        repo: &Path,
        password: &Path,
        executable: &Path,
        pool: &str,
    ) -> Result<Self, Problem> {
        if pool.len() > 255 || pool.ends_with('.') || crate::pool::validate_pool_name(pool).is_err()
        {
            return Err(Problem::Consent);
        }
        let dir = private_directory(directory)?;
        safe::plain(repo).map_err(|_| Problem::Path)?;
        let repo = safe::directory(repo).map_err(|_| Problem::Path)?;
        let key = Pinned::open(key_file).map_err(|_| Problem::Path)?;
        let password = Pinned::open(password).map_err(|_| Problem::Password)?;
        let executable = Pinned::open(executable).map_err(|_| Problem::Binary)?;
        separate(&dir, &repo, &key, &password, &executable)?;
        let raw = key.secret()?;
        let config = fingerprint(&repo)?;
        let book = Self {
            mac_key: Zeroizing::new(blake3::derive_key(MAC_CONTEXT, &raw[..])),
            name_key: Zeroizing::new(blake3::derive_key(NAME_CONTEXT, &raw[..])),
            dir,
            repo,
            config,
            pool: pool.to_owned(),
        };
        book.check()?;
        Ok(book)
    }

    /// Return every receipt in append order, or an error if anything in the
    /// directory is not a valid receipt of this exact book. An empty result is
    /// "no evidence", never "clean". The caller holds the repository lock.
    pub(super) fn read(&self, now: u64) -> Result<Vec<Entry>, Problem> {
        let _shared = self.lock(true)?;
        Ok(self.chain(now)?.into_iter().map(|link| link.entry).collect())
    }

    /// Create one new durable receipt. Refuses to extend a damaged book, to
    /// repeat an identical entry, or to replace any existing name.
    /// `Unconfirmed` means the receipt may exist; read before retrying.
    pub(super) fn append(&self, entry: &Entry) -> Result<(), Problem> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Problem::Failed)?
            .as_secs();
        if !valid(&entry.snapshot, entry.at, entry.kind.archive(), now) {
            return Err(Problem::Consent);
        }
        let _exclusive = self.lock(false)?;
        let links = self.chain(now)?;
        if links.len() >= MAX_ENTRIES {
            return Err(Problem::Limit);
        }
        if links.iter().any(|link| link.entry == *entry) {
            return Err(Problem::Changed);
        }
        let seq = u32::try_from(links.len() + 1).map_err(|_| Problem::Limit)?;
        let prev = links.last().map_or_else(genesis, |link| link.mac.clone());
        let archive = entry.kind.archive().map(str::to_owned);
        let tag = self.tag(seq, &prev, &entry.snapshot, entry.at, archive.as_deref())?;
        let receipt = Receipt {
            version: VERSION,
            seq,
            prev,
            snapshot: entry.snapshot.clone(),
            at: entry.at,
            archive,
            mac: tag.to_hex().to_string(),
        };
        let bytes = serde_json::to_vec(&receipt).map_err(|_| Problem::Output)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(Problem::Limit);
        }
        let name = format!("{PREFIX}{}", self.name(&tag).to_hex());
        if safe::metadata(&self.dir.path().join(&name))
            .map_err(|_| Problem::Path)?
            .is_some()
        {
            return Err(Problem::Changed);
        }
        // Nothing is published unless the final no-replace link succeeds.
        self.dir
            .install_new(&name, |file| {
                safe::owner_only(file, false)?;
                file.write_all(&bytes)?;
                file.set_permissions(fs::Permissions::from_mode(0o400))?;
                Ok(())
            })
            .map_err(|_| Problem::Failed)?;
        self.dir
            .directory()
            .sync_all()
            .map_err(|_| Problem::Unconfirmed)?;
        self.dir.check_path().map_err(|_| Problem::Unconfirmed)?;
        if self.receipt(&name).map_err(|_| Problem::Unconfirmed)? != bytes {
            return Err(Problem::Unconfirmed);
        }
        Ok(())
    }

    /// Directory still pinned and private; repository config unchanged.
    fn check(&self) -> Result<(), Problem> {
        self.dir.check_path().map_err(|_| Problem::Path)?;
        safe::owner_only(self.dir.directory(), true).map_err(|_| Problem::Path)?;
        self.repo.check_path().map_err(|_| Problem::Path)?;
        if fingerprint(&self.repo)? != self.config {
            return Err(Problem::Changed);
        }
        Ok(())
    }

    /// Book-local advisory lock on a fresh directory handle, released on drop.
    /// Independent of the repository config lock; never waits.
    fn lock(&self, shared: bool) -> Result<File, Problem> {
        let handle = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.dir.path())
            .map_err(|_| Problem::Path)?;
        if identity(&handle).map_err(|_| Problem::Path)?
            != identity(self.dir.directory()).map_err(|_| Problem::Path)?
        {
            return Err(Problem::Path);
        }
        let locked = if shared {
            handle.try_lock_shared()
        } else {
            handle.try_lock()
        };
        locked.map_err(|_| Problem::Busy)?;
        Ok(handle)
    }

    /// Fully verify the book: names, sizes, modes, MACs, contiguity and links.
    fn chain(&self, now: u64) -> Result<Vec<Link>, Problem> {
        self.check()?;
        let names = self.names()?;
        let mut links = Vec::with_capacity(names.len());
        for name in &names {
            let bytes = self.receipt(name)?;
            links.push(self.decode(name, &bytes, now)?);
        }
        links.sort_by_key(|link| link.seq);
        let mut prev = genesis();
        let mut seen = HashSet::new();
        for (index, link) in links.iter().enumerate() {
            if usize::try_from(link.seq).ok() != Some(index + 1)
                || link.prev != prev
                || !seen.insert(link.entry.clone())
            {
                return Err(Problem::Output);
            }
            prev = link.mac.clone();
        }
        self.check()?;
        Ok(links)
    }

    /// Enumerate and bound names before reading any contents.
    fn names(&self) -> Result<Vec<String>, Problem> {
        self.dir.check_path().map_err(|_| Problem::Path)?;
        let mut names = Vec::new();
        for item in fs::read_dir(self.dir.path()).map_err(|_| Problem::Path)? {
            let item = item.map_err(|_| Problem::Path)?;
            if names.len() >= MAX_ENTRIES {
                return Err(Problem::Limit);
            }
            let name = item.file_name().into_string().map_err(|_| Problem::Path)?;
            if !name.strip_prefix(PREFIX).is_some_and(hex64) {
                return Err(Problem::Path);
            }
            names.push(name);
        }
        names.sort();
        Ok(names)
    }

    /// Read one private, read-only, single-link receipt that stays stable.
    fn receipt(&self, name: &str) -> Result<Vec<u8>, Problem> {
        let file = safe::file(&self.dir, name)
            .map_err(|_| Problem::Path)?
            .ok_or(Problem::Changed)?;
        safe::owner_only(&file, false).map_err(|_| Problem::Path)?;
        let before = file.metadata().map_err(|_| Problem::Path)?;
        if !before.permissions().readonly() {
            return Err(Problem::Path);
        }
        if before.len() == 0 || before.len() > MAX_BYTES {
            return Err(Problem::Limit);
        }
        let mut bytes = Vec::new();
        (&file)
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Problem::Failed)?;
        if bytes.len() as u64 != before.len() {
            return Err(Problem::Changed);
        }
        let after = safe::file(&self.dir, name)
            .map_err(|_| Problem::Path)?
            .ok_or(Problem::Changed)?;
        stable(&file, &after)?;
        Ok(bytes)
    }

    /// Authenticate before trusting any field; keep failure details private.
    fn decode(&self, name: &str, bytes: &[u8], now: u64) -> Result<Link, Problem> {
        let receipt: Receipt = serde_json::from_slice(bytes).map_err(|_| Problem::Output)?;
        if receipt.version != VERSION
            || receipt.mac.bytes().any(|b| b.is_ascii_uppercase())
            || serde_json::to_vec(&receipt).map_err(|_| Problem::Output)? != bytes
        {
            return Err(Problem::Output);
        }
        let tag = blake3::Hash::from_hex(&receipt.mac).map_err(|_| Problem::Output)?;
        // Constant-time BLAKE3 hash comparison. Another key, pool or
        // repository config is indistinguishable from tampering here.
        if tag
            != self.tag(
                receipt.seq,
                &receipt.prev,
                &receipt.snapshot,
                receipt.at,
                receipt.archive.as_deref(),
            )?
        {
            return Err(Problem::Changed);
        }
        let expected = self.name(&tag);
        let actual = name
            .strip_prefix(PREFIX)
            .and_then(|hex| blake3::Hash::from_hex(hex).ok());
        if actual != Some(expected)
            || receipt.seq == 0
            || !hex64(&receipt.prev)
            || !valid(&receipt.snapshot, receipt.at, receipt.archive.as_deref(), now)
        {
            return Err(Problem::Output);
        }
        let kind = match receipt.archive {
            None => Kind::Rehearsed,
            Some(archive) => Kind::Remote { archive },
        };
        Ok(Link {
            seq: receipt.seq,
            prev: receipt.prev,
            mac: receipt.mac,
            entry: Entry {
                snapshot: receipt.snapshot,
                at: receipt.at,
                kind,
            },
        })
    }

    /// Fixed-schema JSON array: domain, version, pool, config digest, chain
    /// position and the entry. No dependence on map order or platform paths.
    fn tag(
        &self,
        seq: u32,
        prev: &str,
        snapshot: &str,
        at: u64,
        archive: Option<&str>,
    ) -> Result<blake3::Hash, Problem> {
        let config = self.config.to_hex();
        let payload = serde_json::to_vec(&(
            DOMAIN,
            VERSION,
            self.pool.as_str(),
            config.as_str(),
            seq,
            prev,
            snapshot,
            at,
            archive,
        ))
        .map_err(|_| Problem::Output)?;
        Ok(blake3::keyed_hash(&self.mac_key, &payload))
    }

    /// Opaque file name; reveals no snapshot, archive or pool.
    fn name(&self, tag: &blake3::Hash) -> blake3::Hash {
        blake3::keyed_hash(&self.name_key, tag.as_bytes())
    }
}

/// A file opened relative to its pinned parent without following links.
struct Pinned {
    parent: LocalRoot,
    leaf: String,
    file: File,
}

impl Pinned {
    /// Single regular, single-link leaf under a link-free absolute path.
    fn open(path: &Path) -> anyhow::Result<Self> {
        safe::plain(path)?;
        let parent = safe::directory(path.parent().context("parent")?)?;
        let leaf = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("leaf")?
            .to_owned();
        let file = safe::file(&parent, &leaf)?.context("missing")?;
        Ok(Self { parent, leaf, file })
    }

    /// Physical identity for alias checks.
    fn id(&self) -> Result<(u64, u64), Problem> {
        identity(&self.file).map_err(|_| Problem::Path)
    }

    /// Exactly 32 raw bytes from a private file in a private directory, as
    /// for recovery records. Never trimmed, derived from text or generated.
    fn secret(&self) -> Result<Zeroizing<[u8; 32]>, Problem> {
        safe::owner_only(self.parent.directory(), true).map_err(|_| Problem::Path)?;
        transfer::outside_config(&self.parent.path().join(&self.leaf), self.parent.path())
            .map_err(|_| Problem::Path)?;
        safe::owner_only(&self.file, false).map_err(|_| Problem::Path)?;
        if self.file.metadata().map_err(|_| Problem::Path)?.len() != 32 {
            return Err(Problem::Consent);
        }
        let mut key = Zeroizing::new([0u8; 32]);
        (&self.file)
            .read_exact(&mut key[..])
            .map_err(|_| Problem::Path)?;
        let after = safe::file(&self.parent, &self.leaf)
            .map_err(|_| Problem::Path)?
            .ok_or(Problem::Changed)?;
        stable(&self.file, &after)?;
        if !raw_key(&key[..]) {
            return Err(Problem::Consent);
        }
        Ok(key)
    }
}

/// Existing, owner-only, link-free directory outside app configuration and
/// frozen payloads. On macOS publication stages on the private temp volume.
fn private_directory(path: &Path) -> Result<LocalRoot, Problem> {
    safe::plain(path).map_err(|_| Problem::Path)?;
    let dir = safe::directory(path).map_err(|_| Problem::Path)?;
    safe::owner_only(dir.directory(), true).map_err(|_| Problem::Path)?;
    transfer::outside_config(dir.path(), dir.path()).map_err(|_| Problem::Path)?;
    if schedule::frozen(dir.path())?
        || dir
            .path()
            .ancestors()
            .any(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(FROZEN)))
    {
        return Err(Problem::Path);
    }
    #[cfg(target_os = "macos")]
    {
        let temporary = crate::drive_history::export_local::user_temp_dir()
            .and_then(|p| LocalRoot::open(&p))
            .map_err(|_| Problem::Path)?;
        dir.check_staging_volume(&temporary)
            .map_err(|_| Problem::Path)?;
    }
    Ok(dir)
}

/// Evidence, repository and credentials must be mutually disjoint, by
/// spelling (case-folded) and by physical identity of every ancestor.
fn separate(
    dir: &LocalRoot,
    repo: &LocalRoot,
    key: &Pinned,
    password: &Pinned,
    executable: &Pinned,
) -> Result<(), Problem> {
    if within(dir, repo)? || within(repo, dir)? {
        return Err(Problem::Path);
    }
    for file in [key, password, executable] {
        if within(&file.parent, dir)? || within(&file.parent, repo)? {
            return Err(Problem::Path);
        }
    }
    let id = key.id()?;
    if id == password.id()? {
        return Err(Problem::Password);
    }
    if id == executable.id()? {
        return Err(Problem::Path);
    }
    Ok(())
}

/// Whether `child` is `tree` or below it.
fn within(child: &LocalRoot, tree: &LocalRoot) -> Result<bool, Problem> {
    let target = identity(tree.directory()).map_err(|_| Problem::Path)?;
    if paths::inside(child.path(), tree.path())
        || identity(child.directory()).map_err(|_| Problem::Path)? == target
    {
        return Ok(true);
    }
    for ancestor in child.path().ancestors() {
        let m = fs::symlink_metadata(ancestor).map_err(|_| Problem::Path)?;
        if (m.dev(), m.ino()) == target {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Content digest of the repository config, read without taking its lock.
/// Byte-identical frozen or recovered copies share it; a rewrite does not.
fn fingerprint(repo: &LocalRoot) -> Result<blake3::Hash, Problem> {
    let file = safe::file(repo, "config")
        .map_err(|_| Problem::Path)?
        .ok_or(Problem::Path)?;
    let len = file.metadata().map_err(|_| Problem::Path)?.len();
    if len == 0 || len > CONFIG_LIMIT {
        return Err(Problem::Limit);
    }
    let mut bytes = Vec::new();
    (&file)
        .take(CONFIG_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Problem::Failed)?;
    if bytes.len() as u64 != len {
        return Err(Problem::Changed);
    }
    Ok(blake3::hash(&bytes))
}

/// Same inode, size, content and status change times across two opens.
fn stable(first: &File, second: &File) -> Result<(), Problem> {
    let a = first.metadata().map_err(|_| Problem::Path)?;
    let b = second.metadata().map_err(|_| Problem::Path)?;
    if (a.dev(), a.ino(), a.len(), a.mtime(), a.mtime_nsec(), a.ctime(), a.ctime_nsec())
        != (b.dev(), b.ino(), b.len(), b.mtime(), b.mtime_nsec(), b.ctime(), b.ctime_nsec())
    {
        return Err(Problem::Changed);
    }
    Ok(())
}

/// Full snapshot ID, positive non-future time and, if present, an archive ID.
fn valid(snapshot: &str, at: u64, archive: Option<&str>, now: u64) -> bool {
    report::object_id(snapshot) && at > 0 && at <= now && archive.is_none_or(archive_id)
}

/// Full, bounded RPool archive name, as bound by a transfer ticket.
fn archive_id(id: &str) -> bool {
    id.len() <= 128 && id.starts_with("bki-v1-") && crate::backup::is_backup_archive_name(id)
}

/// Canonical lowercase 64-hex digest.
fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Chain anchor for the first receipt.
fn genesis() -> String {
    "0".repeat(64)
}

/// Reject repeated-byte placeholders and text such as a password. No test can
/// prove entropy or independent custody; those remain prerequisites.
fn raw_key(bytes: &[u8]) -> bool {
    bytes.len() == 32
        && !bytes.iter().all(|b| *b == bytes[0])
        && !std::str::from_utf8(bytes)
            .is_ok_and(|text| text.chars().all(|c| !c.is_control() || c.is_whitespace()))
}
