//! Explicit user intent, shared by the CLI and the desktop card. No free-form
//! restic flags, implicit updates, default pool or automatic retries.
use super::{Problem, LOCAL_WRITES, POOL_WRITES};
use std::path::PathBuf;

/// The complete protected target of a restic repository replica.
#[derive(Clone, PartialEq, Eq, clap::Args)]
pub(crate) struct Target {
    /// Existing pool with an explicit fixed route for every encrypted destination.
    #[arg(long)]
    pub pool: String,
    /// Protected strict SFTP routing file; never use the legacy writer.
    #[arg(long = "sftp-routes")]
    pub routes: PathBuf,
    /// Required full restic snapshot ID. The WHOLE repository will be transferred.
    #[arg(long)]
    pub snapshot: String,
}

/// The complete read-only allowlist. It has no write, approval, schedule or
/// pool variant, so a parser built on it cannot accept one in any build.
#[derive(Clone, PartialEq, Eq, clap::Subcommand)]
pub(crate) enum Inspection {
    /// List full snapshot IDs and original timestamps, without paths, tags or host names.
    Snapshots,
    /// Check the structure of this idle repository. Does not perform a restore.
    Check {
        /// Additionally read all data packs; can be slow and I/O intensive.
        #[arg(long)]
        read_data: bool,
    },
    /// Estimate new, changed and unchanged files; no snapshot will be saved.
    #[command(hide = cfg!(windows))]
    Preview {
        /// Absolute path to one local folder, separate from the repository and password file.
        #[arg(long)]
        source: PathBuf,
    },
}

impl From<Inspection> for Action {
    fn from(value: Inspection) -> Self {
        match value {
            Inspection::Snapshots => Self::Snapshots,
            Inspection::Check { read_data } => Self::Check { read_data },
            Inspection::Preview { source } => Self::Preview { source },
        }
    }
}

/// Operations allowed by the installed build. Hidden flags cannot bypass the gates.
#[derive(Clone, PartialEq, Eq, clap::Subcommand)]
pub(crate) enum Action {
    /// List full snapshot IDs and original timestamps without paths, tags or host names.
    Snapshots,
    /// Check the structure of this idle repository. Does not perform a restore.
    Check {
        /// Additionally read all data packs; can be slow and I/O intensive.
        #[arg(long)]
        read_data: bool,
    },
    /// Estimate new, changed and unchanged files; no snapshot will be saved.
    #[command(hide = cfg!(windows))]
    Preview {
        /// Absolute local source, separate from the repository and password file.
        #[arg(long)]
        source: PathBuf,
    },
    /// Create one local snapshot using the exact inputs approved by preview.
    #[command(hide = !LOCAL_WRITES)]
    Backup {
        /// Same physical source folder as the preceding preview.
        #[arg(long)]
        source: PathBuf,
        /// Full approval digest returned by preview, not a restic snapshot ID.
        #[arg(long)]
        confirm: String,
    },
    /// Verify and restore a single exact restic snapshot to a new directory.
    #[command(hide = !LOCAL_WRITES)]
    Restore {
        /// Complete 64-digit restic snapshot ID; never latest or a prefix.
        #[arg(long)]
        snapshot: String,
        /// Unused path under a protected physical parent. No merge or reuse.
        #[arg(long)]
        to: PathBuf,
        /// Authorize this plaintext restoration.
        #[arg(long)]
        confirm_restore: bool,
    },
    /// Plan a mount-free transfer of an entire dedicated encrypted repository.
    #[command(hide = !POOL_WRITES)]
    PoolPlan {
        /// Explicit pool binding and required restoration point.
        #[command(flatten)]
        target: Target,
    },
    /// Publish the exact approved generation using the strict storage engine.
    #[command(hide = !POOL_WRITES)]
    PoolSend {
        /// Same target as pool-plan.
        #[command(flatten)]
        target: Target,
        /// Approve the exact ticket kept independently from pool-plan.
        #[arg(long)]
        ticket: String,
    },
    /// Reconcile only the previously approved generation, never start a new one.
    #[command(hide = !POOL_WRITES)]
    PoolResume {
        /// Same target as pool-plan.
        #[command(flatten)]
        target: Target,
        /// Original trusted plan ticket.
        #[arg(long)]
        ticket: String,
    },
    /// Recover the exact repository replica into the NEW path given by --repo.
    #[command(hide = !POOL_WRITES)]
    PoolRecover {
        /// Exact source pool, protected routes and required restic snapshot.
        #[command(flatten)]
        target: Target,
        /// Independently retained ticket, not a latest alias.
        #[arg(long)]
        ticket: String,
        /// Confirm remote reads and creation of a new local encrypted repository.
        #[arg(long)]
        confirm_recover: bool,
    },
}

impl Action {
    /// Repository inspection or dry-run simulation only.
    pub(super) fn read_only(&self) -> bool {
        matches!(
            self,
            Self::Snapshots | Self::Check { .. } | Self::Preview { .. }
        )
    }

    /// Gate *before* any credential, pool, subprocess or filesystem operation.
    /// restic 0.20's archiver.newDeviceMap explicitly refuses Windows. Never
    /// remove --one-file-system merely to make the dry run appear to work; the
    /// existing Windows result stays a path refusal.
    pub(super) fn permit(&self) -> Result<(), Problem> {
        match self {
            Self::Preview { .. } if cfg!(windows) => Err(Problem::Path),
            Self::Snapshots | Self::Check { .. } | Self::Preview { .. } => Ok(()),
            Self::Backup { .. } | Self::Restore { .. } if !LOCAL_WRITES => Err(Problem::Disabled),
            Self::Backup { confirm, .. } if !super::report::object_id(confirm) => {
                Err(Problem::Consent)
            }
            Self::Restore {
                confirm_restore: false,
                ..
            } => Err(Problem::Consent),
            Self::Backup { .. } | Self::Restore { .. } => Ok(()),
            _ if !POOL_WRITES => Err(Problem::Disabled),
            Self::PoolRecover {
                confirm_recover: false,
                ..
            } => Err(Problem::Consent),
            _ => Ok(()),
        }
    }
}
