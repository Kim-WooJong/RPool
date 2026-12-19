//! Aggregate-only organizer interface. The job fence belongs to the parent
//! assistant dispatcher; this module also enforces the independent review fence.
use super::{approval, Outcome, Plan, Problem, Query};
use crate::assistant::Reply;
use serde_json::{json, Value};

/// No detailed review, grant creation or selection on the machine surface.
#[derive(clap::Args)]
pub(crate) struct Options {
    /// An explicit operation is required.
    #[command(subcommand)]
    action: Action,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.operation())
    }
}

/// The two disjoint grammars prevent overriding a delegated query or subset.
#[derive(clap::Subcommand)]
enum Action {
    /// Count candidates without disclosing names, labels, revisions or a review ID.
    Plan(Query),
    /// Redeem exactly one locally reviewed shared-label selection.
    Apply {
        /// Require an anonymous local pipe from `organize approve`, never a bearer in argv.
        #[arg(long, required = true)]
        approval_stdin: bool,
    },
}

impl Options {
    /// Fixed identifier safe for receipts and durable job logs.
    pub(crate) fn operation(&self) -> &'static str {
        match self.action {
            Action::Plan(_) => "organize.plan",
            Action::Apply { .. } => "organize.apply",
        }
    }

    /// The parent must reserve a job before handing off a redemption.
    pub(crate) fn mutating(&self) -> bool {
        matches!(self.action, Action::Apply { .. })
    }
}

/// No raw error, plan, receipt or argument crosses the machine boundary.
pub(crate) fn execute(rclone: &str, options: Options) -> Reply {
    match options.action {
        Action::Plan(query) => {
            match approval::labels_only(&query).and_then(|()| super::plan(rclone, &query)) {
                Ok(plan) => Reply::ok(counts(&plan)),
                Err(Problem::Stale) => Reply::error("organize_stale", "inspect"),
                Err(problem) => failure(problem),
            }
        }
        Action::Apply { approval_stdin } => {
            match read_grant(approval_stdin).and_then(|grant| approval::apply(rclone, &grant)) {
                Ok(outcome) => {
                    let data = receipt(&outcome);
                    if outcome.uncertain.is_some() {
                        Reply::unknown("organize_unconfirmed", data)
                    } else if !outcome.remaining.is_empty() {
                        Reply::partial("organize_incomplete", data)
                    } else {
                        Reply::ok(data)
                    }
                }
                Err(problem) => failure(problem),
            }
        }
    }
}

/// Parse only the small, explicitly selected local handoff format. A terminal
/// would echo input and command lines can be recorded, so neither is accepted.
fn read_grant(enabled: bool) -> Result<zeroize::Zeroizing<String>, Problem> {
    use std::io::{IsTerminal, Read};
    let input = std::io::stdin();
    if !enabled || input.is_terminal() {
        return Err(Problem::Selection);
    }
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    input
        .lock()
        .take(1025)
        .read_to_end(&mut bytes)
        .map_err(|_| Problem::Selection)?;
    parse_grant(&bytes)
}

fn parse_grant(bytes: &[u8]) -> Result<zeroize::Zeroizing<String>, Problem> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Handoff<'a> {
        schema: &'a str,
        approval: &'a str,
        selected: usize,
    }
    if bytes.len() > 1024 || bytes.first() != Some(&b'{') {
        return Err(Problem::Selection);
    }
    let value: Handoff<'_> = serde_json::from_slice(bytes).map_err(|_| Problem::Selection)?;
    if value.schema != "rpool.organize.approval.v1"
        || !(1..=super::MAX_ROWS).contains(&value.selected)
        || !value.approval.strip_prefix("org1_").is_some_and(|s| {
            s.len() == 192
                && s.bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        })
    {
        return Err(Problem::Selection);
    }
    Ok(zeroize::Zeroizing::new(value.approval.to_owned()))
}

/// Whitelist counts instead of serializing and then redacting the private plan.
fn counts(plan: &Plan) -> Value {
    json!({
        "candidates": plan.rows.len(),
        "held": plan.held,
        "already": plan.already,
        "more": plan.more,
        "duplicate_candidates": plan.rows.iter().filter(|row| row.duplicate).count(),
    })
}

/// Do not expose the original row numbers even on interrupted dispatch.
fn receipt(outcome: &Outcome) -> Value {
    json!({
        "confirmed": outcome.confirmed.len(),
        "uncertain": usize::from(outcome.uncertain.is_some()),
        "remaining": outcome.remaining.len(),
    })
}

/// A missing/stale review requires local attention; never retry a write here.
fn failure(problem: Problem) -> Reply {
    match problem {
        Problem::Stale | Problem::Selection => Reply::approval("organize_approval_required"),
        Problem::Consumed => Reply::error("organize_consumed", "verify_first"),
        Problem::Input | Problem::Destination => Reply::error("organize_input", "fix_input"),
        Problem::Unavailable => Reply::error("organize_unavailable", "inspect"),
        Problem::Workspace => Reply::error("organize_workspace", "inspect"),
        Problem::Blocked => Reply::error("organize_blocked", "inspect"),
    }
}

#[cfg(test)]
mod tests;
