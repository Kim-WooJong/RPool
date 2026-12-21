//! Private, owner-only receipt of one direct batch in the profile. It keeps
//! content addresses and keyed digests only: no file names, folders, labels,
//! queries, plan IDs or credentials. Every marker is created once (no-clobber)
//! and is never rewritten or removed, so a crash leaves an explicit prefix of
//! intents rather than a state that invites replay.
use super::super::{Problem, MAX_ROWS};
use crate::drive_history::export_local::LocalRoot;
use crate::mount::offline::inspection as safe;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

/// Separate from the claim namespace; one subdirectory per receipt.
const ROOT: &str = "organize-undo-v1";
/// Version tag of the non-secret local reference.
const PREFIX: &str = "undo1_";
/// Bound every local read.
const LIMIT: u64 = 4096;
/// Refuse new receipts rather than grow the profile without bound.
const MAX_RECEIPTS: usize = 4096;
/// An undo preview is refused after one week.
const MAX_AGE: u64 = 7 * 24 * 60 * 60;
const VERSION: u32 = 1;

/// Per-row lifecycle. Add→Own on apply, Revert→Done on undo.
#[derive(Clone, Copy)]
pub(super) enum Mark {
    /// Add record ID, durable before the record is sent.
    Add,
    /// The same Add, verified on every replica as the reason for visibility.
    Own,
    /// Remove record ID, durable before it is sent; also the one-use row fence.
    Revert,
    /// The Remove was verified.
    Done,
}

impl Mark {
    fn name(self, n: usize) -> String {
        let kind = match self {
            Self::Add => "add",
            Self::Own => "own",
            Self::Revert => "rev",
            Self::Done => "done",
        };
        format!("{kind}-{n}")
    }
}

/// `id` is a cloud record ID. `bind` is a row digest (Add/Own) or the Add ID (Revert/Done).
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Marker {
    pub id: String,
    pub bind: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    version: u32,
    created: u64,
    /// Profile directory identity digest.
    profile: String,
    /// Keyed digest of the pool name.
    pool: String,
    /// Collection scope token: pool, generation epoch and replica root binding.
    scope: String,
    /// Distinct ascending plan row numbers selected at apply time.
    numbers: Vec<usize>,
}

/// An opened receipt pins its directories for the duration of one operation.
pub(super) struct Receipt {
    config: LocalRoot,
    root: LocalRoot,
    dir: LocalRoot,
    locator: String,
    head: Head,
}

fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn digest(context: &str, parts: &[&[u8]]) -> String {
    let mut h = blake3::Hasher::new_derive_key(context);
    for part in parts {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize().to_hex().to_string()
}

fn locator(reference: &str) -> String {
    digest("RPool organizer undo receipt v1", &[reference.as_bytes()])
}

fn pool_digest(pool: &str) -> String {
    digest("RPool organizer undo pool v1", &[pool.as_bytes()])
}

fn profile_digest(config: &LocalRoot) -> Result<String> {
    let (dev, ino) = crate::drive_history::export_local::identity(config.directory())?;
    Ok(digest(
        "RPool organizer undo profile v1",
        &[&dev.to_le_bytes(), &ino.to_le_bytes()],
    ))
}

/// Exact apply-time row: scope, label, revision and source path.
pub(super) fn binding(scope: &str, label: &str, revision: &str, path: &str) -> String {
    digest(
        "RPool organizer undo row v1",
        &[
            scope.as_bytes(),
            label.as_bytes(),
            revision.as_bytes(),
            path.as_bytes(),
        ],
    )
}

fn sync(dirs: &[&LocalRoot]) -> Result<()> {
    for dir in dirs {
        #[cfg(unix)]
        dir.directory().sync_all()?;
        dir.check_path()?;
    }
    Ok(())
}

fn read_leaf(dir: &LocalRoot, leaf: &str) -> Result<Option<Vec<u8>>> {
    let Some(file) = safe::file(dir, leaf)? else {
        return Ok(None);
    };
    safe::owner_only(&file, false)?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "receipt entry too large");
    dir.check_path()?;
    Ok(Some(bytes))
}

/// Create an empty receipt before the plan is claimed. Returns the reference.
pub(super) fn create(pool: &str, scope: &str, numbers: &[usize]) -> Result<(String, Receipt), Problem> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|_| Problem::Blocked)?;
    let reference = format!("{PREFIX}{}", data_encoding::HEXLOWER.encode(&raw));
    let make = || -> Result<Receipt> {
        ensure!(hex64(scope), "invalid collection scope");
        ensure!(
            super::super::selection(MAX_ROWS, numbers, false)? == numbers,
            "invalid selection"
        );
        let profile = crate::config::app_config_dir()?;
        let config = LocalRoot::open(&profile)?;
        let root = if safe::metadata(&config.path().join(ROOT))?.is_none() {
            config
                .create_child(ROOT)
                .or_else(|_| safe::child(&config, ROOT))?
        } else {
            safe::child(&config, ROOT)?
        };
        safe::owner_only(root.directory(), true)?;
        let count = std::fs::read_dir(root.path())?
            .take(MAX_RECEIPTS + 1)
            .count();
        ensure!(count < MAX_RECEIPTS, "too many organizer undo receipts");
        let locator = locator(&reference);
        let dir = root.create_child(&locator)?;
        safe::owner_only(dir.directory(), true)?;
        let head = Head {
            version: VERSION,
            created: crate::utils::now_unix(),
            profile: profile_digest(&config)?,
            pool: pool_digest(pool),
            scope: scope.to_owned(),
            numbers: numbers.to_vec(),
        };
        let bytes = serde_json::to_vec(&head)?;
        ensure!(bytes.len() as u64 <= LIMIT, "receipt too large");
        dir.install_new("head", |file| {
            file.write_all(&bytes)?;
            Ok(())
        })?;
        sync(&[&dir, &root, &config])?;
        Ok(Receipt {
            config,
            root,
            dir,
            locator,
            head,
        })
    };
    let receipt = make().map_err(|_| Problem::Blocked)?;
    Ok((reference, receipt))
}

/// Only a canonical reference to an unexpired receipt of this profile and pool.
pub(super) fn open(pool: &str, reference: &str) -> Result<Receipt, Problem> {
    let raw = reference.strip_prefix(PREFIX).ok_or(Problem::Stale)?;
    if !hex64(raw) {
        return Err(Problem::Stale);
    }
    let read = || -> Result<Receipt> {
        let profile = crate::config::app_config_dir()?;
        let config = LocalRoot::open(&profile)?;
        let root = safe::child(&config, ROOT)?;
        safe::owner_only(root.directory(), true)?;
        let locator = locator(reference);
        let dir = safe::child(&root, &locator)?;
        safe::owner_only(dir.directory(), true)?;
        let head: Head = serde_json::from_slice(&read_leaf(&dir, "head")?.context("no receipt")?)?;
        let age = crate::utils::now_unix().checked_sub(head.created);
        ensure!(
            head.version == VERSION
                && age.is_some_and(|age| age <= MAX_AGE)
                && head.profile == profile_digest(&config)?
                && head.pool == pool_digest(pool)
                && hex64(&head.scope)
                && super::super::selection(MAX_ROWS, &head.numbers, false)? == head.numbers,
            "receipt does not apply"
        );
        root.check_path()?;
        config.check_path()?;
        Ok(Receipt {
            config,
            root,
            dir,
            locator,
            head,
        })
    };
    read().map_err(|_| Problem::Stale)
}

impl Receipt {
    pub(super) fn numbers(&self) -> &[usize] {
        &self.head.numbers
    }

    pub(super) fn scope(&self) -> &str {
        &self.head.scope
    }

    /// Hash of the reference, safe to bind into a preview.
    pub(super) fn locator(&self) -> &str {
        &self.locator
    }

    /// Publish one marker exactly once and make it durable before returning.
    pub(super) fn mark(&self, mark: Mark, n: usize, value: &Marker) -> Result<()> {
        ensure!(
            self.head.numbers.contains(&n) && hex64(&value.id) && hex64(&value.bind),
            "invalid receipt marker"
        );
        let bytes = serde_json::to_vec(value)?;
        self.dir.install_new(&mark.name(n), |file| {
            file.write_all(&bytes)?;
            Ok(())
        })?;
        sync(&[&self.dir, &self.root, &self.config])
    }

    pub(super) fn read(&self, mark: Mark, n: usize) -> Result<Option<Marker>> {
        ensure!(self.head.numbers.contains(&n), "unknown receipt row");
        let Some(bytes) = read_leaf(&self.dir, &mark.name(n))? else {
            return Ok(None);
        };
        let value: Marker = serde_json::from_slice(&bytes)?;
        ensure!(
            hex64(&value.id) && hex64(&value.bind),
            "invalid receipt marker"
        );
        Ok(Some(value))
    }
}
