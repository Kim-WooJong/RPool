//! One user-confirmed R6 recovery into a new encrypted copy. Never a send,
//! a plan, or an inferred confirmation from an old record or ticket alone.
use super::super::{recovery, Action, Data, Target};
use super::{paths, report, Kind, Options, Problem, Session};
use crate::backup::transfer;
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::PathBuf;

#[derive(clap::Args)]
pub(super) struct Selection {
    /// Existing operator-sealed recovery selection.
    #[arg(long)]
    record: PathBuf,
    /// Private R6 recovery key. Use a different key for the assurance ledger.
    #[arg(long)]
    key_file: PathBuf,
    /// Explicit protected fixed routes for the selected pool.
    #[arg(long)]
    sftp_routes: PathBuf,
    /// Full restic snapshot ID from an independent inventory.
    #[arg(long)]
    expect_snapshot: String,
    /// Exact trusted RPool archive ID; authorizes remote reads and a new copy.
    #[arg(long, value_name = "ARCHIVE")]
    confirm_recover: String,
    /// New private repository name, never the source or an existing destination.
    #[arg(long)]
    pub(super) to: PathBuf,
}

fn config(root: &LocalRoot) -> Result<blake3::Hash, Problem> {
    let file = safe::file(root, "config")
        .map_err(|_| Problem::Path)?
        .ok_or(Problem::Path)?;
    let mut bytes = Vec::new();
    file.take(1_048_577)
        .read_to_end(&mut bytes)
        .map_err(|_| Problem::Path)?;
    if !(1..=1_048_576).contains(&bytes.len()) {
        return Err(Problem::Limit);
    }
    Ok(blake3::hash(&bytes))
}

impl Selection {
    /// Reject aliases of sensitive files before connecting the password to any process.
    pub(super) fn check(&self, options: &Options) -> Result<(), Problem> {
        if !super::super::POOL_WRITES {
            return Err(Problem::Disabled);
        }
        if !report::object_id(&self.expect_snapshot)
            || self.confirm_recover.is_empty()
            || self.confirm_recover.len() > 128
        {
            return Err(Problem::Consent);
        }
        options.output(&self.to)?;
        let mut unique = BTreeSet::new();
        for path in [
            &self.key_file,
            &self.record,
            &self.sftp_routes,
            &options.evidence_key_file,
            &options.inputs.password_file,
            &options.inputs.executable,
        ] {
            if paths::inside(path, &options.evidence_dir)
                || paths::inside(path, &options.inputs.repository)
                || paths::inside(path, &self.to)
            {
                return Err(Problem::Path);
            }
            safe::plain(path).map_err(|_| Problem::Path)?;
            let parent =
                safe::directory(path.parent().ok_or(Problem::Path)?).map_err(|_| Problem::Path)?;
            let leaf = path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or(Problem::Path)?;
            let f = safe::file(&parent, leaf)
                .map_err(|_| Problem::Path)?
                .ok_or(Problem::Path)?;
            if !unique.insert(identity(&f).map_err(|_| Problem::Path)?) {
                return Err(Problem::Path);
            }
        }
        Ok(())
    }

    pub(super) fn recover(
        &self,
        options: &Options,
        local: &Session<'_>,
        entries: &[report::Snapshot],
        rclone: &str,
    ) -> Result<(String, Kind, Value), Problem> {
        let verified = recovery::open_record(&self.record, &self.key_file)?;
        if verified.pool != options.pool
            || verified.snapshot != self.expect_snapshot
            || verified.archive != self.confirm_recover
            || !entries.iter().any(|e| e.id == verified.snapshot)
        {
            return Err(Problem::Consent);
        }
        let mut request = options.inputs.request(Action::PoolRecover {
            target: Target {
                pool: verified.pool.clone(),
                routes: self.sftp_routes.clone(),
                snapshot: verified.snapshot.clone(),
            },
            ticket: verified.ticket.clone(),
            confirm_recover: true,
        });
        request.repository = self.to.clone();
        let original = config(local.selection.repository())?;
        local.stable()?;
        recovery::recheck_wizard(
            self.record.clone(),
            self.key_file.clone(),
            &verified,
            &request,
        )?;
        let result = super::super::execute(&request, rclone, local.cancel)?;
        let Data::Recovered { archive, snapshot } = result.data else {
            return Err(Problem::PartialRestore);
        };
        if archive != verified.archive || snapshot != verified.snapshot {
            return Err(Problem::PartialRestore);
        }
        // Verify the installed name as well as R6's private staging tree. A different
        // repository with the same-looking label cannot establish local evidence.
        let installed = || -> Result<(), Problem> {
            let root = safe::directory(&self.to).map_err(|_| Problem::Path)?;
            if config(&root)? != original {
                return Err(Problem::Changed);
            }
            let tree = transfer::scan(&root, local.cancel).map_err(|_| Problem::Incomplete)?;
            transfer::verify_recovered(&verified.ticket, &tree).map_err(|_| Problem::Changed)?;
            root.check_path().map_err(|_| Problem::Path)?;
            local.stable()
        };
        installed().map_err(|_| Problem::PartialRestore)?;
        Ok((
            snapshot,
            Kind::Remote { archive },
            json!({"operation":"remote-verified","plaintext_restored":false}),
        ))
    }
}
