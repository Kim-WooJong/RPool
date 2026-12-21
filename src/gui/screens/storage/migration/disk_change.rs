//! Disk change guidance of the migration wizard (logic only, no egui).
//!
//! The user says what they did (added a disk, replaced one, changed the
//! coding); this module reads the frozen plan to show what the plan really
//! does, checks that a plan still matches the saved pool, and decides whether
//! an interrupted migration may be resumed. Nothing here starts a task,
//! deletes data or edits the pool: `intent_view` only displays it, and the
//! existing approval, lost-file and stale-plan guards stay in force. The plan,
//! journal and pool schemas are read as they are.
use super::state::Step;
use crate::gui::i18n::{relative_age_at, tr, trf};
use crate::gui::widgets::StatusTone;
use crate::migration::drive_model::{DrivePlan, DriveStatus};
use crate::migration::model::{Action, MigrationStatus, MissingReason, Plan};
use crate::migration::storage_budget::{DiskStoragePreview, StoragePreview};
use crate::models::PoolDefinition;
use crate::presentation::format_bytes;
use std::collections::BTreeSet;

/// What the user says they changed. A preset of the plan options only: the
/// options stay visible and editable, and `Unspecified` changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ChangeIntent {
    /// No preset: the options are set by hand (the wizard's old behaviour).
    #[default]
    Unspecified,
    /// A disk was added; existing files stay where they are.
    AddKeep,
    /// A disk was added; existing shards may move onto it (rebalance).
    AddSpread,
    /// A disk was replaced or removed.
    Replace,
    /// K / M / shard size or placement changed.
    Recode,
}

impl ChangeIntent {
    /// The intents offered as radio buttons, in display order.
    pub(crate) const PICKABLE: [ChangeIntent; 4] = [
        ChangeIntent::AddKeep,
        ChangeIntent::AddSpread,
        ChangeIntent::Replace,
        ChangeIntent::Recode,
    ];

    /// Radio label.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Unspecified => tr("Not sure: I set the options myself"),
            Self::AddKeep => tr("I added a disk: keep existing files where they are"),
            Self::AddSpread => tr("I added a disk: spread existing files onto it"),
            Self::Replace => tr("I replaced or removed a disk"),
            Self::Recode => tr("I changed K / M / shard size or placement"),
        }
    }

    /// What this choice means for what moves, the space and the safety.
    pub(crate) fn explain(self) -> &'static str {
        match self {
            Self::Unspecified => tr("The options below decide. The plan shows what it will really do before anything runs."),
            Self::AddKeep => tr("Nothing has to move. Existing files stay where they are and new uploads start using the new disk. Choose this when you only need more room."),
            Self::AddSpread => tr("Only as many existing shards as the balance needs move onto the new disk. Copies are made and verified first; originals stay until you clean up. Choose this to even out reads and free space."),
            Self::Replace => tr("Only the shards on the leaving disk are rebuilt on the other accounts; everything else stays. Keep the old disk connected and its account configured on this PC until clean-up is finished, or its files cannot be read and are skipped."),
            Self::Recode => tr("A new K / M or shard size re-encodes every affected archive, and a placement change needs Reapply placement below. This is the heaviest change: it needs temporary local disk and extra cloud space until you clean up."),
        }
    }

    /// Sets the plan options this intent stands for (the user's explicit click).
    pub(crate) fn apply(self, rebalance: &mut bool, reapply: &mut bool) {
        match self {
            Self::Unspecified => {}
            Self::AddKeep | Self::Replace => {
                *rebalance = false;
                *reapply = false;
            }
            Self::AddSpread => {
                *rebalance = true;
                *reapply = false;
            }
            Self::Recode => *rebalance = false,
        }
    }

    /// What kind of plan this intent should produce, when it says anything.
    pub(crate) fn expected(self) -> Option<PlanKind> {
        match self {
            Self::Unspecified => None,
            Self::AddKeep => Some(PlanKind::NothingMoves),
            Self::AddSpread => Some(PlanKind::Spread),
            Self::Replace => Some(PlanKind::Replace),
            Self::Recode => Some(PlanKind::Recode),
        }
    }
}

/// What a plan does, judged from the plan itself (not from what was said).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlanKind {
    /// No archive has to move or be re-encoded.
    NothingMoves,
    /// Shards of kept accounts move (rebalance or placement limits).
    Spread,
    /// Shards of accounts that left the pool are relocated.
    Replace,
    /// Archives are re-encoded (coding, shard size or reapplied placement).
    Recode,
}

impl PlanKind {
    /// Short description of the kind.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NothingMoves => tr("Nothing has to move"),
            Self::Spread => tr("Existing data is spread over the accounts"),
            Self::Replace => tr("Data of leaving accounts is relocated"),
            Self::Recode => tr("Archives are re-encoded"),
        }
    }
}

/// Account part of a pool remote (`name:` or `name:path`).
pub(crate) fn account_name(remote: &str) -> &str {
    let remote = remote.trim();
    remote.split_once(':').map_or(remote, |(name, _)| name)
}

/// Remotes the planner reports as no longer in the pool. It writes them into
/// an entry's detail as `N shard(s) on remotes no longer in the pool: a:, b:`;
/// a changed wording only means fewer names are shown, never a wrong action.
fn leaving_accounts(detail: &str) -> Vec<String> {
    const MARK: &str = "remotes no longer in the pool: ";
    let mut out = Vec::new();
    for part in detail.split("; ") {
        if let Some(at) = part.find(MARK) {
            out.extend(
                part[at + MARK.len()..]
                    .split(", ")
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
            );
        }
    }
    out
}

/// Optional rebalance moves the planner left out because their copies would
/// not fit while the originals are kept (`rebalance::PEAK_DEFERRED_NOTE`).
/// Read from the plan notes for display only; nothing depends on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeferredBalance {
    /// Archives or drive files whose balance moves were left out.
    pub units: usize,
    /// Capacity domains that were short at the peak (may be empty).
    pub short: Vec<String>,
}

fn deferred_balance(notes: &[String]) -> Option<DeferredBalance> {
    use crate::migration::rebalance::{PEAK_DEFERRED_DOMAINS, PEAK_DEFERRED_NOTE};
    let note = notes
        .iter()
        .map(|n| n.trim())
        .find(|n| n.starts_with(PEAK_DEFERRED_NOTE))?;
    let units = note[PEAK_DEFERRED_NOTE.len()..]
        .trim_start()
        .strip_prefix("for ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let short = note
        .rfind(PEAK_DEFERRED_DOMAINS)
        .map(|at| {
            note[at + PEAK_DEFERRED_DOMAINS.len()..]
                .split(", ")
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Some(DeferredBalance { units, short })
}

fn sum_disks(
    preview: Option<&StoragePreview>,
    get: impl Fn(&DiskStoragePreview) -> Option<u64>,
) -> Option<u64> {
    let preview = preview?;
    if preview.disks.is_empty() {
        return None;
    }
    preview
        .disks
        .iter()
        .try_fold(0u64, |sum, disk| sum.checked_add(get(disk)?))
}

/// The numbers and findings of one plan that the disk change views show.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlanFacts {
    /// What the plan does.
    pub kind: PlanKind,
    /// Archives already valid, relocated, re-encoded, lost.
    pub kept: usize,
    pub relocate: usize,
    pub reencode: usize,
    pub lost: usize,
    /// Accounts that left the pool (as far as the plan names them).
    pub leaving: Vec<String>,
    /// Accounts whose shards could not be read from this PC (removed and not
    /// configured, or unlisted): their files are skipped, never deleted.
    pub unreachable: Vec<String>,
    /// Estimated transfer of the archives part.
    pub download_bytes: u64,
    pub upload_bytes: u64,
    pub new_storage_bytes: u64,
    pub estimated_seconds: Option<(f64, f64)>,
    /// Approximate stored size of every archive: what a full re-upload writes.
    pub full_reupload_bytes: u64,
    /// Data that really changes disk (logical), summed over the disks.
    pub logical_move_bytes: Option<u64>,
    /// Bytes copied to make the replacement archives (originals are kept).
    pub copy_bytes: Option<u64>,
    /// Extra physical space at the peak (originals retained).
    pub peak_extra_bytes: Option<u64>,
    /// Smallest headroom over the disks; negative = short.
    pub min_headroom: Option<i128>,
    /// Disks whose headroom at the peak is negative.
    pub short_accounts: Vec<String>,
    /// Disks that receive / give logical data, with the bytes.
    pub receiving: Vec<(String, u64)>,
    pub giving: Vec<(String, u64)>,
    /// Peak local scratch need.
    pub scratch_peak_bytes: Option<u64>,
    /// The plan's own quota verdict.
    pub quota_ok: Option<bool>,
    /// Rebalance moves left for a later plan because they did not fit at
    /// the peak (mandatory moves are never left out).
    pub deferred_balance: Option<DeferredBalance>,
}

impl PlanFacts {
    /// Reads a plan; the plan is not changed.
    pub(crate) fn from_plan(plan: &Plan) -> Self {
        let mut leaving = BTreeSet::new();
        let mut unreachable = BTreeSet::new();
        let mut total: u128 = 0;
        for entry in plan
            .entries
            .iter()
            .filter(|e| e.action != Action::ImmutableObjectCapability)
        {
            total += u128::from(entry.size);
            if let Some(detail) = &entry.detail {
                leaving.extend(leaving_accounts(detail));
            }
            for group in &entry.losses {
                for missing in &group.missing {
                    if missing.reason == MissingReason::RemoteRemoved {
                        unreachable.insert(missing.remote.clone());
                    }
                }
            }
        }
        let counts = &plan.counts;
        let kind = if counts.reencode > 0 {
            PlanKind::Recode
        } else if !leaving.is_empty() || !unreachable.is_empty() {
            PlanKind::Replace
        } else if counts.relocate > 0 {
            PlanKind::Spread
        } else {
            PlanKind::NothingMoves
        };
        let data = u128::from(plan.target.data_shards.max(1) as u64);
        let parity = u128::from(plan.target.parity_shards as u64);
        let full = u64::try_from(total * (data + parity) / data).unwrap_or(u64::MAX);
        let preview = plan.storage_preview.as_ref();
        let (mut receiving, mut giving, mut short) = (Vec::new(), Vec::new(), Vec::new());
        if let Some(preview) = preview {
            for disk in &preview.disks {
                if let Some(bytes) = disk.logical_move_in_bytes.filter(|b| *b > 0) {
                    receiving.push((disk.capacity_domain.clone(), bytes));
                }
                if let Some(bytes) = disk.logical_move_out_bytes.filter(|b| *b > 0) {
                    giving.push((disk.capacity_domain.clone(), bytes));
                }
                if disk.headroom_bytes.is_some_and(|h| h < 0) {
                    short.push(disk.capacity_domain.clone());
                }
            }
        }
        Self {
            kind,
            kept: counts.unaffected,
            relocate: counts.relocate,
            reencode: counts.reencode,
            lost: counts.lost,
            leaving: leaving.into_iter().collect(),
            unreachable: unreachable.into_iter().collect(),
            download_bytes: plan.download_bytes,
            upload_bytes: plan.upload_bytes,
            new_storage_bytes: plan.new_storage_bytes,
            estimated_seconds: plan.estimated_seconds,
            full_reupload_bytes: full,
            logical_move_bytes: sum_disks(preview, |d| d.logical_move_in_bytes),
            copy_bytes: sum_disks(preview, |d| d.actual_copy_bytes),
            peak_extra_bytes: sum_disks(preview, |d| d.additional_created_bytes),
            min_headroom: preview
                .and_then(|p| p.disks.iter().filter_map(|d| d.headroom_bytes).min()),
            short_accounts: short,
            receiving,
            giving,
            scratch_peak_bytes: preview.and_then(|p| p.local_scratch_peak_bytes),
            quota_ok: plan.quota_ok,
            deferred_balance: deferred_balance(&plan.notes),
        }
    }

    /// Share of the stored data that changes disk, in percent (about).
    pub(crate) fn move_share_percent(&self) -> Option<u64> {
        let moved = self.logical_move_bytes?;
        if self.full_reupload_bytes == 0 {
            return None;
        }
        let percent = u128::from(moved) * 100 / u128::from(self.full_reupload_bytes);
        Some(percent.min(100) as u64)
    }

    /// Share of a full re-upload that this plan uploads, in percent (about).
    pub(crate) fn upload_share_percent(&self) -> Option<u64> {
        if self.full_reupload_bytes == 0 {
            return None;
        }
        let percent = u128::from(self.upload_bytes) * 100 / u128::from(self.full_reupload_bytes);
        Some(percent.min(100) as u64)
    }

    /// Archives that will be moved or re-encoded.
    pub(crate) fn movable(&self) -> usize {
        self.relocate + self.reencode
    }
}

/// A saved plan, kept in memory to compare with the next one.
#[derive(Debug, Clone)]
pub(crate) struct PlanSnapshot {
    pub plan: Plan,
    pub drive: Option<DrivePlan>,
    pub facts: PlanFacts,
    pub intent: ChangeIntent,
}

/// Facts of a recorded migration, read once from its frozen plan in the cloud
/// journal: what a resume must be checked against.
#[derive(Debug, Clone)]
pub(crate) struct PlanBrief {
    /// The pool policy the plan migrates to.
    pub target: PoolDefinition,
    /// Findings of the plan.
    pub facts: PlanFacts,
    /// Why the plan must not run as it is (`plan::ensure_complete`).
    pub blocked: Option<String>,
}

impl PlanBrief {
    /// Reads a plan.
    pub(crate) fn from_plan(plan: &Plan) -> Self {
        Self::with_facts(plan, PlanFacts::from_plan(plan))
    }

    /// Reads a plan whose facts were already computed.
    pub(crate) fn with_facts(plan: &Plan, facts: PlanFacts) -> Self {
        Self {
            target: plan.target.clone(),
            facts,
            blocked: crate::migration::plan::ensure_complete(plan)
                .err()
                .map(|error| format!("{error:#}")),
        }
    }
}

/// Differences between the pool as saved now and the target a plan froze.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Drift {
    /// Accounts in the pool now that the plan does not know.
    AccountsAdded(Vec<String>),
    /// Accounts the plan moves data onto that are no longer in the pool.
    AccountsRemoved(Vec<String>),
    Placement,
    Coding,
    ShardSize,
    NativeCrypt,
}

impl Drift {
    /// Whether running the plan as it is would put data where the pool no
    /// longer wants it. New accounts only mean the plan does not use them.
    pub(crate) fn blocking(&self) -> bool {
        !matches!(self, Self::AccountsAdded(_))
    }

    /// One line for the user.
    pub(crate) fn text(&self) -> String {
        match self {
            Self::AccountsAdded(names) => trf(
                "Accounts added to the pool after this plan: {names}. The plan does not use them.",
                &[("names", &names.join(", "))],
            ),
            Self::AccountsRemoved(names) => trf(
                "Accounts removed from the pool after this plan: {names}. The plan would still put data on them.",
                &[("names", &names.join(", "))],
            ),
            Self::Placement => tr("The pool placement changed after this plan.").to_string(),
            Self::Coding => tr("K or M changed after this plan.").to_string(),
            Self::ShardSize => tr("The shard size changed after this plan.").to_string(),
            Self::NativeCrypt => tr("The native crypt setting changed after this plan.").to_string(),
        }
    }
}

/// What differs between the saved pool and a plan's frozen target. Accounts
/// are compared by name (the part before the colon), because the plan stores
/// remotes with their roots applied.
pub(crate) fn drift(saved: &PoolDefinition, planned: &PoolDefinition) -> Vec<Drift> {
    let now: BTreeSet<&str> = saved.remotes.iter().map(|r| account_name(r)).collect();
    let then: BTreeSet<&str> = planned.remotes.iter().map(|r| account_name(r)).collect();
    let mut out = Vec::new();
    let added: Vec<String> = now.difference(&then).map(|s| (*s).to_owned()).collect();
    if !added.is_empty() {
        out.push(Drift::AccountsAdded(added));
    }
    let removed: Vec<String> = then.difference(&now).map(|s| (*s).to_owned()).collect();
    if !removed.is_empty() {
        out.push(Drift::AccountsRemoved(removed));
    }
    if saved.placement != planned.placement {
        out.push(Drift::Placement);
    }
    if saved.data_shards != planned.data_shards || saved.parity_shards != planned.parity_shards {
        out.push(Drift::Coding);
    }
    if saved.shard_size != planned.shard_size {
        out.push(Drift::ShardSize);
    }
    if saved.native_crypt != planned.native_crypt {
        out.push(Drift::NativeCrypt);
    }
    out
}

/// Says when the finished plan does not match what the user said they did.
pub(crate) fn intent_mismatch(intent: ChangeIntent, facts: &PlanFacts) -> Option<String> {
    let expected = intent.expected()?;
    if expected == facts.kind {
        return None;
    }
    let names = facts
        .leaving
        .iter()
        .chain(&facts.unreachable)
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join(", ");
    Some(match (intent, facts.kind) {
        (ChangeIntent::AddKeep | ChangeIntent::AddSpread, PlanKind::Replace) => trf(
            "Accounts left the pool ({names}), so this plan relocates their data: it is a replacement, not only an addition. If that is not what you did, check Storage > Pools.",
            &[("names", &names)],
        ),
        (ChangeIntent::AddKeep, PlanKind::Spread) => tr("This plan moves shards of existing files although you chose to keep them in place. Rebalance is on or the placement policy requires it.").into(),
        (ChangeIntent::AddSpread, PlanKind::NothingMoves) => tr("Nothing needs to move: the accounts are already balanced enough. New uploads still use the new disk.").into(),
        (ChangeIntent::Replace, PlanKind::NothingMoves) => tr("No account left the pool, so nothing has to move. Did you remove the old account from the pool in Storage > Pools?").into(),
        (ChangeIntent::Replace, PlanKind::Spread) => tr("No account left the pool; this plan only rebalances existing data.").into(),
        (_, PlanKind::Recode) => tr("Archives are re-encoded: the coding, the shard size or the placement differs from how they are stored. That copies much more data than adding or replacing a disk.").into(),
        (ChangeIntent::Recode, _) => tr("No archive needs re-encoding: the coding and shard size already match. For a placement change, tick Reapply placement and plan again.").into(),
        _ => tr("This plan does not match what you said you changed. Check the numbers below.").into(),
    })
}

/// A suggestion about the plan, optionally with a one-click way back to the
/// plan step with another preset (the plan under review is kept to compare).
#[derive(Debug, Clone)]
pub(crate) struct Recommendation {
    pub tone: StatusTone,
    pub text: String,
    /// Button label and the intent to preset; never runs anything.
    pub replan: Option<(&'static str, ChangeIntent)>,
}

/// Suggestions for the plan under review.
pub(crate) fn recommendations(intent: ChangeIntent, facts: &PlanFacts) -> Vec<Recommendation> {
    let mut out = Vec::new();
    if !facts.short_accounts.is_empty() {
        out.push(Recommendation {
            tone: StatusTone::Error,
            text: trf(
                "Not enough free space at the peak on: {names}. Originals stay until clean-up, so the copies need room first. Free space there or add capacity, then plan again.",
                &[("names", &facts.short_accounts.join(", "))],
            ),
            replan: None,
        });
    }
    if !facts.unreachable.is_empty() {
        out.push(Recommendation {
            tone: StatusTone::Warning,
            text: trf(
                "These accounts could not be read from this PC: {names}. Their files are skipped and never deleted. Keep the old disk connected and its account configured here, then plan again to move them.",
                &[("names", &facts.unreachable.join(", "))],
            ),
            replan: Some((tr("Plan again"), intent)),
        });
    }
    if let Some(deferred) = &facts.deferred_balance {
        let names = if deferred.short.is_empty() {
            tr("some accounts").to_owned()
        } else {
            deferred.short.join(", ")
        };
        out.push(Recommendation {
            tone: StatusTone::Info,
            text: trf(
                "Rebalance left the balance moves of {n} file(s) for later: their copies would not fit on {names} while the originals are kept. Every shard that has to leave is still in this plan. Run it and finish clean-up, then plan the spread again to continue.",
                &[("n", &deferred.units), ("names", &names)],
            ),
            replan: None,
        });
    }
    let spread_like = matches!(intent, ChangeIntent::AddSpread | ChangeIntent::Unspecified)
        && facts.kind == PlanKind::Spread;
    if spread_like {
        if let (Some(bytes), Some(percent)) = (facts.logical_move_bytes, facts.move_share_percent())
        {
            if percent >= 25 {
                out.push(Recommendation {
                    tone: StatusTone::Info,
                    text: trf(
                        "This spreads about {size} ({percent}% of the stored data). Keeping files in place moves nothing, and new uploads still fill the new disk. Plan that too and compare before you decide.",
                        &[("size", &format_bytes(bytes)), ("percent", &percent)],
                    ),
                    replan: Some((tr("Plan keep-in-place to compare"), ChangeIntent::AddKeep)),
                });
            }
        }
    }
    if intent == ChangeIntent::AddKeep && facts.kind == PlanKind::NothingMoves {
        out.push(Recommendation {
            tone: StatusTone::Success,
            text: tr("Nothing moves. New uploads use the new disk and existing files stay. To let the new disk take over part of the existing data, plan the spread variant.").into(),
            replan: Some((tr("Plan spread to compare"), ChangeIntent::AddSpread)),
        });
    }
    if facts.kind == PlanKind::Replace && facts.unreachable.is_empty() {
        let moved = facts.logical_move_bytes.unwrap_or(facts.upload_bytes);
        out.push(Recommendation {
            tone: StatusTone::Info,
            text: trf(
                "Only shards on the leaving accounts ({names}) are relocated: about {size}. Everything else stays where it is.",
                &[
                    ("names", &facts.leaving.join(", ")),
                    ("size", &format_bytes(moved)),
                ],
            ),
            replan: None,
        });
    }
    out
}

/// Phases of the safe order, source kept until the very end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Phase {
    Plan,
    Copy,
    Adopt,
    Cleanup,
    Detach,
}

impl Phase {
    /// Label of the phase in the safe order strip.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Plan => tr("Plan"),
            Self::Copy => tr("Copy and verify"),
            Self::Adopt => tr("Adopt drive"),
            Self::Cleanup => tr("Clean up"),
            Self::Detach => tr("Disconnect the old disk"),
        }
    }

    /// What happens to the sources in this phase.
    pub(crate) fn source_note(self) -> &'static str {
        match self {
            Self::Plan => tr("Planning only reads. Nothing is changed."),
            Self::Copy => tr("Sources are only read and copied; nothing is deleted or overwritten."),
            Self::Adopt => tr("Adopting switches the drive layout. Archive sources are untouched."),
            Self::Cleanup => tr("Replaced originals go to a quarantine first and are deleted only after the grace period."),
            Self::Detach => tr("Only after clean-up has finished is the old disk no longer needed."),
        }
    }
}

/// The phase the migration is in, from what the cloud journal reports.
pub(crate) fn current_phase(
    step: Step,
    status: Option<&MigrationStatus>,
    drive: Option<&DriveStatus>,
) -> Phase {
    match step {
        Step::Plan => return Phase::Plan,
        // A fresh plan with nothing to move reads as complete; it has not run.
        Step::Review => return Phase::Copy,
        _ => {}
    }
    let Some(status) = status else {
        return Phase::Copy;
    };
    if status.abandoned || !status.complete {
        return Phase::Copy;
    }
    if let Some(drive) = drive {
        if drive.adopted.is_none() {
            return if drive.ready {
                Phase::Adopt
            } else {
                Phase::Copy
            };
        }
    }
    Phase::Cleanup
}

/// Whether a recorded migration has left the planned state: it has records,
/// switched entries, or its drive part started.
pub(crate) fn has_started(status: &MigrationStatus, drive: Option<&DriveStatus>) -> bool {
    status.switched > 0
        || status.verified > 0
        || !status.pcs.is_empty()
        || drive.is_some_and(|d| d.frozen || d.adopted.is_some())
}

/// What a resume of one recorded migration needs, before the button is shown.
#[derive(Debug, Clone, Default)]
pub(crate) struct ResumeGate {
    /// The Resume button may be pressed (after the acknowledgement, if any).
    pub allowed: bool,
    /// Why it may not, when it may not.
    pub blocked: Option<String>,
    /// The pool changed since a started migration was planned: the user must
    /// acknowledge that the resume finishes the earlier plan.
    pub needs_ack: bool,
    /// Lost entries need an explicit acknowledgement even on the resume paths.
    pub skipped: usize,
    /// What differs between the saved pool and the plan.
    pub drift: Vec<Drift>,
    /// Lines to show above the button.
    pub notes: Vec<(StatusTone, String)>,
}

/// Inputs of [`resume_gate`].
pub(crate) struct ResumeInput<'a> {
    pub status: &'a MigrationStatus,
    pub drive: Option<&'a DriveStatus>,
    /// The existing rule: not abandoned, and archives or the drive part remain.
    pub resumable: bool,
    pub brief: Option<&'a Result<PlanBrief, String>>,
    pub saved: Option<&'a PoolDefinition>,
    /// This PC's id in the journal.
    pub pc: &'a str,
    pub now: u64,
    pub take_over: bool,
}

fn block(gate: &mut ResumeGate, text: String) {
    gate.allowed = false;
    if gate.blocked.is_none() {
        gate.blocked = Some(text);
    }
}

/// Applies to Resume the guards Start has: a plan that was never started must
/// still match the pool, fit the free space and be complete; a started one
/// needs an acknowledgement when the pool has changed since. Also says when
/// another PC was recently working on it.
pub(crate) fn resume_gate(input: &ResumeInput<'_>) -> ResumeGate {
    let mut gate = ResumeGate {
        allowed: input.resumable,
        ..ResumeGate::default()
    };
    if !input.resumable {
        return gate;
    }
    let status = input.status;
    let started = has_started(status, input.drive);
    let brief = match input.brief {
        Some(Ok(brief)) => Some(brief),
        _ => None,
    };
    gate.skipped = status.lost.len().max(brief.map_or(0, |b| b.facts.lost))
        .saturating_add(input.drive.map_or(0, |d| d.lost.len()));
    if input.saved.is_none() {
        block(&mut gate, tr("The saved pool or its storage paths do not match this plan. Review the original destinations before continuing.").into());
    }
    if started && brief.is_none() {
        block(&mut gate, tr("Loading the plan details from the cloud journal…").into());
    }
    if let (Some(brief), Some(saved)) = (brief, input.saved) {
        gate.drift = drift(saved, &brief.target);
    }
    if started {
        gate.needs_ack = !gate.drift.is_empty();
    } else if gate.drift.iter().any(Drift::blocking) {
        block(
            &mut gate,
            tr("The pool changed after this plan was made (see below). Discard it and make a new plan.").into(),
        );
    }
    if !started {
        match input.brief {
            None => block(
                &mut gate,
                tr("Loading the plan details from the cloud journal…").into(),
            ),
            Some(Err(error)) => block(
                &mut gate,
                trf(
                    "The plan details could not be read: {error}",
                    &[("error", error)],
                ),
            ),
            Some(Ok(brief)) => {
                if let Some(reason) = &brief.blocked {
                    block(&mut gate, reason.clone());
                }
                if brief.facts.quota_ok == Some(false) {
                    block(
                        &mut gate,
                        tr("The plan does not fit the free space. Free space or add an account, then plan again.").into(),
                    );
                }
            }
        }
    }
    let total = status.to_move;
    gate.notes.push((
        StatusTone::Neutral,
        trf(
            "Continues migration {id} where it stopped: {done}/{total} switched, {verified} verified and waiting to switch, {unknown} to retry. Finished entries are not repeated; no original is deleted here.",
            &[
                ("id", &super::state::short_id(&status.migration_id)),
                ("done", &status.switched),
                ("total", &total),
                ("verified", &status.verified),
                ("unknown", &status.failed_unknown),
            ],
        ),
    ));
    let lease = crate::migration::execute::CLAIM_LEASE_SECONDS;
    let age = input.now.saturating_sub(status.last_activity_unix);
    if started && age < lease {
        if let Some(last) = status.pcs.first().filter(|pc| pc.as_str() != input.pc) {
            let when = relative_age_at(input.now, status.last_activity_unix);
            if input.take_over {
                gate.notes.push((
                    StatusTone::Info,
                    trf(
                        "Taking over: unfinished work of {pc} (last seen {when}) is claimed by this PC now.",
                        &[("pc", last), ("when", &when)],
                    ),
                ));
            } else {
                let left = (lease - age) / 60 + 1;
                gate.notes.push((
                    StatusTone::Warning,
                    trf(
                        "{pc} worked on this migration {when}. If it is still running, do not resume here: wait until it stops or its claims expire in about {left} min. If it crashed or was turned off, tick Take over work of a stopped PC.",
                        &[("pc", last), ("when", &when), ("left", &left)],
                    ),
                ));
            }
        }
    }
    for item in &gate.drift {
        gate.notes.push((StatusTone::Warning, item.text()));
    }
    gate
}

#[cfg(test)]
#[path = "disk_change_tests.rs"]
mod tests;
