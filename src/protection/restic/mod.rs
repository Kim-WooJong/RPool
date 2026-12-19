//! Read-only observations of an existing, quiescent local restic repository.
//! The CLI and Protection center call `execute` directly. No native backup
//! receipts, pool access, installer, maintenance action or passthrough args.

/// Bounded before/after metadata comparison for a standard local repository.
mod inventory;
/// Physical inputs, executable pinning, and changes during an observation.
mod paths;
/// Fixed external command contract, cancellation and bounded private output.
mod process;
/// Typed, deliberately reduced external reports.
mod report;
#[cfg(test)]
mod tests;

pub(crate) use report::{Data, Report};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// The version whose JSON, dry-run and locking contracts this bridge implements.
const VERSION: &str = "0.20.0";

/// CLI acknowledgement is a one-shot guard, never a persisted option.
#[derive(clap::Args)]
pub(crate) struct Options {
    /// Confirm a trusted, idle local repository; do not run other writers during inspection.
    #[arg(long)]
    confirm_idle: bool,
    /// The same request type the GUI builds without spawning an intermediate CLI.
    #[command(flatten)]
    request: Request,
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ResticOptions([private inputs])")
    }
}

/// Command-line preflight, independent of the engine used by the GUI.
pub(super) enum CliProblem {
    UnsupportedPreview,
    ConfirmIdle,
    Engine(Problem),
}

impl Options {
    pub(super) fn operation(&self) -> &'static str {
        match &self.request.action {
            Action::Snapshots => "protection.restic.snapshots",
            Action::Check { .. } => "protection.restic.check",
            Action::Preview { .. } => "protection.restic.preview",
        }
    }

    pub(super) fn inspect(&self) -> Result<Report, CliProblem> {
        if cfg!(windows) && matches!(&self.request.action, Action::Preview { .. }) {
            return Err(CliProblem::UnsupportedPreview);
        }
        if !self.confirm_idle {
            return Err(CliProblem::ConfirmIdle);
        }
        execute(&self.request, &AtomicBool::new(false)).map_err(CliProblem::Engine)
    }
}

/// All inputs are explicit. Nothing is inferred from a pool, PATH or RESTIC_*.
#[derive(Clone, PartialEq, Eq, clap::Args)]
pub(crate) struct Request {
    /// Absolute path to a trusted, unpacked restic 0.20.0 binary (no scripts or links).
    #[arg(long)]
    pub executable: PathBuf,
    /// Independently trusted SHA-256 of the executable, not its distribution archive.
    #[arg(long)]
    pub sha256: String,
    /// Existing physical local repository, not a URL or mounted RPool folder.
    #[arg(long = "repo")]
    pub repository: PathBuf,
    /// Owner-only local file containing one password line. Never pass a password here.
    #[arg(long)]
    pub password_file: PathBuf,
    /// Only repository inspection and simulation are offered.
    #[command(subcommand)]
    pub action: Action,
}

/// The complete allowlist of external operations. No write variant.
#[derive(Clone, PartialEq, Eq, clap::Subcommand)]
pub(crate) enum Action {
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

/// A small public error vocabulary. Never forward subprocess diagnostics or paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    /// A path is unsafe, unavailable, overlapping or no longer stable.
    Path,
    /// The executable is untrusted or could not be invoked.
    Binary,
    /// Credential input failed access checks or restic rejected it.
    Password,
    /// A repository lock or a changed repository invalidated the observation.
    Busy,
    /// The tool did not confirm the supported JSON contract.
    Version,
    /// restic reported a partial operation, even if it printed a summary.
    Incomplete,
    /// The user requested cancellation.
    Cancelled,
    /// The subprocess exceeded the deadline.
    Timeout,
    /// The allowed output or repository inventory bound was exceeded.
    Limit,
    /// Output could not prove the requested observation.
    Output,
    /// A check, process or I/O operation failed.
    Failed,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Path => "Use distinct, protected local paths and an existing repository without links or nested mounts.",
            Self::Binary => "Check the absolute path and trusted SHA-256 of the native restic executable.",
            Self::Password => "Check the private password file, its permissions and the repository password.",
            Self::Busy => "Repository locked or changed. Stop other writers before inspection.",
            Self::Version => "This integration requires restic 0.20.0.",
            Self::Incomplete => "Incomplete operation: not all sources could be read.",
            Self::Cancelled => "Inspection cancelled. No result accepted.",
            Self::Timeout => "The restic time limit was reached. No result accepted.",
            Self::Limit => "Repository or report exceeded the inspection limit.",
            Self::Output => "Invalid or incomplete restic report. No result accepted.",
            Self::Failed => "Restic inspection failed. No success or recovery claim is available.",
        })
    }
}
impl std::error::Error for Problem {}

/// Observe cancellation even between phases, before credentials or results move.
fn checkpoint(cancel: &AtomicBool) -> Result<(), Problem> {
    if cancel.load(Ordering::Acquire) {
        Err(Problem::Cancelled)
    } else {
        Ok(())
    }
}

/// Process one user-confirmed request. The caller owns the cancellation flag.
pub(crate) fn execute(request: &Request, cancel: &AtomicBool) -> Result<Report, Problem> {
    // restic 0.20's archiver.newDeviceMap explicitly refuses Windows. Never
    // remove --one-file-system merely to make the dry run appear to work.
    if cfg!(windows) && matches!(request.action, Action::Preview { .. }) {
        return Err(Problem::Path);
    }
    checkpoint(cancel)?;
    let selection = paths::Selection::open(request, cancel)?;
    let work = selection.scratch()?;
    let version = process::version(request, work.path(), cancel)?;
    report::version(&version.0)?;
    selection.recheck(request, cancel)?;
    let bytes = process::observe(request, selection.password()?, work.path(), cancel)?;
    let data = report::decode(&request.action, &bytes.0)?;
    selection.finish(request, &data, cancel)?;
    checkpoint(cancel)?;
    Ok(Report::new(data))
}

/// CLI entry point. Do not print raw JSON or failed operation details.
pub(super) fn run(options: Options) -> anyhow::Result<()> {
    let report = options.inspect().map_err(|error| match error {
        CliProblem::UnsupportedPreview => anyhow::anyhow!(
            "Restic preview requires the one-filesystem boundary available on macOS and Linux."
        ),
        CliProblem::ConfirmIdle => anyhow::anyhow!("Confirm exclusive, idle access with --confirm-idle first."),
        CliProblem::Engine(problem) => anyhow::Error::from(problem),
    })?;
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}
