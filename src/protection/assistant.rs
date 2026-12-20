//! Read-only protection queries projected from typed results, never terminal text.
//! Read-only by construction in every build: restic uses `ReadOptions`, which
//! has no writer, approval, scheduler, recovery or pool variant, and schedules
//! are only inspected through the readiness reader.
use super::{files, restic, trend, Check};
use crate::assistant::Reply;
use clap::Subcommand;
use std::{fmt, path::PathBuf};

/// Inspect published files, local capacity history or an idle restic repository.
#[derive(clap::Args)]
pub(crate) struct Options {
    #[command(subcommand)]
    command: Command,
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProtectionOptions")
            .field("operation", &self.operation())
            .finish_non_exhaustive()
    }
}

#[derive(Subcommand)]
enum Command {
    /// Inspect an idle, local restic repository.
    Restic(restic::ReadOptions),
    /// Read the local checkpoint only. No recovery key, enrolment or execution options.
    #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
    Schedule {
        /// Absolute spelling of the originally enrolled local repository.
        #[arg(long)]
        repo: PathBuf,
    },
    /// Report an actionable local schedule alert. Never runs or retries a job.
    #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
    Alerts {
        /// Exact enrolled local repository path.
        #[arg(long)]
        repo: PathBuf,
    },
    /// Count protection gaps without returning paths or revision IDs.
    Files {
        /// Saved pool name.
        pool: String,
        /// Select a published generation by workspace, excluding local changes.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Filter by an exact published relative path.
        #[arg(long)]
        path: Option<String>,
        /// Evidence level: metadata, size or full hash.
        #[arg(long, value_enum, default_value = "size")]
        check: Check,
    },
    /// Read a pool's capacity trend without appending an observation.
    Trend {
        /// Pool matching the selected history.
        pool: String,
        /// Local JSON Lines history dedicated to this pool.
        #[arg(long)]
        history: PathBuf,
    },
}

impl Options {
    pub(crate) fn operation(&self) -> &'static str {
        match &self.command {
            Command::Restic(options) => options.operation(),
            #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
            Command::Schedule { .. } => "protection.schedule",
            #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
            Command::Alerts { .. } => "protection.alerts",
            Command::Files { .. } => "protection.files",
            Command::Trend { .. } => "protection.trend",
        }
    }

    pub(crate) fn needs_lease(&self) -> bool {
        matches!(&self.command, Command::Files { .. } | Command::Trend { .. })
    }
}

/// The caller holds the required location lease. No direct output here.
pub(crate) fn execute(rclone: &str, options: Options) -> Reply {
    match options.command {
        Command::Restic(options) => restic_query(options),
        #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
        Command::Schedule { repo } => match super::readiness::schedule_data(&repo) {
            Ok(report) => Reply::ok(report),
            Err(_) => Reply::error("schedule_unavailable", "inspect"),
        },
        #[cfg(all(feature = "restic-readiness", any(target_os = "macos", target_os = "linux")))]
        Command::Alerts { repo } => match super::readiness::alert_data(&repo) {
            Ok(alert) => Reply::ok(alert),
            Err(_) => Reply::error("schedule_unavailable", "inspect"),
        },
        Command::Files {
            pool,
            workspace,
            path,
            check,
        } => match files::query(rclone, &pool, workspace.as_deref(), path.as_deref(), check) {
            Ok(summary) => Reply::ok(summary),
            Err(_) => Reply::error("protection_files_failed", "inspect"),
        },
        Command::Trend { pool, history } => match trend::query(&pool, &history) {
            Ok(summary) => Reply::ok(summary),
            Err(_) => Reply::error("protection_trend_failed", "inspect"),
        },
    }
}

/// Only inspection results with no approval may leave this boundary.
fn inspection_only(data: &restic::Data) -> bool {
    match data {
        restic::Data::Snapshots { .. } | restic::Data::Check { .. } => true,
        restic::Data::Preview { approval, .. } => approval.is_empty(),
        restic::Data::Saved { .. }
        | restic::Data::Restored { .. }
        | restic::Data::PoolPlan { .. }
        | restic::Data::Delivered { .. }
        | restic::Data::Recovered { .. } => false,
    }
}

fn restic_query(options: restic::ReadOptions) -> Reply {
    use restic::CliProblem;
    match options.inspect() {
        // This engine report already allowlists fields, including validated snapshot IDs and times.
        Ok(report) if inspection_only(&report.data) => match serde_json::to_value(report) {
            Ok(data) => Reply::ok(data),
            Err(_) => Reply::error("restic_output", "none"),
        },
        Ok(_) => Reply::error("restic_output", "none"),
        Err(CliProblem::UnsupportedPreview) => Reply::error("restic_preview_unsupported", "none"),
        Err(CliProblem::ConfirmIdle) => Reply::approval("restic_confirm_idle"),
        Err(CliProblem::Engine(problem)) => {
            let (code, retry) = match problem {
                restic::Problem::Path => ("restic_path", "fix_input"),
                restic::Problem::Binary => ("restic_binary", "fix_input"),
                restic::Problem::Password => ("restic_password", "fix_input"),
                restic::Problem::Busy => ("restic_busy", "verify_first"),
                restic::Problem::Version => ("restic_version", "fix_input"),
                restic::Problem::Incomplete => ("restic_incomplete", "inspect"),
                restic::Problem::Cancelled => ("restic_cancelled", "none"),
                restic::Problem::Timeout => ("restic_timeout", "inspect"),
                restic::Problem::Limit => ("restic_limit", "none"),
                restic::Problem::Output => ("restic_output", "inspect"),
                restic::Problem::Failed => ("restic_failed", "inspect"),
                // Writer-only outcomes cannot arise from the read-only engine.
                restic::Problem::Disabled
                | restic::Problem::Consent
                | restic::Problem::Changed
                | restic::Problem::Space(_)
                | restic::Problem::Unconfirmed
                | restic::Problem::PartialRestore
                | restic::Problem::PartialBackup
                | restic::Problem::Transfer => ("restic_failed", "none"),
            };
            Reply::error(code, retry)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct TestCli {
        #[command(flatten)]
        options: Options,
    }

    #[test]
    fn readonly_trend_requires_history_and_does_not_accept_observe() {
        let args = ["q", "trend", "my-pool", "--history", "private-history"];
        let options = TestCli::try_parse_from(args).unwrap().options;
        assert!(options.needs_lease());
        assert_eq!(options.operation(), "protection.trend");
        assert!(!format!("{options:?}").contains("private-history"));
        assert!(TestCli::try_parse_from(args.into_iter().chain(["--observe"])).is_err());
        assert!(TestCli::try_parse_from(["q", "trend", "my-pool"]).is_err());
    }

    #[test]
    fn writers_schedulers_recovery_and_approvals_are_unparseable_in_every_build() {
        let owned = "a".repeat(64);
        let id = owned.as_str();
        let base = [
            "q",
            "restic",
            "--confirm-idle",
            "--executable",
            "/tool",
            "--sha256",
            "hash",
            "--repo",
            "/repo",
            "--password-file",
            "/password",
        ];
        let target = ["--pool", "Lab-01", "--sftp-routes", "/routes", "--snapshot", id];
        for verb in [
            &["backup", "--source", "/docs", "--confirm", id][..],
            &["restore", "--snapshot", id, "--to", "/new", "--confirm-restore"][..],
            &["preview", "--source", "/docs", "--confirm", id][..],
            &["snapshots", "--approval", id][..],
        ] {
            let args = base.iter().chain(verb).copied();
            assert!(TestCli::try_parse_from(args).is_err());
        }
        for (verb, extra) in [
            ("pool-plan", &[][..]),
            ("pool-send", &["--ticket", "t"][..]),
            ("pool-resume", &["--ticket", "t"][..]),
            ("pool-recover", &["--ticket", "t", "--confirm-recover"][..]),
        ] {
            let args = base
                .iter()
                .copied()
                .chain([verb])
                .chain(target.iter().copied())
                .chain(extra.iter().copied());
            assert!(TestCli::try_parse_from(args).is_err());
        }
        for argv in [
            &["q", "schedule", "--repo", "/repo", "run-due"][..],
            &["q", "schedule", "--repo", "/repo", "--confirm-renew"][..],
            &["q", "recovery", "inspect", "--record", "/r", "--key-file", "/k"][..],
            &["q", "retire-plan", "--repo", "/repo", "--pool", "Lab-01", "--ticket", "t"][..],
            &["q", "readiness", "schedule", "--repo", "/repo"][..],
        ] {
            assert!(TestCli::try_parse_from(argv.iter().copied()).is_err());
        }
    }

    #[test]
    fn approvals_and_write_receipts_never_leave_the_assistant() {
        let preview = |approval: &str| restic::Data::Preview {
            approval: approval.into(),
            files_new: 1,
            files_changed: 0,
            files_unmodified: 0,
            total_bytes_processed: 1,
            data_added: 1,
            data_added_packed: 1,
        };
        assert!(inspection_only(&preview("")));
        assert!(!inspection_only(&preview(&"a".repeat(64))));
        assert!(!inspection_only(&restic::Data::Saved {
            snapshot: "a".repeat(64),
            files: 1,
            bytes: 1,
            data_added_packed: 1,
        }));
        assert!(!inspection_only(&restic::Data::Recovered {
            archive: "archive".into(),
            snapshot: "a".repeat(64),
        }));
    }

    #[test]
    fn operation_and_location_lease_match_scope() {
        let files = TestCli::try_parse_from(["q", "files", "my-pool"])
            .unwrap()
            .options;
        assert!(files.needs_lease());
        assert_eq!(files.operation(), "protection.files");
        let base = [
            "q",
            "restic",
            "--executable",
            "tool",
            "--sha256",
            "hash",
            "--repo",
            "repo",
            "--password-file",
            "password-file",
        ];
        for (action, suffix, operation) in [
            ("snapshots", &[][..], "protection.restic.snapshots"),
            ("check", &["--read-data"][..], "protection.restic.check"),
            (
                "preview",
                &["--source", "source"][..],
                "protection.restic.preview",
            ),
        ] {
            let args = base
                .into_iter()
                .chain([action])
                .chain(suffix.iter().copied());
            let options = TestCli::try_parse_from(args).unwrap().options;
            assert!(!options.needs_lease());
            assert_eq!(options.operation(), operation);
            let Command::Restic(restic) = options.command else {
                unreachable!()
            };
            // The deliberately invalid paths above must not be inspected before the CLI guard.
            match restic.inspect() {
                Err(restic::CliProblem::UnsupportedPreview) => {
                    assert!(cfg!(windows) && action == "preview")
                }
                Err(restic::CliProblem::ConfirmIdle) => {
                    assert!(!cfg!(windows) || action != "preview")
                }
                _ => panic!("restic CLI guard was not enforced"),
            }
        }
    }
}
