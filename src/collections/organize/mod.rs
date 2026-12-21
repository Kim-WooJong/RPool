//! On-demand organization. A plan is scoped to one online pool generation,
//! one folder, one rule set and immutable revisions. Paths are never host paths.

/// Local one-use handoff of a reviewed selection, never a list of files.
mod approval;
/// Aggregate-only machine interface for shared labels.
pub(crate) mod assistant;
/// Command-line presentation; by default it does not print names.
mod cli;
/// Local, durable single-use markers and input-bound review references.
mod consent;
/// Separate read-only text inspection. Never reachable via assistant commands.
pub(crate) mod content;
/// Private, bounded explanations for the current preview, not a write plan.
mod insights;
/// Fresh published metadata and local-overlay reconciliation.
pub(in crate::collections) mod planner;
/// Aggregate or explicitly detailed review for a local operator, without approval.
mod review;
/// Pure name and extension rules; no content classification.
mod rules;
/// Scoped label evidence, never a destination path.
mod signals;
/// Human-only compensating membership changes, never original file deletion.
pub(crate) mod undo;
#[cfg(test)]
mod tests;

pub(crate) use cli::{run, Options};
pub(crate) use insights::Insights;
use serde::Serialize;
use std::collections::BTreeSet;

/// Review at most one small batch at a time.
const MAX_ROWS: usize = 64;

/// Legacy plan/apply cannot fetch bodies or move files. Text inspection is a
/// separate, consent-gated observation and never produces a writable plan.
pub(crate) const LAB: bool = false;

/// One strategy per review. Changing it invalidates the approval.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, serde::Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum By {
    /// File type or a filtered custom label.
    #[default]
    Type,
    /// First subfolder or a [Project] prefix.
    Project,
    /// One explicit year in the scoped path, never upload time.
    Year,
    /// Opt in to a bounded body read and local classification.
    #[value(hide = !LAB)]
    Content,
}

/// The complete scope shared by CLI and Explorer. No implicit root or watch.
#[derive(Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize, clap::Args)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    /// Saved pool to read from the published metadata replicas.
    #[arg(long)]
    pub pool: String,
    /// Explicit non-root drive folder, e.g. Inbox/Meetings. Never a host path.
    #[arg(long)]
    pub folder: String,
    /// Include descendants of this folder only. Default: direct children.
    #[arg(long)]
    pub recursive: bool,
    /// Evidence to use for shared labels. No body read by default.
    #[arg(long, value_enum, default_value = "type")]
    pub by: By,
    /// Literal case-insensitive filename substring, not a pattern or command.
    #[arg(long)]
    pub contains: Option<String>,
    /// Last extension (case-insensitive); combined with --contains using AND.
    #[arg(long)]
    pub extension: Option<String>,
    /// Use a shared label instead of the built-in types. Requires a name or extension filter.
    #[arg(long, conflicts_with = "move_to")]
    pub label: Option<String>,
    /// Instead plan one explicit move to an existing folder in this writable workspace.
    #[arg(long, hide = !LAB)]
    pub move_to: Option<String>,
}

/// Public form of a candidate; no raw archive or provider data.
#[derive(Clone, Serialize)]
pub(crate) struct Row {
    /// One-based, deterministic number in this review.
    pub number: usize,
    /// Exact published logical source.
    pub path: String,
    /// Full event revision (not file hash, size or mtime).
    pub revision: String,
    /// Logical file size.
    pub size: u64,
    /// Proposed shared collection for label mode only.
    pub label: Option<String>,
    /// Non-replacing target in move mode only.
    pub destination: Option<String>,
    /// Equal stored size and content hash within this candidate scope, never deletion authority.
    pub duplicate: bool,
}

/// One immutable proposal, valid for at most ten minutes on this profile.
#[derive(Serialize)]
pub(crate) struct Plan {
    /// Consent binding, not permission to act without user confirmation.
    pub id: String,
    /// Explicit review rows, returned only on request on the CLI.
    pub rows: Vec<Row>,
    /// Count held by policy or unavailable as a unique revision.
    pub held: usize,
    /// Already registered in the requested collection.
    pub already: usize,
    /// Candidates beyond the bounded page. Refine the query to reach them.
    pub more: usize,
}

/// Stop on the first uncertain result. No compensating deletes or automatic retries.
#[derive(Serialize)]
pub(crate) struct Outcome {
    /// Numbers verified in all collection replicas, or accepted by the local workspace.
    pub confirmed: Vec<usize>,
    /// A dispatched item without a matching confirmation; inspect before another plan.
    pub uncertain: Option<usize>,
    /// Not sent, even when the previous item may have succeeded.
    pub remaining: Vec<usize>,
    /// True only when one move was accepted, not remote/peer confirmation.
    pub moved: bool,
}

/// Only fixed error categories are safe for the GUI, JSON client and task logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    /// Invalid or restricted scope, path, rule or label.
    Input,
    /// No trustworthy published generation, or replicas could not be read.
    Unavailable,
    /// Ambiguous/unavailable local session, or no eligible writable move target.
    Workspace,
    /// Require an existing folder in exactly this spelling.
    Destination,
    /// The proposal expired or its bound state changed.
    Stale,
    /// Invalid or missing explicit file numbers.
    Selection,
    /// Local one-shot marker already exists or cannot be safely written.
    Consumed,
    /// Partial publication, unsafe volume, or insufficient record headroom.
    Blocked,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Input=>"Choose an allowed non-root folder and a valid rule. Use a filter for custom labels.",
            Self::Unavailable=>"Published metadata could not be established. No cached approval is accepted.",
            Self::Workspace=>"Refresh the single active workspace before reviewing shared labels.",
            Self::Destination=>"Destination folder not found. Check its exact spelling and case.",
            Self::Stale=>"Plan expired or changed. Inspect a new plan before applying.",
            Self::Selection=>"Select distinct reviewed item numbers.",
            Self::Consumed=>"This plan was consumed or could not be reserved. Reconcile before creating another plan.",
            Self::Blocked=>"Collection synchronization, local protection or capacity limits block this operation.",
        })
    }
}
impl std::error::Error for Problem {}

/// Only a direct request contacts the pool, for metadata only.
pub(crate) fn plan(rclone: &str, q: &Query) -> Result<Plan, Problem> {
    let q = rules::checked(q)?;
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Blocked)?;
    let observed = planner::observe(rclone, &q)?;
    observed.issue(rclone, &q, None)
}

/// One observation feeds both the original consent-bound rows and their
/// advisory metadata. Never join an explanation from a second pool read.
pub(crate) fn preview(rclone: &str, q: &Query) -> Result<(Plan, Insights), Problem> {
    let q = rules::checked(q)?;
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Blocked)?;
    let observed = planner::observe(rclone, &q)?;
    let plan = observed.issue(rclone, &q, None)?;
    let facts = observed.into_insights();
    if !facts.matches(&plan) {
        return Err(Problem::Stale);
    }
    Ok((plan, facts))
}

/// Enforce all selection constraints before a persistent marker or remote mutation.
fn selection(rows: usize, numbers: &[usize], moving: bool) -> Result<Vec<usize>, Problem> {
    let unique: BTreeSet<_> = numbers.iter().copied().collect();
    if numbers.is_empty()
        || numbers.len() > MAX_ROWS
        || (moving && numbers.len() != 1)
        || unique.len() != numbers.len()
        || numbers.iter().any(|n| *n == 0 || *n > rows)
    {
        return Err(Problem::Selection);
    }
    Ok(unique.into_iter().collect())
}

/// Recompute the complete review, consume one local claim and apply only the
/// selected numbers. A later operation always needs a new explicit review.
pub(crate) fn apply(
    rclone: &str,
    q: &Query,
    confirm: &str,
    selected: &[usize],
) -> Result<Outcome, Problem> {
    let q = rules::checked(q)?;
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Blocked)?;
    apply_checked(rclone, &q, confirm, selected, consent::claim)
}

/// Both local approval and dispatch must observe exactly the same review.
/// The caller holds the location lease and supplies a checked query.
fn reviewed(
    rclone: &str,
    q: &Query,
    confirm: &str,
    selected: &[usize],
) -> Result<(planner::Review, Plan, Vec<usize>), Problem> {
    consent::validate(confirm)?;
    let moving = q.move_to.is_some();
    let numbers = selection(MAX_ROWS, selected, moving)?;
    let current = planner::observe(rclone, q)?;
    let plan = current.issue(rclone, q, Some(confirm))?;
    selection(plan.rows.len(), &numbers, moving)?;
    if !moving && !current.can_add(numbers.len()) {
        return Err(Problem::Blocked);
    }
    Ok((current, plan, numbers))
}

/// Direct application claims the plan; delegated application claims redemption
/// of its already-reserved plan. Caller holds the location lease throughout.
fn apply_checked(
    rclone: &str,
    q: &Query,
    confirm: &str,
    selected: &[usize],
    claim: impl FnOnce(&str) -> Result<(), Problem>,
) -> Result<Outcome, Problem> {
    let (current, plan, numbers) = reviewed(rclone, q, confirm, selected)?;
    dispatch(
        &numbers,
        q.move_to.is_some(),
        || claim(confirm),
        |n| {
            let row = &plan.rows[n - 1];
            if !planner::still_current(&q.pool, current.stamp.as_ref(), row) {
                return None;
            }
            Some(match (&row.label, &row.destination) {
                (Some(label), None) => super::add(
                    rclone,
                    &q.pool,
                    &current.scope,
                    label,
                    &row.path,
                    &row.revision,
                )
                .is_ok_and(|view| {
                    view.scope == current.scope
                        && view.pending == 0
                        && view.entries.iter().any(|item| {
                            item.member.revision == row.revision
                                && item.member.collection == *label
                                && item.path.as_deref() == Some(row.path.as_str())
                        })
                }),
                _ => false,
            })
        },
    )
}

/// None is stale before dispatch. A missing reply after dispatch is uncertain.
fn dispatch(
    numbers: &[usize],
    moving: bool,
    claim: impl FnOnce() -> Result<(), Problem>,
    mut send: impl FnMut(usize) -> Option<bool>,
) -> Result<Outcome, Problem> {
    claim()?;
    let mut result = Outcome {
        confirmed: Vec::new(),
        uncertain: None,
        remaining: Vec::new(),
        moved: false,
    };
    for (i, n) in numbers.iter().copied().enumerate() {
        let Some(ok) = send(n) else {
            if result.confirmed.is_empty() {
                return Err(Problem::Stale);
            }
            result.remaining = numbers[i..].to_vec();
            break;
        };
        if !ok {
            result.uncertain = Some(n);
            result.remaining = numbers[i + 1..].to_vec();
            break;
        }
        result.moved = moving;
        result.confirmed.push(n);
    }
    Ok(result)
}
