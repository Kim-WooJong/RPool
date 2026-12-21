//! Published-file protection audit and opt-in local capacity observations.
use anyhow::{Context, Result};
use clap::{Subcommand, ValueEnum};
use std::path::PathBuf;

pub(crate) mod assistant;
mod files;
/// Optional, local evidence readers. No background tasks or storage mutations.
#[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
pub(crate) mod readiness;
/// Shared private input pins, never a grant to contact a remote or restore.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod recovery_input;
/// Local checks using a user-selected external restic executable. Writers,
/// the scheduler and pool transfers exist only in explicit development builds.
pub(crate) mod restic;
mod trend;

/// Read-only protection views, except for an explicit capacity observation.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// Report to produce.
    #[command(subcommand)]
    command: Command,
}

impl Args {
    /// Local inspections need neither a pool lease nor command history. Gated
    /// restic writers, the scheduler, recovery and plan retirement acquire the
    /// location lease themselves, in their own lock order, for CLI and GUI alike.
    pub(crate) fn is_local_restic(&self) -> bool {
        match &self.command {
            Command::Restic(_) => true,
            #[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
            Command::Assurance(_) => true,
            #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
            Command::Readiness(_) => true,
            #[cfg(all(
                feature = "restic-scheduled",
                feature = "restic-operations",
                any(target_os = "macos", target_os = "linux")
            ))]
            Command::Schedule(_) => true,
            #[cfg(all(
                feature = "restic-operations",
                feature = "strict-sftp-candidate",
                any(target_os = "macos", target_os = "linux")
            ))]
            Command::Recovery(_) | Command::RetirePlan(_) => true,
            _ => false,
        }
    }
}

/// Commands available under `protection`.
#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect an idle local restic repository or estimate a backup without saving it.
    Restic(restic::Options),
    /// Review independent recovery evidence, run an explicit drill or preview retention.
    #[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
    Assurance(restic::assurance::Options),
    /// Inspect a local schedule checkpoint or a separately authenticated recovery record.
    #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
    Readiness(readiness::Options),
    /// Enrol or run a dedicated local backup schedule. Never sends to a pool.
    #[cfg(all(
        feature = "restic-scheduled",
        feature = "restic-operations",
        any(target_os = "macos", target_os = "linux")
    ))]
    Schedule(restic::schedule::Options),
    /// Use a separately authenticated recovery record on a new computer.
    #[cfg(all(
        feature = "restic-operations",
        feature = "strict-sftp-candidate",
        any(target_os = "macos", target_os = "linux")
    ))]
    Recovery(restic::recovery::Options),
    /// Retire an exact, never-dispatched plan locally, retaining the journal.
    #[cfg(all(
        feature = "restic-operations",
        feature = "strict-sftp-candidate",
        any(target_os = "macos", target_os = "linux")
    ))]
    RetirePlan(restic::retirement::Options),
    /// List files with protection gaps in the committed, published namespace.
    Files {
        /// Saved pool name.
        pool: String,
        /// Select this workspace's published generation, never its local overlay.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Audit only this exact visible namespace path (relative to the root).
        #[arg(long)]
        path: Option<String>,
        /// Object evidence: manifest only, stat/size, or full shard BLAKE3.
        #[arg(long, value_enum, default_value = "size")]
        check: Check,
    },
    /// Analyze a pool's quota history; query and append only with --observe.
    Trend {
        /// Saved pool name (local history scope when not observing).
        pool: String,
        /// Explicit local JSON Lines file, dedicated to this pool.
        #[arg(long)]
        history: PathBuf,
        /// Query account quotas and append a UTC observation before analysis.
        #[arg(long)]
        observe: bool,
    },
}

/// How much evidence to obtain from storage.
#[derive(Clone, Copy, Debug, ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum Check {
    Metadata,
    Size,
    Full,
}

/// Resolve and validate a saved policy without modifying configuration.
fn policy(name: &str) -> Result<crate::models::PoolDefinition> {
    crate::pool::validate_pool_name(name)?;
    let policy = crate::pool::load_pool_store()
        .map_err(|_| anyhow::anyhow!("saved pool definitions could not be read"))?
        .pools
        .remove(name)
        .context("saved pool not found")?;
    crate::pool::validate_pool(&policy)
        .map_err(|_| anyhow::anyhow!("invalid saved pool definition"))?;
    Ok(policy)
}

/// CLI entry point, invoked by application dispatch.
pub(crate) fn run(rclone: &str, args: Args) -> Result<()> {
    match args.command {
        Command::Restic(options) => restic::run(options, rclone),
        #[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
        Command::Assurance(options) => restic::assurance::run(options, rclone),
        #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
        Command::Readiness(options) => readiness::run(options),
        #[cfg(all(
            feature = "restic-scheduled",
            feature = "restic-operations",
            any(target_os = "macos", target_os = "linux")
        ))]
        Command::Schedule(options) => restic::schedule::run(options, rclone),
        #[cfg(all(
            feature = "restic-operations",
            feature = "strict-sftp-candidate",
            any(target_os = "macos", target_os = "linux")
        ))]
        Command::Recovery(options) => restic::recovery::run(options, rclone),
        #[cfg(all(
            feature = "restic-operations",
            feature = "strict-sftp-candidate",
            any(target_os = "macos", target_os = "linux")
        ))]
        Command::RetirePlan(options) => restic::retirement::run(options),
        Command::Files { pool, workspace, path, check } => {
            files::run(rclone, &pool, workspace.as_deref(), path.as_deref(), check)
        }
        Command::Trend { pool, history, observe } => trend::run(rclone, &pool, &history, observe),
    }
}
