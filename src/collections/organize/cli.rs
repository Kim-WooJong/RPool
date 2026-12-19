//! One-shot interface for reviewing and applying shared labels.
use super::{apply, plan, Query};
use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::json;

/// One operation. No automatic schedule and no default folder.
#[derive(Args)]
pub(crate) struct Options {
    /// Plan, inspect, then explicitly authorize a selection with the same scope.
    #[command(subcommand)]
    action: Action,
}
impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Organize([private inputs])")
    }
}

/// Plan output is aggregate by default. The caller never submits a path list
/// or edits a plan to grant authority over files that were not reviewed.
#[derive(Subcommand)]
enum Action {
    /// Prepare a scoped review; no collection or drive writes.
    Plan {
        /// One folder and one rule.
        #[command(flatten)]
        query: Query,
        /// Show approved-scope candidate names and revisions locally. Treat output as private.
        #[arg(long)]
        details: bool,
    },
    /// Reserve this review once. Pipe directly into `assistant organize apply --approval-stdin`.
    Approve {
        /// Repeat the exact review scope.
        #[command(flatten)]
        query: Query,
        /// The original plan ID from plan --details. Approval does not extend its lifetime.
        #[arg(long)]
        confirm: String,
        /// Exact one-based numbers to delegate, comma-separated. No implicit all.
        #[arg(long, value_delimiter = ',', required = true)]
        select: Vec<usize>,
        /// Authorize sharing the selected labels with the pool when redeemed.
        #[arg(long, required = true)]
        confirm_share: bool,
    },
    /// Apply only the reviewed numbers once. Shared labels keep original paths.
    Apply {
        /// Repeat the exact review scope.
        #[command(flatten)]
        query: Query,
        /// The plan ID returned by plan --details, under ten minutes old.
        #[arg(long)]
        confirm: String,
        /// Comma-separated one-based numbers. No implicit all selection.
        #[arg(long, value_delimiter = ',', required = true)]
        select: Vec<usize>,
    },
}

/// Output counts or a redacted receipt. Any uncertain result also exits nonzero.
pub(crate) fn run(rclone: &str, args: Options) -> Result<()> {
    match args.action {
        Action::Plan { query, details } => {
            let p = plan(rclone, &query)?;
            let mut report = json!({"schema":"rpool.organize.plan.v1","action":if query.move_to.is_some(){"move"}else{"shared-label"},"candidates":p.rows.len(),"held":p.held,"already":p.already,"more":p.more,"duplicate_candidates":p.rows.iter().filter(|r|r.duplicate).count()});
            if details {
                report["id"] = json!(p.id);
                report["rows"] = serde_json::to_value(&p.rows)?;
            }
            println!("{report}");
        }
        Action::Approve {
            query,
            confirm,
            select,
            confirm_share,
        } => {
            use std::io::{IsTerminal, Write};
            if !confirm_share || std::io::stdout().is_terminal() {
                return Err(super::Problem::Selection.into());
            }
            crate::utils::console::reserve_for_machine();
            let approval = zeroize::Zeroizing::new(super::approval::approve(
                rclone, &query, &confirm, &select,
            )?);
            // `approval` is a fixed ASCII prefix and lowercase hex. No arbitrary
            // names, labels or error text may be interleaved with the private handoff.
            let mut out = std::io::stdout().lock();
            writeln!(
                out,
                "{{\"schema\":\"rpool.organize.approval.v1\",\"approval\":\"{}\",\"selected\":{}}}",
                approval.as_str(),
                select.len()
            )?;
            out.flush()?;
        }
        Action::Apply {
            query,
            confirm,
            select,
        } => {
            let receipt = apply(rclone, &query, &confirm, &select)?;
            let report = json!({"schema":"rpool.organize.outcome.v1","receipt":receipt,"evidence":if query.move_to.is_some(){"local-workspace-only"}else{"shared-label-replicas"},"peer_confirmed":false});
            println!("{report}");
            anyhow::ensure!(receipt.uncertain.is_none() && receipt.remaining.is_empty(),"Incomplete result. Refresh and reconcile before further changes. No retry was sent.");
        }
    }
    Ok(())
}
