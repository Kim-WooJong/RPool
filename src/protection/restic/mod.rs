//! The CLI, the Protection center and the assistant share one restic bridge.
//! Default builds only inspect. Explicit, non-default lab builds on macOS or
//! Linux can mutate a local repository; only those that also contain strict
//! SFTP routes can use a pool. The assistant is restricted to `ReadOptions`.

/// Shared operation and authorization vocabulary.
mod action;
/// Explicit recovery evidence and restore drills; never an assistant option.
#[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
pub(crate) mod assurance;
/// Read-only calendar and capacity decisions for an authenticated inventory.
#[cfg(all(feature = "restic-assurance", any(target_os = "macos", target_os = "linux")))]
mod retention;
/// Local capture, generation approval and exact-ID reconciliation.
mod capture;
/// Strict mount-free repository replication and recovery.
mod delivery;
/// Bounded before/after metadata comparison for a standard local repository.
mod inventory;
/// Physical inputs, executable pinning, and changes during an observation.
mod paths;
/// Fixed external command contract, cancellation and bounded private output.
mod process;
/// Authenticated, independently held recovery records for a clean machine.
/// Its CLI exists only in builds with pool writes; the GUI uses `open_record`.
#[cfg_attr(
    not(all(
        feature = "restic-operations",
        feature = "strict-sftp-candidate",
        any(target_os = "macos", target_os = "linux")
    )),
    allow(dead_code)
)]
pub(crate) mod recovery;
/// Typed, deliberately reduced external reports.
mod report;
/// Validate snapshot trees and recover into unused private paths.
mod restore;
/// Release an unsent plan without discarding the previous journal.
#[cfg_attr(
    not(all(
        feature = "restic-operations",
        feature = "strict-sftp-candidate",
        any(target_os = "macos", target_os = "linux")
    )),
    allow(dead_code)
)]
pub(crate) mod retirement;
/// Opt-in local service with a separate, durable scheduling journal.
#[cfg_attr(
    not(all(
        feature = "restic-scheduled",
        feature = "restic-operations",
        any(target_os = "macos", target_os = "linux")
    )),
    allow(dead_code)
)]
pub(crate) mod schedule;
/// Common restic process and pinned selection for one operation.
mod session;
#[cfg(test)]
mod tests;

pub(crate) use action::{Action, Inspection, Target};
pub(crate) use report::{Data, Report};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// The version whose JSON, dry-run and locking contracts this bridge implements.
const VERSION: &str = "0.20.0";

/// Gated until real two-generation capture and restore are qualified. Restic
/// cannot enforce the same one-filesystem source boundary on Windows.
pub(crate) const LOCAL_WRITES: bool = cfg!(all(
    feature = "restic-operations",
    any(target_os = "macos", target_os = "linux")
));
/// A release cannot opt into remote writes via a runtime flag alone, and the
/// strict route feature alone never enables a restic write.
pub(crate) const POOL_WRITES: bool = LOCAL_WRITES && crate::backup::STRICT_ROUTES;

/// Shared explicit inputs for the command line. Nothing is inferred from a
/// pool, PATH or RESTIC_*.
#[derive(Clone, PartialEq, Eq, clap::Args)]
pub(crate) struct Inputs {
    /// Absolute path to a trusted, unpacked restic 0.20.0 binary (no scripts or links).
    #[arg(long)]
    executable: PathBuf,
    /// Independently trusted SHA-256 of the executable, not its distribution archive.
    #[arg(long)]
    sha256: String,
    /// Existing physical local repository, not a URL or mounted RPool folder.
    #[arg(long = "repo")]
    repository: PathBuf,
    /// Owner-only local file containing one password line. Never pass a password here.
    #[arg(long)]
    password_file: PathBuf,
}

impl Inputs {
    /// Bind the parsed verb without any other source of options.
    fn request(&self, action: Action) -> Request {
        Request {
            executable: self.executable.clone(),
            sha256: self.sha256.clone(),
            repository: self.repository.clone(),
            password_file: self.password_file.clone(),
            action,
        }
    }
}

/// Inspection only, by construction: the verb type has no writer, scheduler,
/// pool or approval variant. Used by the assistant in every build and by the
/// command line in builds without local restic writes.
#[derive(clap::Args)]
pub(crate) struct ReadOptions {
    /// Confirm a trusted, idle local repository; do not run other writers during inspection.
    #[arg(long)]
    confirm_idle: bool,
    /// Explicit local selections.
    #[command(flatten)]
    inputs: Inputs,
    /// Only repository inspection and simulation are offered.
    #[command(subcommand)]
    action: Inspection,
}

impl fmt::Debug for ReadOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ResticOptions([private inputs])")
    }
}

/// Command-line and assistant preflight, independent of the engine used by the GUI.
pub(super) enum CliProblem {
    UnsupportedPreview,
    ConfirmIdle,
    Engine(Problem),
}

impl ReadOptions {
    pub(super) fn operation(&self) -> &'static str {
        match &self.action {
            Inspection::Snapshots => "protection.restic.snapshots",
            Inspection::Check { .. } => "protection.restic.check",
            Inspection::Preview { .. } => "protection.restic.preview",
        }
    }

    /// Never reaches `execute`; a preview here cannot issue an approval.
    pub(super) fn inspect(&self) -> Result<Report, CliProblem> {
        if cfg!(windows) && matches!(&self.action, Inspection::Preview { .. }) {
            return Err(CliProblem::UnsupportedPreview);
        }
        if !self.confirm_idle {
            return Err(CliProblem::ConfirmIdle);
        }
        let request = self.inputs.request(self.action.clone().into());
        inspect(&request, &AtomicBool::new(false)).map_err(CliProblem::Engine)
    }

    /// CLI entry point. Do not print raw JSON or failed operation details.
    #[cfg_attr(
        all(
            feature = "restic-operations",
            any(target_os = "macos", target_os = "linux")
        ),
        allow(dead_code)
    )]
    fn run(self, _rclone: &str) -> anyhow::Result<()> {
        let report = self.inspect().map_err(|error| match error {
            CliProblem::UnsupportedPreview => anyhow::anyhow!(
                "Restic preview requires the one-filesystem boundary available on macOS and Linux."
            ),
            CliProblem::ConfirmIdle => {
                anyhow::anyhow!("Confirm exclusive, idle access with --confirm-idle first.")
            }
            CliProblem::Engine(problem) => anyhow::Error::from(problem),
        })?;
        println!("{}", serde_json::to_string(&report)?);
        Ok(())
    }
}

/// Explicit development CLI. Compiled only where local writes are possible.
#[cfg(all(
    feature = "restic-operations",
    any(target_os = "macos", target_os = "linux")
))]
#[derive(clap::Args)]
pub(crate) struct WriteOptions {
    /// Confirm a trusted, idle local repository; do not run other writers during the operation.
    #[arg(long)]
    confirm_idle: bool,
    /// Explicit local selections.
    #[command(flatten)]
    inputs: Inputs,
    /// One explicitly authorized operation; each write is gated again before I/O.
    #[command(subcommand)]
    action: Action,
}

#[cfg(all(
    feature = "restic-operations",
    any(target_os = "macos", target_os = "linux")
))]
impl fmt::Debug for WriteOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ResticOptions([private inputs])")
    }
}

#[cfg(all(
    feature = "restic-operations",
    any(target_os = "macos", target_os = "linux")
))]
impl WriteOptions {
    /// CLI entry point. Do not print raw JSON or failed operation details.
    fn run(self, rclone: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.confirm_idle,
            "Confirm exclusive, idle access with --confirm-idle first."
        );
        let report = execute(
            &self.inputs.request(self.action),
            rclone,
            &AtomicBool::new(false),
        )?;
        println!("{}", serde_json::to_string(&report)?);
        Ok(())
    }
}

/// The command line parses write verbs only in explicit local-write builds.
#[cfg(all(
    feature = "restic-operations",
    any(target_os = "macos", target_os = "linux")
))]
pub(crate) type Options = WriteOptions;
/// Default and Windows builds keep exactly the inspection-only verbs.
#[cfg(not(all(
    feature = "restic-operations",
    any(target_os = "macos", target_os = "linux")
)))]
pub(crate) type Options = ReadOptions;

/// All inputs are explicit. Nothing is inferred from a pool, PATH or RESTIC_*.
#[derive(Clone, PartialEq, Eq, clap::Args)]
pub(crate) struct Request {
    /// Absolute path to a trusted, unpacked restic 0.20.0 binary (no scripts or links).
    #[arg(long)]
    pub executable: PathBuf,
    /// Independently trusted SHA-256 of the executable, not its distribution archive.
    #[arg(long)]
    pub sha256: String,
    /// Physical local repository (a NEW path only for pool-recover); never a URL.
    #[arg(long = "repo")]
    pub repository: PathBuf,
    /// Owner-only local file containing one password line. Never pass a password here.
    #[arg(long)]
    pub password_file: PathBuf,
    /// One explicitly authorized operation.
    #[command(subcommand)]
    pub action: Action,
}

/// A small public error vocabulary. Never forward subprocess diagnostics or paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    /// Required build gate or platform support is missing.
    Disabled,
    /// No exact approval, full ID or independent recovery ticket was supplied.
    Consent,
    /// The selection no longer matches the plan.
    Changed,
    /// A local space check refused the operation before payload writes.
    Space(crate::backup::transfer::space::Fault),
    /// A write might already have taken effect; never retry automatically.
    Unconfirmed,
    /// A new destination may contain partial data. Do not reuse it.
    PartialRestore,
    /// Restic may have committed an incomplete snapshot despite its failure exit.
    PartialBackup,
    /// Repository checks or fixed-route planning failed before publication.
    Transfer,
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
        let message = match self {
            Self::Space(fault) => return fmt::Display::fmt(fault, f),
            Self::Disabled => "This operation requires an explicitly enabled development build on a supported platform.",
            Self::Consent => "Exact confirmation, snapshot ID or trusted transfer ticket required.",
            Self::Changed => "Inputs changed or approval does not match. Review a fresh plan before any new operation.",
            Self::Unconfirmed => "A write may have taken effect. Preserve the journal and ticket. Inspect before retrying; do not start another write.",
            Self::PartialRestore => "Recovery is not confirmed. Preserve any incomplete staging folder or output and use a different new folder.",
            Self::PartialBackup => "Some sources could not be read. A partial snapshot may exist; list and inspect it before proceeding.",
            Self::Transfer => "Strict transfer preflight failed. Check the dedicated copy, fixed routes and selected generation.",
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
        };
        f.write_str(message)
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

/// Read-only engine for the assistant and default CLI. It never takes the
/// repository lock for capture, never issues an approval and never reaches a
/// writer, even in development builds.
fn inspect(request: &Request, cancel: &AtomicBool) -> Result<Report, Problem> {
    if !request.action.read_only() {
        return Err(Problem::Consent);
    }
    request.action.permit()?;
    checkpoint(cancel)?;
    let s = session::Session::open(request, cancel)?;
    let data = s.read(&request.action)?;
    Ok(Report::new(data))
}

/// Process one user-confirmed request. Pool recovery alone starts with no repository.
pub(crate) fn execute(
    request: &Request,
    rclone: &str,
    cancel: &AtomicBool,
) -> Result<Report, Problem> {
    request.action.permit()?;
    checkpoint(cancel)?;
    if let Action::PoolRecover { target, ticket, .. } = &request.action {
        return delivery::recover(request, rclone, target, ticket, cancel).map(Report::new);
    }
    let s = session::Session::open(request, cancel)?;
    let data = match &request.action {
        Action::Snapshots | Action::Check { .. } => s.read(&request.action)?,
        Action::Preview { .. } => capture::preview(&s)?,
        Action::Backup { source, confirm } => capture::save(&s, source, confirm)?,
        Action::Restore { snapshot, to, .. } => restore::restore(&s, snapshot, to)?,
        Action::PoolPlan { target } => delivery::transfer(&s, rclone, target, None)?,
        Action::PoolSend { target, ticket } => {
            delivery::transfer(&s, rclone, target, Some((ticket, false)))?
        }
        Action::PoolResume { target, ticket } => {
            delivery::transfer(&s, rclone, target, Some((ticket, true)))?
        }
        Action::PoolRecover { .. } => return Err(Problem::Consent),
    };
    Ok(Report::new(data))
}

/// CLI entry point for the build's verb set.
pub(super) fn run(options: Options, rclone: &str) -> anyhow::Result<()> {
    options.run(rclone)
}
