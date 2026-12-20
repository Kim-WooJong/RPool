//! Operator-run recovery evidence. The three times refer to different facts.
//! A record seal, preview or successful local save cannot add remote evidence.
mod evidence;
mod health;
#[cfg(feature = "strict-sftp-candidate")]
mod remote;
#[cfg(test)]
mod tests;

use super::{paths, report, retention, session::Session, Action, Data, Inputs, Problem};
use crate::utils::now_unix;
use evidence::{Book, Entry, Kind};
use serde_json::{json, Value};
use std::{
    fmt,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

/// Local evidence is deliberately not part of the assistant's read or write surface.
#[derive(clap::Args)]
pub(crate) struct Options {
    #[command(flatten)]
    inputs: Inputs,
    /// Exact scope label. Local queries never contact this pool.
    #[arg(long)]
    pool: String,
    /// Existing private, dedicated directory for this repository and pool.
    #[arg(long)]
    evidence_dir: PathBuf,
    /// Separate owner-only binary authentication key, not a recovery key or password.
    #[arg(long)]
    evidence_key_file: PathBuf,
    /// Confirm quiescent input, no other writers or active scheduler.
    #[arg(long)]
    confirm_idle: bool,
    #[command(subcommand)]
    command: Command,
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Assurance([private inputs])")
    }
}

#[derive(clap::Subcommand)]
enum Command {
    /// Local snapshot time, past remote verification and past rehearsal; no recovery.
    Status,
    /// Restore this exact snapshot into a NEW private directory and record verification.
    Rehearse {
        /// Repeat the trusted full snapshot ID to approve this plaintext drill.
        #[arg(long, value_name = "SNAPSHOT")]
        confirm_restore: String,
        /// Must not already exist. The drill output is retained, never auto-deleted.
        #[arg(long)]
        to: PathBuf,
    },
    /// Recover a separate encrypted copy from a confirmed archive; no file restore.
    #[cfg(feature = "strict-sftp-candidate")]
    VerifyRemote(remote::Selection),
    /// Read-only calendar retention and space preview. No deletion or authorization.
    Retention(retention::Rules),
}

impl Options {
    fn check(&self) -> Result<(), Problem> {
        if !self.confirm_idle || !crate::protection::readiness::valid_recovery_pool(&self.pool) {
            return Err(Problem::Consent);
        }
        match &self.command {
            Command::Rehearse {
                confirm_restore,
                to,
            } => {
                if !report::object_id(confirm_restore) {
                    return Err(Problem::Consent);
                }
                self.output(to)?;
            }
            #[cfg(feature = "strict-sftp-candidate")]
            Command::VerifyRemote(selection) => selection.check(self)?,
            _ => (),
        }
        Ok(())
    }

    fn output(&self, to: &Path) -> Result<(), Problem> {
        if !to.is_absolute()
            || [
                self.evidence_dir.as_path(),
                self.evidence_key_file.as_path(),
                self.inputs.repository.as_path(),
                self.inputs.password_file.as_path(),
                self.inputs.executable.as_path(),
            ]
            .iter()
            .any(|p| paths::inside(to, p) || paths::inside(p, to))
        {
            return Err(Problem::Path);
        }
        let parent = paths::new_parent(to)?;
        crate::mount::offline::inspection::owner_only(parent.directory(), true)
            .map_err(|_| Problem::Path)?;
        if super::schedule::dedicated(to)? {
            return Err(Problem::Path);
        }
        Ok(())
    }

    fn evaluate(&self, rclone: &str) -> anyhow::Result<Value> {
        self.check()?;
        let selected = &self.inputs;
        let output = match &self.command {
            Command::Rehearse { to, .. } => Some(to.as_path()),
            #[cfg(feature = "strict-sftp-candidate")]
            Command::VerifyRemote(s) => Some(s.to.as_path()),
            _ => None,
        };
        let owner = super::schedule::custody::acquire(
            &selected.repository,
            &self.evidence_dir,
            &self.evidence_key_file,
            output,
        )?;
        let cancel = AtomicBool::new(false);
        let request = selected.request(Action::Snapshots);
        let book = Book::open(
            &self.evidence_dir,
            &self.evidence_key_file,
            &selected.repository,
            &selected.password_file,
            &selected.executable,
            &self.pool,
        )?;
        let s = Session::open(&request, &cancel)?;
        let lock = s.exclusive()?;
        let Data::Snapshots { entries } = s.read(&Action::Snapshots)? else {
            return Err(Problem::Output.into());
        };
        let start = now_unix();
        let receipts = book.read(start)?;
        let facts = health::Facts::from_inventory(&entries, &receipts, start)?;
        let read_only = match &self.command {
            Command::Status => Some(facts.status),
            Command::Retention(rules) => Some(retention::preview(
                &s,
                &entries,
                &facts.protected,
                &facts.last_drills,
                rules,
                start,
            )?),
            _ => None,
        };
        s.stable()?;
        owner.check()?;
        if let Some(view) = read_only {
            // Never present a recommendation based on a superseded evidence set.
            if !health::same(&receipts, &book.read(now_unix())?) || now_unix() < start {
                return Err(Problem::Changed.into());
            }
            return Ok(view);
        }
        if receipts.len() >= evidence::MAX_ENTRIES {
            return Err(Problem::Limit.into());
        }
        drop(lock); // The existing restoration engine must acquire its own lock.
        let (snapshot, kind, result) = match &self.command {
            Command::Rehearse {
                confirm_restore,
                to,
            } => {
                if !entries.iter().any(|item| item.id == *confirm_restore) {
                    return Err(Problem::Consent.into());
                }
                let req = selected.request(Action::Restore {
                    snapshot: confirm_restore.clone(),
                    to: to.clone(),
                    confirm_restore: true,
                });
                let report = super::execute(&req, rclone, &cancel)?;
                let Data::Restored {
                    snapshot,
                    files,
                    bytes,
                } = report.data
                else {
                    return Err(Problem::PartialRestore.into());
                };
                if snapshot != *confirm_restore {
                    return Err(Problem::PartialRestore.into());
                }
                (
                    snapshot,
                    Kind::Rehearsed,
                    json!({"operation":"rehearsed","files":files,"bytes":bytes}),
                )
            }
            #[cfg(feature = "strict-sftp-candidate")]
            Command::VerifyRemote(selection) => selection.recover(self, &s, &entries, rclone)?,
            _ => return Err(Problem::Consent.into()),
        };
        // A successful output and its audit entry are two separate commits.
        // Nothing after installation may suggest that replay is safe.
        let finish = || -> Result<u64, Problem> {
            let _lock = s.exclusive()?;
            s.stable()?;
            owner.check()?;
            let at = now_unix();
            if at < start || !health::same(&receipts, &book.read(at)?) {
                return Err(Problem::Changed);
            }
            let entry = Entry { snapshot, kind, at };
            book.append(&entry)?;
            let observed = book.read(now_unix())?;
            if !health::includes(&observed, &entry) {
                return Err(Problem::Output);
            }
            s.stable()?;
            owner.check()?;
            Ok(at)
        };
        let at=finish().map_err(|_|anyhow::anyhow!("Verified output was installed but evidence is not confirmed. Preserve the output and receipts. Inspect before any further action; do not replay."))?;
        Ok(json!({"schema":"rpool.restic.assurance-receipt.v1","verified_at":at,"result":result}))
    }
}

/// Never forward credential paths, original process errors or raw restic output.
pub(crate) fn run(options: Options, rclone: &str) -> anyhow::Result<()> {
    let value = options.evaluate(rclone)?;
    writeln!(std::io::stdout().lock(), "{value}").map_err(|_| {
        anyhow::anyhow!(
            "Report delivery failed. Inspect any requested output before repeating an operation."
        )
    })?;
    Ok(())
}
