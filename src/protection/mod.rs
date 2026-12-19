//! Published-file protection audit and opt-in local capacity observations.
use anyhow::{Context, Result};
use clap::{Subcommand, ValueEnum};
use std::path::PathBuf;

pub(crate) mod assistant;
mod files;
/// Local-only checks using a user-selected external restic executable.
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
    /// Only this subcommand bypasses the pool lease and never uses pool configuration.
    pub(crate) fn is_local_restic(&self) -> bool {
        matches!(&self.command, Command::Restic(_))
    }
}

/// Commands available under `protection`.
#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect an idle local restic repository or estimate a backup without saving it.
    Restic(restic::Options),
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
        Command::Restic(options) => restic::run(options),
        Command::Files { pool, workspace, path, check } => {
            files::run(rclone, &pool, workspace.as_deref(), path.as_deref(), check)
        }
        Command::Trend { pool, history, observe } => trend::run(rclone, &pool, &history, observe),
    }
}
