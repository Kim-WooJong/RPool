//! Portable, authenticated recovery selection. Neither an access credential nor
//! a settings importer. Repository recovery and plaintext restore never chain.
mod files;
mod record;
#[cfg(test)]
mod tests;

use super::{execute, paths, Action, Problem, Request, Target, POOL_WRITES};
use anyhow::Context;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// No operation or file location is inferred from an existing profile.
#[derive(clap::Args)]
pub(crate) struct Options {
    /// Exactly one local record or recovery operation.
    #[command(subcommand)]
    command: Command,
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryOptions([private inputs])")
    }
}

/// Both files must be selected explicitly, including on the new PC.
#[derive(clap::Args)]
struct Inputs {
    /// Absolute protected recovery record path; must not exist for seal.
    #[arg(long)]
    record: PathBuf,
    /// Independent private file of exactly 32 random raw bytes, NOT a password.
    #[arg(long)]
    key_file: PathBuf,
}

/// Machine-local inputs, never sourced from the portable record.
#[derive(clap::Args)]
struct Local {
    /// Absolute path to a trusted native restic 0.20.0 binary.
    #[arg(long)]
    executable: PathBuf,
    /// Independently trusted SHA-256 of that binary.
    #[arg(long)]
    sha256: String,
    /// Separate private restic password file, not the record authentication key.
    #[arg(long)]
    password_file: PathBuf,
    /// New unused path for recover-repository; idle local repository for restore-files.
    #[arg(long)]
    repo: PathBuf,
    /// Confirm exclusive access, no other writers and stable input files.
    #[arg(long)]
    confirm_idle: bool,
}

/// Non-interchangeable authorizations. There is no automatic follow-up action.
#[derive(clap::Subcommand)]
enum Command {
    /// Authenticate a trusted transfer selection, without checking remote availability.
    Seal {
        /// New record and existing, independently provisioned key file.
        #[command(flatten)]
        inputs: Inputs,
        /// Independently trusted R4 transfer details; never imported from a provider.
        #[command(flatten)]
        selection: record::Selection,
        /// I trust these exact inputs and authorize creation of this new record.
        #[arg(long)]
        confirm_seal: bool,
    },
    /// Authenticate and show IDs only. No pool, restic, or restore access.
    Inspect(Inputs),
    /// Read the exact pool archive and verify a NEW encrypted local repository.
    RecoverRepository {
        /// Protected record and independent key.
        #[command(flatten)]
        inputs: Inputs,
        /// Local tool, credentials and an unused repository path.
        #[command(flatten)]
        local: Local,
        /// Independently configured protected strict routing document on this PC.
        #[arg(long)]
        sftp_routes: PathBuf,
        /// Authorize recovery by repeating the exact trusted RPool archive ID.
        #[arg(long, value_name = "ARCHIVE")]
        confirm_recover: String,
    },
    /// Verify and restore plaintext from an idle repository into a NEW folder.
    RestoreFiles {
        /// Protected record and independent key.
        #[command(flatten)]
        inputs: Inputs,
        /// Local tool, credentials and existing repository.
        #[command(flatten)]
        local: Local,
        /// New, unused plaintext output path; no merging.
        #[arg(long)]
        to: PathBuf,
        /// Authorize plaintext restore by repeating the exact trusted restic ID.
        #[arg(long, value_name = "SNAPSHOT")]
        confirm_restore: String,
    },
}

/// Only the verified, portable R4 selection. No serialized paths, executable,
/// connection settings, credentials or write authorizations.
pub(crate) struct Verified {
    /// Exact, case-sensitive pool label.
    pub pool: String,
    /// Required full restic snapshot identifier.
    pub snapshot: String,
    /// Canonical transfer ticket for this pool and snapshot.
    pub ticket: String,
    /// Exact RPool index ID bound by the ticket.
    pub archive: String,
}

impl fmt::Debug for Verified {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Verified([private selection])")
    }
}

/// Even local inspection belongs to the gated recovery feature.
fn enabled() -> Result<(), Problem> {
    if !POOL_WRITES {
        return Err(Problem::Disabled);
    }
    Ok(())
}

/// Shared CLI/GUI read boundary. Only return a selection after verifying the
/// record MAC and independently checking all ticket bindings.
pub(crate) fn open_record(record: &Path, key_file: &Path) -> Result<Verified, Problem> {
    enabled()?;
    let key = files::key(key_file)?;
    let bytes = files::read_record(record)?;
    record::decode(&bytes, &key)
}

/// A selection summary is not evidence of delivery or of recovered data.
fn summary(operation: &str, selected: &Verified) {
    println!(
        "{}",
        serde_json::json!({
            "operation": operation, "version": record::VERSION,
            "pool": selected.pool, "archive": selected.archive, "snapshot": selected.snapshot,
        })
    );
}

impl Inputs {
    /// Authentication failures must be distinct from a failed attempt at a restore.
    fn verify(&self) -> anyhow::Result<Verified> {
        open_record(&self.record, &self.key_file).context(
            "Recovery record verification failed; check protected inputs, key and exact IDs",
        )
    }

    /// Never pass the record or its key to a child as a password, executable or
    /// routing document. Both must stay outside repository and output trees.
    fn separate(&self, local: &Local, action: &Action) -> Result<(), Problem> {
        for input in [&self.record, &self.key_file] {
            if paths::inside(input, &local.repo)
                || paths::inside(input, &local.password_file)
                || paths::inside(input, &local.executable)
                || match action {
                    Action::PoolRecover { target, .. } => paths::inside(input, &target.routes),
                    Action::Restore { to, .. } => paths::inside(input, to),
                    _ => return Err(Problem::Consent),
                }
            {
                return Err(Problem::Path);
            }
        }
        files::separate_password(&local.password_file, &self.record, &self.key_file)
            .map_err(|_| Problem::Password)
    }
}

/// Repeat authentication on the job thread, before contacting any provider or
/// connecting a password file to the child. Inspection does not grant a lease.
pub(crate) fn recheck_wizard(
    record: PathBuf,
    key_file: PathBuf,
    expected: &Verified,
    request: &Request,
) -> Result<(), Problem> {
    let verified = open_record(&record, &key_file)?;
    if verified.archive != expected.archive
        || verified.snapshot != expected.snapshot
        || verified.pool != expected.pool
        || verified.ticket != expected.ticket
    {
        return Err(Problem::Changed);
    }
    match &request.action {
        Action::PoolRecover {
            target,
            ticket,
            confirm_recover: true,
        } if target.pool == verified.pool
            && target.snapshot == verified.snapshot
            && *ticket == verified.ticket =>
        {
            ()
        }
        Action::Restore {
            snapshot,
            confirm_restore: true,
            ..
        } if *snapshot == verified.snapshot => (),
        _ => return Err(Problem::Consent),
    }
    Inputs { record, key_file }.separate(
        &Local {
            executable: request.executable.clone(),
            sha256: request.sha256.clone(),
            password_file: request.password_file.clone(),
            repo: request.repository.clone(),
            confirm_idle: true,
        },
        &request.action,
    )
}

/// Reuse the existing gated engines, including staging, verification, no-replace
/// installation and partial/unconfirmed results. No second action on success.
fn perform(inputs: Inputs, local: Local, action: Action, rclone: &str) -> anyhow::Result<()> {
    if !local.confirm_idle {
        anyhow::bail!("Confirm exclusive idle access with --confirm-idle first.");
    }
    inputs.separate(&local, &action)?;
    let phase = match action {
        Action::PoolRecover { .. } => {
            "Encrypted repository recovery failed; no file restore attempted"
        }
        Action::Restore { .. } => "Plaintext file restoration failed",
        _ => return Err(Problem::Consent.into()),
    };
    let request = Request {
        executable: local.executable,
        sha256: local.sha256,
        password_file: local.password_file,
        repository: local.repo,
        action,
    };
    let report = execute(&request, rclone, &AtomicBool::new(false)).context(phase)?;
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

/// Single-operation CLI. No record, key, profile or tool access before the gate.
pub(crate) fn run(options: Options, rclone: &str) -> anyhow::Result<()> {
    enabled()?;
    match options.command {
        Command::Seal {
            inputs,
            selection,
            confirm_seal,
        } => {
            anyhow::ensure!(
                confirm_seal,
                "Confirm trusted inputs with --confirm-seal first."
            );
            let key =
                files::key(&inputs.key_file).context("Invalid protected recovery key file")?;
            let (bytes, selected) = record::encode(selection, &key)
                .context("Trusted pool, ticket, snapshot and archive must match exactly")?;
            files::install(&inputs.record, &bytes).context("Recovery record creation failed")?;
            summary("seal", &selected);
        }
        Command::Inspect(inputs) => summary("inspect", &inputs.verify()?),
        Command::RecoverRepository {
            inputs,
            local,
            sftp_routes,
            confirm_recover,
        } => {
            let selected = inputs.verify()?;
            anyhow::ensure!(
                confirm_recover == selected.archive,
                "Exact trusted archive ID required for repository recovery."
            );
            let action = Action::PoolRecover {
                target: Target {
                    pool: selected.pool,
                    snapshot: selected.snapshot,
                    routes: sftp_routes,
                },
                ticket: selected.ticket,
                confirm_recover: true,
            };
            perform(inputs, local, action, rclone)?;
        }
        Command::RestoreFiles {
            inputs,
            local,
            to,
            confirm_restore,
        } => {
            let selected = inputs.verify()?;
            anyhow::ensure!(
                confirm_restore == selected.snapshot,
                "Exact trusted snapshot ID required for plaintext restore."
            );
            let action = Action::Restore {
                snapshot: selected.snapshot,
                to,
                confirm_restore: true,
            };
            perform(inputs, local, action, rclone)?;
        }
    }
    Ok(())
}
