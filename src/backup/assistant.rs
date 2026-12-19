//! Typed backup operations for the opt-in assistant boundary. No text scraping.
mod create;
mod review;
#[cfg(test)]
mod tests;

use super::{archive::Store, local, model, resume, run, Intent, STRICT_ROUTES};
use crate::assistant::Reply;
use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::json;
use std::path::{Path, PathBuf};

/// Explicit backup set and transport. Nothing here selects a default source.
#[derive(Args)]
pub(crate) struct Options {
    /// Named pool.
    #[arg(long)]
    pool: String,
    /// Stable backup set name.
    #[arg(long)]
    name: String,
    /// Pinned routes; mandatory for resume and never downgraded.
    #[arg(long, hide = !STRICT_ROUTES)]
    sftp_routes: Option<PathBuf>,
    /// Exactly one operation per invocation.
    #[command(subcommand)]
    command: Command,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.operation())
    }
}

/// No automatic reconciliation, scheduling, deletion or overwrite.
#[derive(Subcommand)]
enum Command {
    /// List the visible snapshot IDs, newest first.
    List,
    /// Check the selected index and all distinct payloads.
    Verify {
        /// Exact snapshot ID or latest.
        snapshot: String,
        /// Require this exact ID even when selecting latest.
        #[arg(long)]
        expect_snapshot: Option<String>,
    },
    /// Review logical retention limits without deleting anything.
    RetentionPreview {
        /// Always protect at least this many newest snapshots.
        #[arg(long, default_value_t = 3)]
        keep_last: usize,
        /// Age threshold in days.
        #[arg(long, default_value_t = 90)]
        max_age_days: u64,
        /// Cumulative logical byte budget before deduplication.
        #[arg(long)]
        max_logical_bytes: Option<u64>,
    },
    /// Inspect only the current local run journal, not the remote catalog.
    Status,
    /// Restore into a new folder; repeat the exact ID to approve.
    Restore {
        /// Exact snapshot ID, never latest.
        snapshot: String,
        /// New target directory under an existing parent.
        #[arg(long)]
        to: PathBuf,
        /// Repeat the exact snapshot ID.
        #[arg(long)]
        confirm: Option<String>,
    },
    /// Compute a stable inventory, reuse estimate and short-lived approval token.
    Preview {
        /// Absolute path of the local source folder.
        source: PathBuf,
    },
    /// Publish only the exact selection reviewed in preview.
    Create {
        /// Same local folder as preview.
        source: PathBuf,
        /// Confirmation token returned by preview.
        #[arg(long)]
        confirm: Option<String>,
    },
    /// Reconcile only a named strict run on the original machine.
    #[command(hide = !STRICT_ROUTES)]
    Resume {
        /// Original local source folder.
        source: PathBuf,
        /// Exact current journal snapshot ID.
        #[arg(long)]
        expect_snapshot: String,
    },
}

impl Options {
    /// Stable operation key, independent of localized help text.
    pub(crate) fn operation(&self) -> &'static str {
        match self.command {
            Command::List => "backup.list",
            Command::Verify { .. } => "backup.verify",
            Command::RetentionPreview { .. } => "backup.retention-preview",
            Command::Status => "backup.status",
            Command::Restore { .. } => "backup.restore",
            Command::Preview { .. } => "backup.preview",
            Command::Create { .. } => "backup.create",
            Command::Resume { .. } => "backup.resume",
        }
    }

    /// The outer boundary reserves the caller's job ID before these operations.
    pub(crate) fn mutating(&self) -> bool {
        matches!(
            self.command,
            Command::Create { .. } | Command::Resume { .. } | Command::Restore { .. }
        )
    }
}

/// Only report IDs obtained from the selected journal, never an unchecked argument.
fn uncertain_run(pool: &str, job: &str, code: &'static str) -> Reply {
    let snapshot = run::inspect_current(pool, job).ok().flatten().map(|s| s.id);
    Reply::unknown(code, json!({"snapshot":snapshot}))
}

/// Dispatch one request. Invalid or missing approvals never reach storage.
pub(crate) fn execute(rclone: &str, options: Options) -> Reply {
    let Options {
        pool,
        name,
        sftp_routes,
        command,
    } = options;
    if pool.trim().is_empty() || model::check_job(&name).is_err() {
        return Reply::error("invalid_backup_set", "fix_input");
    }
    let routes = sftp_routes.as_deref();
    let intent = match &command {
        Command::Status => return review::status(&pool, &name),
        Command::Restore {
            snapshot, confirm, ..
        } => {
            if !model::snapshot_id(&name, snapshot) {
                return Reply::error("invalid_snapshot", "fix_input");
            }
            if confirm.as_ref() != Some(snapshot) {
                return Reply::approval("restore_confirmation_required");
            }
            Intent::Read
        }
        Command::Create { confirm, .. } => {
            if !confirm.as_deref().is_some_and(create::fresh) {
                return Reply::approval("backup_preview_required");
            }
            Intent::Create
        }
        Command::Preview { .. } => Intent::Create,
        Command::Resume {
            expect_snapshot, ..
        } => {
            if routes.is_none() || !STRICT_ROUTES {
                return Reply::error("strict_routes_required", "fix_input");
            }
            if !model::snapshot_id(&name, expect_snapshot) {
                return Reply::error("invalid_snapshot", "fix_input");
            }
            // Reject a stale UI selection before SSH, then pin again under the run lock.
            match run::inspect_current(&pool, &name) {
                Ok(Some(state)) if state.id == *expect_snapshot => (),
                Ok(Some(state)) => {
                    return Reply::unknown("active_snapshot_mismatch", json!({"snapshot":state.id}))
                }
                Ok(None) => return Reply::error("no_current_run", "inspect"),
                Err(_) => return Reply::unknown("journal_unavailable", json!({"snapshot":null})),
            }
            Intent::Resume
        }
        _ => Intent::Read,
    };
    if routes.is_some() && !STRICT_ROUTES {
        return Reply::error("strict_routes_disabled", "fix_input");
    }
    if intent == Intent::Create {
        // An absent flag is not permission to sidestep an unfinished strict run.
        match run::inspect_current(&pool, &name) {
            Ok(Some(state)) if !state.completed => {
                return Reply::unknown("unfinished_backup", json!({"snapshot":state.id}))
            }
            Err(_) => return Reply::unknown("journal_unavailable", json!({"snapshot":null})),
            _ => (),
        }
    }
    let source = match &command {
        Command::Preview { source }
        | Command::Create { source, .. }
        | Command::Resume { source, .. } => Some(source.as_path()),
        _ => None,
    };
    let store = match Store::for_backup(rclone, &pool, &name, routes, intent, source) {
        Ok(store) => store,
        Err(_) if intent == Intent::Resume => {
            return uncertain_run(&pool, &name, "resume_preflight_failed")
        }
        Err(_) => return Reply::error("backup_store_unavailable", "inspect"),
    };
    match command {
        Command::Status => unreachable!("local only"),
        Command::List => review::list(&store, &name),
        Command::Verify {
            snapshot,
            expect_snapshot,
        } => review::verify(&store, &name, &snapshot, expect_snapshot.as_deref()),
        Command::RetentionPreview {
            keep_last,
            max_age_days,
            max_logical_bytes,
        } => review::retention(&store, &name, keep_last, max_age_days, max_logical_bytes),
        Command::Restore { snapshot, to, .. } => {
            match super::restore(&store, &name, &snapshot, &to) {
                Ok(()) => Reply::ok(json!({"snapshot":snapshot,"restored":true})),
                Err(_) => Reply::unknown("restore_unconfirmed", json!({"snapshot":snapshot})),
            }
        }
        Command::Preview { source } => create::execute(
            store,
            rclone,
            &pool,
            &name,
            routes,
            &source,
            create::Action::Preview,
        ),
        Command::Create { source, confirm } => match confirm {
            Some(token) => create::execute(
                store,
                rclone,
                &pool,
                &name,
                routes,
                &source,
                create::Action::Create(&token),
            ),
            None => Reply::approval("backup_preview_required"),
        },
        Command::Resume {
            source,
            expect_snapshot,
        } => resume_exact(store, &pool, &name, &source, &expect_snapshot),
    }
}

/// Never fall back to create or report a requested ID as an observed one.
fn resume_exact(store: Store<'_>, pool: &str, job: &str, source: &Path, expected: &str) -> Reply {
    let mut active = None;
    let result = (|| -> Result<bool> {
        let root = local::source_root(source)?;
        let run = run::Run::open(&root, pool, job, true)?;
        resume::resume_pinned(store, job, &root, run, expected, &mut active)
    })();
    match result {
        Ok(already_completed) => {
            Reply::ok(json!({"snapshot":active,"already_completed":already_completed}))
        }
        Err(_) => match active {
            Some(id) if id != expected => {
                Reply::unknown("active_snapshot_mismatch", json!({"snapshot":id}))
            }
            Some(id) => Reply::unknown("resume_unconfirmed", json!({"snapshot":id})),
            None => uncertain_run(pool, job, "resume_unconfirmed"),
        },
    }
}
