//! Pinned, read-only view of an enrolled job's repository for incident evidence.
//!
//! Reuses the private journal reader unchanged. The repository root and its
//! `config` are revalidated against the immutable grant's physical pins before
//! and after a caller-supplied probe. Nothing here locks, unlocks, writes,
//! launches a process or reads the source tree, tool or password file.
use super::super::ScheduleReport;
use super::{boot, parent, profile, report, Job, Pins};
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use anyhow::{ensure, Context, Result};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Same bound the scheduler used when it recorded `config_digest`.
const CONFIG_LIMIT: usize = 1_048_576;

/// Reopen the exact repository spelling below the journal's private parent
/// and require the enrolled root and config inode and the config digest.
fn pinned(repo: &Path, pins: &Pins) -> Result<LocalRoot> {
    let base = parent(repo)?;
    let leaf = repo.file_name().and_then(|n| n.to_str()).context("repo")?;
    let root = safe::child(&base, leaf)?;
    crate::backup::outside_config(root.path(), root.path())?;
    ensure!(
        identity(root.directory())? == pins.repository,
        "replaced repository"
    );
    let config = safe::file(&root, "config")?.context("config")?;
    let mut bytes = Vec::new();
    (&config)
        .take(CONFIG_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        (1..=CONFIG_LIMIT).contains(&bytes.len())
            && identity(&config)? == pins.config
            && blake3::hash(&bytes).to_hex().as_str() == pins.config_digest,
        "replaced or changed repository config"
    );
    root.check_path()?;
    Ok(root)
}

/// Verified checkpoint, the stored attempt slot and the probe's result. The
/// probe only receives the pinned root handle; any later drift of the job,
/// profile, repository or config discards the whole observation.
pub(in super::super) fn observe<T>(
    repo: &Path,
    probe: impl FnOnce(&File) -> T,
) -> Result<(ScheduleReport, Option<u64>, T)> {
    let job = Job::open(repo)?;
    let pins = &job.policy.pins;
    ensure!(pins.profile == profile()?, "different profile");
    let root = pinned(repo, pins)?;
    let same_boot = boot()
        .ok()
        .map(|current| current == job.time.renewed_boot.as_deref().unwrap_or(&job.policy.boot));
    let now = crate::utils::now_unix();
    let checkpoint = report(
        &job.time,
        job.policy.inputs.interval_seconds,
        now,
        same_boot,
    );
    let found = probe(root.directory());
    let again = pinned(repo, pins)?;
    ensure!(
        identity(again.directory())? == identity(root.directory())?,
        "replaced repository"
    );
    root.check_path()?;
    job.verify()?;
    ensure!(pins.profile == profile()?, "different profile");
    Ok((checkpoint, job.time.last_attempt_slot, found))
}
