//! Explicit standing consent for ONE local capture policy. No remote action,
//! maintenance command, daemon installation or implicit scheduler startup.
use super::{Problem, LOCAL_WRITES};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf};

/// Share the existing policy-owner exclusion with explicit recovery drills.
#[cfg(all(
    feature = "restic-assurance",
    any(target_os = "macos", target_os = "linux")
))]
pub(super) mod custody;
/// Explicit, separately approved copy. Never called by watch or run-due.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) mod freeze;
/// Private durable checkpoints and cross-process owner exclusion.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod journal;
/// Exercise the same checkpoint format without compiling the Unix journal I/O.
#[cfg(all(test, not(any(target_os = "macos", target_os = "linux"))))]
mod journal {
    pub(super) use super::state::checksum;
}
/// Immutable physical binding and boot identity.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod policy;
/// Optional immutable window, expiry and byte caps for a scoped job (R9).
mod scope;
/// Slot transitions shared by one-shot and foreground execution.
mod state;
#[cfg(test)]
mod tests;
/// Dispatch exclusively through the local capture pipeline.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod worker;
/// Typed journal allocation failures, distinct from a preflight estimate.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod write_error;

/// Never infer unattended consent from the manual operations feature.
pub(crate) const ENABLED: bool = cfg!(feature = "restic-scheduled") && LOCAL_WRITES;

/// Scoped enrolment and review need the assurance build. A build without it
/// refuses to run, renew or review a scoped job rather than ignore its scope.
const ASSURANCE: bool = cfg!(feature = "restic-assurance") && ENABLED;

/// A reservation applies even when a different profile or manual build runs.
/// Never inspect or repair the actual journal to get around the reservation.
pub(super) fn dedicated(repo: &std::path::Path) -> Result<bool, Problem> {
    let parent = repo.parent().ok_or(Problem::Path)?;
    crate::mount::offline::inspection::metadata(&parent.join("rpool-restic-schedule-v1"))
        .map(|entry| entry.is_some())
        .map_err(|_| Problem::Path)
}

/// Refuse to mutate the reserved payload even if its sibling proof is lost.
pub(super) fn frozen(repo: &std::path::Path) -> Result<bool, Problem> {
    if repo
        .file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case("rpool-frozen-repo-v1"))
    {
        return Ok(true);
    }
    let parent = repo.parent().ok_or(Problem::Path)?;
    crate::mount::offline::inspection::metadata(&parent.join("frozen.json"))
        .map(|m| m.is_some())
        .map_err(|_| Problem::Path)
}

/// Bind the local configuration by physical identity, not just by its name.
pub(super) fn profile() -> Result<(u64, u64), Problem> {
    let path = crate::config::app_config_dir().map_err(|_| Problem::Path)?;
    let root = crate::mount::offline::inspection::directory(&path).map_err(|_| Problem::Path)?;
    crate::drive_history::export_local::identity(root.directory()).map_err(|_| Problem::Path)
}

/// No scheduled operation takes a pool or an arbitrary restic command.
#[derive(clap::Args)]
pub(crate) struct Options {
    /// Absolute dedicated repository path; use the exact enrolled spelling.
    #[arg(long)]
    repo: PathBuf,
    /// An explicit operation is required, even in a scheduler-enabled build.
    #[command(subcommand)]
    command: Command,
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ResticSchedule([private inputs])")
    }
}

/// Only the exact slot and snapshot selected by the operator may be copied.
#[derive(clap::Args)]
struct FreezeSelection {
    /// Last successful slot from schedule status in Unix seconds.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    expect_slot: u64,
    /// Complete restic ID from a separate repository inventory.
    #[arg(long)]
    snapshot: String,
    /// New unused bundle directory, separate from the source and repository.
    #[arg(long)]
    to: PathBuf,
}

/// Scheduler verbs, deliberately excluding reset and maintenance.
#[derive(clap::Subcommand)]
enum Command {
    /// Bind an initialized, empty repository and a single stable source directory.
    #[command(alias = "enroll")]
    Enrol {
        /// Selections persisted only on initial enrolment.
        #[command(flatten)]
        inputs: Inputs,
        /// This local repository and its parent are dedicated to this one job.
        #[arg(long)]
        confirm_dedicated: bool,
        /// Authorize recurring local saves of future contents of this source.
        #[arg(long)]
        allow_unattended_backup: bool,
    },
    /// Enrol like `enrol`, bounded by a daily UTC window, expiry and byte caps.
    #[command(alias = "enroll-scoped", hide = !ASSURANCE)]
    EnrolScoped {
        /// Selections persisted only on initial enrolment.
        #[command(flatten)]
        inputs: Inputs,
        /// Immutable bounds enforced at every claim, preview and dispatch.
        #[command(flatten)]
        scope: scope::Scope,
        /// This local repository and its parent are dedicated to this one job.
        #[arg(long)]
        confirm_dedicated: bool,
        /// Authorize bounded recurring local saves of this source.
        #[arg(long)]
        allow_unattended_backup: bool,
    },
    /// Release a scope cap hold after human review; never any other hold.
    #[command(hide = !ASSURANCE)]
    ScopeReview {
        /// Confirm the cause was reviewed; the original scope stays unchanged.
        #[arg(long)]
        confirm_reviewed: bool,
    },
    /// Check once; at most one local save, even after an extended absence.
    RunDue,
    /// Hold the job lock and check periodically in this foreground process.
    Watch,
    /// Renew a clean, unchanged local grant after a verified kernel restart.
    RenewAfterBoot {
        /// Confirm the original dedicated job and skip all elapsed slots.
        #[arg(long)]
        confirm_renew: bool,
    },
    /// Read only the private journal, including alerts; do not run restic.
    Status,
    /// Review copying the entire encrypted generation; no pool access.
    FreezePreview(FreezeSelection),
    /// Materialize the exact previously reviewed bundle without replacing files.
    Freeze {
        /// Same selection and destination as in the preview.
        #[command(flatten)]
        selection: FreezeSelection,
        /// Short-lived local review, not a remote send ticket.
        #[arg(long)]
        confirm: String,
    },
    /// Count snapshots beyond a hypothetical keep-last limit; never remove any.
    RetentionPreview {
        /// Positive hypothetical number retained. No maintenance is authorized.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        keep_last: u64,
    },
}

/// No password material, environment lookups or arbitrary subprocess options.
#[derive(clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    /// Absolute, trusted native restic 0.20.0 executable.
    #[arg(long)]
    executable: PathBuf,
    /// Independently trusted SHA-256 of the executable.
    #[arg(long)]
    sha256: String,
    /// Private local password file, not a password or password command.
    #[arg(long)]
    password_file: PathBuf,
    /// Stable physical local directory; future contents are in scope.
    #[arg(long)]
    source: PathBuf,
    /// Seconds between UTC slots (60 through 31536000), starting after enrolment.
    #[arg(long, value_parser = clap::value_parser!(u64).range(60..=31_536_000))]
    interval_seconds: u64,
}

/// Check the build gate and explicit grant before any I/O.
fn permit(enabled: bool, options: &Options) -> Result<()> {
    ensure!(enabled, Problem::Disabled);
    if let Command::Freeze { confirm, .. } = &options.command {
        ensure!(super::report::object_id(confirm), Problem::Consent);
    }
    ensure!(
        !matches!(
            options.command,
            Command::RenewAfterBoot {
                confirm_renew: false
            }
        ),
        Problem::Consent
    );
    ensure!(
        !matches!(
            options.command,
            Command::ScopeReview {
                confirm_reviewed: false
            }
        ),
        Problem::Consent
    );
    if let Command::EnrolScoped {
        inputs,
        scope,
        confirm_dedicated,
        allow_unattended_backup,
    } = &options.command
    {
        ensure!(
            *confirm_dedicated && *allow_unattended_backup,
            "Both --confirm-dedicated and --allow-unattended-backup are required."
        );
        ensure!(
            (60..=31_536_000).contains(&inputs.interval_seconds) && scope.valid(),
            Problem::Consent
        );
    }
    if let Command::Enrol {
        inputs,
        confirm_dedicated,
        allow_unattended_backup,
    } = &options.command
    {
        ensure!(
            *confirm_dedicated && *allow_unattended_backup,
            "Both --confirm-dedicated and --allow-unattended-backup are required."
        );
        ensure!(
            (60..=31_536_000).contains(&inputs.interval_seconds),
            Problem::Consent
        );
    }
    Ok(())
}

/// Scoped verbs exist only in the assurance build; checked before any I/O.
fn assured(assurance: bool, options: &Options) -> Result<()> {
    ensure!(
        assurance
            || !matches!(
                options.command,
                Command::EnrolScoped { .. } | Command::ScopeReview { .. }
            ),
        Problem::Disabled
    );
    Ok(())
}

/// Fail before even opening the journal. Never propagate private path, serde,
/// system or child-process errors to the application's general error handler.
pub(crate) fn run(options: Options, rclone: &str) -> Result<()> {
    permit(ENABLED, &options)?;
    assured(ASSURANCE, &options)?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let copying = matches!(&options.command, Command::Freeze { .. });
        let previewing = matches!(&options.command, Command::FreezePreview(_));
        worker::dispatch(options, rclone).map_err(|error| {
            // Forward only these fixed, non-identifying categories, never an
            // underlying OS error or context containing paths and selections.
            if let Some(failure) = error.downcast_ref::<write_error::Pressure>() {
                return anyhow::Error::new(*failure);
            }
            // Fixed scope categories carry no path, size, time or ID.
            if let Some(stop) = error.downcast_ref::<scope::Stop>() {
                return anyhow::Error::new(*stop);
            }
            if let Some(refusal) = error.downcast_ref::<scope::Rejected>() {
                return anyhow::Error::new(*refusal);
            }
            if let Some(problem @ Problem::Disabled) = error.downcast_ref::<Problem>() {
                return anyhow::Error::new(*problem);
            }
            if let Some(stop) = error.downcast_ref::<freeze::Stop>() {
                match stop {
                    freeze::Stop::PartialSpace => return anyhow::Error::new(*stop),
                    #[cfg(target_os = "macos")]
                    freeze::Stop::StagingVolume => return anyhow::Error::new(*stop),
                    _ => {}
                }
            }
            if let Some(Problem::Space(fault)) = error.downcast_ref::<Problem>() {
                return anyhow::Error::new(*fault);
            }
            if let Some(fault) = error.downcast_ref::<crate::backup::transfer::space::Fault>() {
                return anyhow::Error::new(*fault);
            }
            if copying {
                return anyhow::anyhow!("Frozen copy not confirmed. Inspect the destination and retain any partial bundle before another action. No pool transfer was started.");
            }
            if previewing {
                return anyhow::anyhow!("Freeze preview unavailable. Check job ownership, slot, snapshot, clock, protected paths and repository stability.");
            }
            anyhow::anyhow!("Schedule stopped: check status, exclusive ownership, clock and protected inputs. Preserve the journal; inspect before any further write.")
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = rclone;
        Err(Problem::Disabled.into())
    }
}
