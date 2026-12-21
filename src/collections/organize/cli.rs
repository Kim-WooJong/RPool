//! One-shot interface for reviewing and applying shared labels.
use super::{plan, Query};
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
    /// Classify a bounded selection of published small text files locally; no labels written.
    InspectText {
        /// Same explicit folder and filters as a type review, without a custom label.
        #[command(flatten)]
        query: Query,
        /// Allow this request to read eligible file bodies, not just metadata.
        #[arg(long, required = true)]
        allow_text: bool,
        /// Include private logical names and suggested categories in this terminal only.
        #[arg(long)]
        details: bool,
    },
    /// Re-read the original revisions and preview undo of this profile's label additions.
    UndoPreview {
        #[arg(long)]
        pool: String,
        /// Private local receipt reference from an operator apply, not a plan ID.
        #[arg(long)]
        reference: String,
        /// Include exact rows and a fresh review ID, for private operator use only.
        #[arg(long)]
        details: bool,
    },
    /// Remove only explicitly selected additions from a fresh undo preview. Never deletes files.
    Undo {
        #[arg(long)]
        pool: String,
        #[arg(long)]
        reference: String,
        #[arg(long)]
        confirm: String,
        #[arg(long, value_delimiter = ',', required = true)]
        select: Vec<usize>,
    },
    /// Review classification evidence and duplicate groups. No approval or write.
    Review {
        /// The same non-root folder, filters and label rule as a plan.
        #[command(flatten)]
        query: Query,
        /// Include private paths, classification hints and proposed label changes.
        #[arg(long)]
        details: bool,
    },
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
        Action::InspectText { query, allow_text, details } => {
            let finding = super::content::inspect(rclone, &query, allow_text)?;
            let mut output = json!({
                "schema":"rpool.organize.text.v1", "read_only":true,
                "classified":finding.rows.len(), "held":finding.held,
                "more":finding.more, "bytes":finding.bytes,
            });
            if details {
                output["rows"] = finding.rows.iter().map(|item| json!({
                    "path":item.path, "category":item.category, "size":item.size
                })).collect::<Vec<_>>().into();
            }
            println!("{output}");
        }
        Action::UndoPreview { pool, reference, details } => {
            let p = super::undo::preview(rclone, &pool, &reference)?;
            let mut output = json!({"schema":"rpool.organize.undo-preview.v1",
                "action":"remove-reviewed-labels", "candidates":p.rows.len(), "files_deleted":false});
            if details {
                output["id"] = json!(p.id);
                output["rows"] = serde_json::to_value(&p.rows)?;
            }
            println!("{output}");
        }
        Action::Undo { pool, reference, confirm, select } => {
            let receipt = super::undo::revert(rclone, &pool, &reference, &confirm, &select)?;
            let output = json!({"schema":"rpool.organize.undo.v1","receipt":receipt,
                "files_deleted":false,"peer_confirmed":false});
            println!("{output}");
            anyhow::ensure!(receipt.uncertain.is_none() && receipt.remaining.is_empty(),
                "Undo incomplete. Reconcile the actual shared labels; do not retry blindly.");
        }
        Action::Review { query, details } => {
            let report = super::review::report(rclone, &query, details)?;
            println!("{report}");
        }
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
            let (receipt, reference) = super::undo::apply(rclone, &query, &confirm, &select)?;
            let mut report = json!({"schema":"rpool.organize.outcome.v1","receipt":receipt,"evidence":"shared-label-replicas","peer_confirmed":false});
            if let Some(reference) = reference {
                report["undo_reference"] = json!(reference);
            }
            println!("{report}");
            anyhow::ensure!(receipt.uncertain.is_none() && receipt.remaining.is_empty(),"Incomplete result. Refresh and reconcile before further changes. No retry was sent.");
        }
    }
    Ok(())
}
