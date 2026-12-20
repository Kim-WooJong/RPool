//! Read local evidence only. Neither the CLI nor the desktop can invoke a writer
//! through this module. The assistant only has schedule and alert projections.
mod alerts;
/// Human-only, explicit and local incident observation, not a recovery grant.
pub(crate) mod incident;
mod recovery;
mod report;
mod schedule;

pub(crate) use alerts::AlertKind;
use anyhow::{ensure, Result};
pub(crate) use report::{Clock, Phase, Report, ScheduleReport};
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Match the existing recovery record's pool bounds in both CLI and desktop.
/// A transfer ID has a different grammar and must not limit the pool label.
pub(crate) fn valid_recovery_pool(name: &str) -> bool {
    name.len() <= 255 && !name.ends_with('.') && crate::pool::validate_pool_name(name).is_ok()
}

/// Single explicit observation. Do not include the operator's inputs in diagnostics.
#[derive(clap::Args)]
pub(super) struct Options {
    #[command(subcommand)]
    command: Command,
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Readiness([private inputs])")
    }
}

#[derive(clap::Subcommand)]
enum Command {
    /// Inspect an existing checkpoint; never run a backup or launch restic.
    Schedule {
        /// Exact absolute repository path from the original schedule.
        #[arg(long)]
        repo: PathBuf,
    },
    /// Read a redacted local alert and operator action, without starting a job.
    Alerts {
        /// Exact absolute repository path registered by the operator.
        #[arg(long)]
        repo: PathBuf,
    },
    /// Inspect journal and repository lock evidence once, without running restic.
    Incident {
        /// Exact enrolled repository path, on the original profile.
        #[arg(long)]
        repo: PathBuf,
        /// Count unverified snapshot objects only when safe; never return IDs.
        #[arg(long)]
        count_snapshots: bool,
    },
    /// Authenticate the selected local record and compare all three independent pins.
    Recovery {
        /// Absolute path to the independently stored record.
        #[arg(long)]
        record: PathBuf,
        /// Path to the separate private key file. Never supply key bytes.
        #[arg(long)]
        key_file: PathBuf,
        /// Independently recorded pool name, case sensitive.
        #[arg(long)]
        expect_pool: String,
        /// Full RPool transfer index ID from your own records.
        #[arg(long)]
        expect_archive: String,
        /// Full restic snapshot ID, not a prefix or latest.
        #[arg(long)]
        expect_snapshot: String,
    },
}

/// No caller-supplied names, paths or secret material in either outcome.
fn checked_status(repo: &Path) -> Result<ScheduleReport> {
    let status = schedule::inspect(repo)
        .map_err(|_| anyhow::anyhow!("schedule checkpoint unavailable or invalid"))?;
    ensure!(status.valid(), "inconsistent schedule checkpoint");
    Ok(status)
}

/// A missing or unusable journal is an error, never an all-clear message.
pub(super) fn alert_data(repo: &Path) -> Result<serde_json::Value> {
    Ok(checked_status(repo)?.alert_data())
}

/// Deliberately not a generic dispatcher. Recovery evidence is human-only.
pub(super) fn schedule_data(repo: &Path) -> Result<serde_json::Value> {
    Ok(serde_json::to_value(
        Report::Schedule(checked_status(repo)?).envelope(),
    )?)
}

pub(super) fn run(options: Options) -> Result<()> {
    let report = match options.command {
        Command::Schedule { repo } => Report::Schedule(checked_status(&repo)?),
        Command::Alerts { repo } => {
            let alert = alert_data(&repo)?;
            writeln!(io::stdout().lock(), "{alert}")?;
            return Ok(());
        }
        Command::Incident { repo, count_snapshots } => {
            let mut bytes = incident::inspect(&repo, count_snapshots)
                .and_then(|observation| observation.encode())
                .map_err(|_| anyhow::anyhow!("Incident evidence unavailable. Preserve the original repository and journal. Check the original profile and path; do not retry or remove locks."))?;
            bytes.push(b'\n');
            io::stdout().lock().write_all(&bytes)?;
            return Ok(());
        }
        Command::Recovery {
            record,
            key_file,
            expect_pool,
            expect_archive,
            expect_snapshot,
        } => {
            recovery::inspect(
                &record,
                &key_file,
                &expect_pool,
                &expect_archive,
                &expect_snapshot,
            )
            .map_err(|_| anyhow::anyhow!("recovery record or expected selection not verified"))?;
            Report::Recovery
        }
    };
    let mut bytes = serde_json::to_vec(&report.envelope())?;
    bytes.push(b'\n');
    io::stdout().lock().write_all(&bytes)?;
    Ok(())
}
