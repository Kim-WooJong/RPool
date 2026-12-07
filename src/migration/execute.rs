//! Orchestrator (work package C): create a migration (plan + publish), run it
//! with resume, abandon it.
//!
//! Resume is driven only by the cloud journal: records are folded per entry
//! (see [`progress`]) and every decision is idempotent. The run never deletes
//! anything; old archives stay readable, replacements always get a new id.
use super::journal::Journal;
use super::live_control::{LiveControl, LiveRun};
use super::model::{self, Action, Entry, GroupLoss, Plan, Record, RecordState};
use super::plan::PlanOptions;
use crate::prelude::*;
use crate::storage::error::{StorageError, StorageErrorKind, FailureDiagnostic};

/// Advisory lease: another PC's claim younger than this is left alone.
pub(crate) const CLAIM_LEASE_SECONDS: u64 = 2 * 60 * 60;

/// Plans `pool` and publishes the plan to the cloud journal, with the drive
/// part (unless `options.skip_drive`). The drive
/// plan is published before `plan.json`, so a listed migration always has
/// the drive part it was planned with.
pub(crate) fn create_with_drive(
    rclone: &str,
    pool: &str,
    options: &PlanOptions,
) -> Result<(Plan, Option<super::drive_model::DrivePlan>)> {
    let (plan, drive) = super::plan::plan_with_drive(rclone, pool, options)?;
    let mut phases = super::plan::Phases::start();
    let journal = Journal::open(rclone, pool, &plan.migration_id)?;
    if let Some(drive) = &drive {
        super::drive_journal::publish_plan(&journal, drive)?;
    }
    journal.publish_plan(&plan)?;
    phases.lap("publish plan");
    Ok((plan, drive))
}

/// Archives migrated at once when `--parallel` is not given.
pub(crate) const DEFAULT_PARALLEL: usize = 4;
/// Upper bound for `--parallel` (each archive also runs the pool's own
/// relocation workers, so N archives use up to N x workers rclone calls).
pub(crate) const MAX_PARALLEL: usize = 16;

/// Options of `pool migrate run`, shared by the archive and drive parts.
#[derive(Debug, Clone, Default)]
pub(crate) struct RunOptions {
    /// Stop cleanly between entries when this file exists (`--stop-file`).
    pub stop_file: Option<PathBuf>,
    /// Treat other PCs' unexpired claims as abandoned (after a PC crashed).
    pub take_over: bool,
    /// Archives processed concurrently (None: [`DEFAULT_PARALLEL`]).
    pub parallel: Option<usize>,
    /// Shard transfers per archive instead of the pool's workers
    /// (`--transfers`); archives then default to one at a time.
    pub transfers: Option<usize>,
    /// Bandwidth limit of the whole run (`--bwlimit` timetable syntax).
    pub bwlimit: Option<String>,
    /// Folder of the run's live controls (`--control-dir`); `None`: an
    /// automatic folder under `<config>/migrations/<id>/live`.
    pub control_dir: Option<PathBuf>,
    /// Live controls of this run (set by [`run`]; `None` keeps the values
    /// fixed, e.g. for adoption).
    pub live: Option<Arc<LiveControl>>,
}

impl RunOptions {
    /// Applies `transfers` and `bwlimit` to `plan` and this process; returns
    /// the archives-at-once request to use. Called by `run` before any work.
    fn throttle(&self, plan: &mut Plan) -> Result<Option<usize>> {
        let mut parallel = self.parallel;
        if let Some(transfers) = self.transfers {
            plan.target.workers = transfers.max(1);
            parallel = parallel.or(Some(1));
        }
        if let Some(text) = self
            .bwlimit
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            let table = crate::storage::account::bandwidth::Timetable::parse(text)
                .with_context(|| format!("invalid --bwlimit {text:?}"))?;
            let streams = plan.target.workers.max(1) * effective_parallel(parallel, usize::MAX);
            crate::storage::rclone::process_limit::set(table, streams);
            println!("migration_bwlimit={text} streams={streams}");
        }
        Ok(parallel)
    }
}

/// Worker count actually used: the request (or the default) clamped to
/// `1..=MAX_PARALLEL` and to the number of archives to move.
pub(crate) fn effective_parallel(requested: Option<usize>, work: usize) -> usize {
    requested
        .unwrap_or(DEFAULT_PARALLEL)
        .clamp(1, MAX_PARALLEL)
        .min(work.max(1))
}

/// Error a relocation/re-encode returns when some group has fewer than K
/// readable shards. `run` records the entry as `Lost` with these losses; any
/// other error is treated as a provider problem (`Unknown`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unrecoverable(pub Vec<GroupLoss>);

impl std::fmt::Display for Unrecoverable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "LostGroup: {} group(s) have fewer than K readable shards",
            self.0.len()
        )
    }
}
impl std::error::Error for Unrecoverable {}

/// Runs (or resumes) `migration_id` of `pool` until every movable entry is
/// switched, the stop file appears, or an error stops it. Never deletes.
pub(crate) fn run(
    rclone: &str,
    pool: &str,
    migration_id: &str,
    options: &RunOptions,
) -> Result<()> {
    let journal = Journal::open(rclone, pool, migration_id)?;
    let (plan, records) = load_resume(&journal, pool, migration_id)?;
    if crate::pool::load_pool_store()
        .ok()
        .and_then(|store| store.pools.get(pool).cloned())
        .is_some_and(|saved| saved.placement != plan.target.placement)
    {
        eprintln!("[warning] saved pool placement differs from this migration's frozen target; this run keeps the planned placement. Make a new plan to use the saved placement");
    }
    // What `--transfers 0` / no `--transfers` means, before throttling.
    let pool_workers = plan.target.workers.max(1);
    let mut runtime_plan=plan.clone();
    let parallel = options.throttle(&mut runtime_plan)?;
    let live_run = open_live(options, parallel, pool, migration_id, pool_workers)?;
    let options = &RunOptions {
        parallel,
        live: live_run.as_ref().map(LiveRun::control),
        ..options.clone()
    };
    let work_root = crate::config::app_config_dir()?
        .join("migrations")
        .join(migration_id);
    fs::create_dir_all(&work_root)?;
    let effects = LiveEffects {
        rclone,
        journal: &journal,
        plan: &plan,
        work_root,
        stop_file: options.stop_file.clone(),
        take_over: options.take_over,
        switch_lock: Mutex::new(()),
        first_failure: Mutex::new(None),
        live: options.live.as_deref(),
        runtime_target: &runtime_plan.target,
    };
    println!(
        "migration_parallel={}",
        effective_parallel(options.parallel, order(&plan.entries).len())
    );
    let pc = pc_id();
    let live = options.live.as_deref();
    let mut summary = resume_entries(&journal, &plan, &records, &pc, &effects, options.parallel, live)?;
    // Drive files go last (they switch only on adoption).
    if !summary.stopped {
        match super::drive_run::run(rclone, &journal, &plan, options, &pc) {
            Ok(Some(drive)) => super::drive_run::merge(&mut summary, drive),
            Ok(None) => {}
            Err(error) => {
                let _ = summary.finish();
                let error = error.context("drive part of the migration");
                let first = effects.first_failure.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                return Err(match first {
                    Some(cause) => error.context(format!("first provider cause={cause}; final termination follows")),
                    None => error,
                });
            }
        }
    }
    let result = summary.finish();
    let first = effects.first_failure.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    match first {
        Some(cause) => result.map_err(|termination| termination.context(format!("first provider cause={cause}; final termination follows"))),
        None => result,
    }
}

/// Journal-authoritative resume inputs of [`run`]: the frozen plan and the
/// records, read only. Never publishes or rewrites the immutable plan and
/// never queries quotas; finished/Verified entries need no new reservation.
pub(crate) fn load_resume(journal: &Journal, pool: &str, migration_id: &str) -> Result<(Plan, Vec<Record>)> {
    let plan = journal
        .load_plan()?
        .ok_or_else(|| anyhow!("migration not found in the cloud: {migration_id}"))?;
    super::exact::ack(&plan)?;
    super::plan::ensure_complete(&plan)?;
    // Journal completion is authoritative. Finished/Verified entries require
    // no new output reservation; pending entries derive legacy contracts at build.
    let records = journal.records()?;
    if is_abandoned(&records) {bail!("migration was abandoned; create a new plan");}
    if plan.migration_id != migration_id || plan.pool != pool {
        bail!("journal plan does not belong to {pool}/{migration_id}");
    }
    Ok((plan, records))
}

/// The archive part of [`run`]: one resume pass over `records` plus the single
/// automatic retry of proven not-performed failures (journal re-read). Every
/// output preparation/admission happens inside `Effects::build` (production:
/// `LiveEffects::build` → `exact::prepare` + `storage_preview::admit_entry`),
/// so only entries that actually build are charged.
pub(crate) fn resume_entries(
    journal: &Journal,
    plan: &Plan,
    records: &[Record],
    pc: &str,
    effects: &dyn Effects,
    parallel: Option<usize>,
    live: Option<&LiveControl>,
) -> Result<RunSummary> {
    let mut summary = run_core_with(plan, records, pc, effects, parallel, live)?;
    if !summary.stopped && !summary.unknown.is_empty() {
        // Only proven not-performed failures may receive a fresh automatic
        // attempt; ambiguous writes remain pending for explicit review.
        let retry_records = journal.records()?;
        let retry_state = progress(&retry_records);
        // A fresh archive id is not permission to automatically repeat an
        // ambiguous mutation. Keep those failures pending for explicit review.
        let retry: Vec<_> = unknown_entries(plan, &retry_records).into_iter().filter(|entry| {
            match retry_state.get(&entry.archive_id) {
                Some(Progress::Unknown(r)) => r.detail.as_deref().is_some_and(|note| {
                    crate::storage::error::FailureDiagnostic::from_note(note, r.ts_unix).outcome
                        != crate::storage::error::FailureOutcome::Unknown
                }),
                _ => false,
            }
        }).collect();
        if !retry.is_empty() {
            println!("migration_retry_unknown={}", retry.len());
            std::thread::sleep(RETRY_UNKNOWN_DELAY);
            let names: Vec<String> = retry.iter().map(|e| e.original_name.clone()).collect();
            let retry_plan = Plan {
                entries: retry,
                ..plan.clone()
            };
            let second = run_core_with(
                &retry_plan,
                &journal.records()?,
                pc,
                effects,
                parallel,
                live,
            )?;
            summary.unknown.retain(|u| !names.contains(u));
            summary.unknown.extend(second.unknown);
            summary.switched_now += second.switched_now;
            summary.lost += second.lost;
            summary.claimed_elsewhere += second.claimed_elsewhere;
            summary.stopped = second.stopped;
        }
    }
    Ok(summary)
}

/// Opens the run's live controls. With an explicit `--control-dir` a
/// failure stops the run (the caller asked for that folder); otherwise the
/// run goes on with fixed values and says so.
fn open_live(
    options: &RunOptions,
    parallel: Option<usize>,
    pool: &str,
    migration_id: &str,
    pool_workers: usize,
) -> Result<Option<LiveRun>> {
    let initial = super::live_control::initial_settings(
        parallel,
        options.transfers,
        options.bwlimit.as_deref(),
    );
    match LiveRun::open(
        options.control_dir.as_deref(),
        pool,
        migration_id,
        pool_workers,
        initial,
    ) {
        Ok(run) => Ok(Some(run)),
        Err(error) if options.control_dir.is_some() => Err(error.context("--control-dir")),
        Err(error) => {
            eprintln!("[warning] live controls are off for this run (values stay fixed): {error:#}");
            Ok(None)
        }
    }
}

/// Movable entries whose latest attempt ended unknown, in dispatch order.
pub(crate) fn unknown_entries(plan: &Plan, records: &[Record]) -> Vec<Entry> {
    let state = progress(records);
    order(&plan.entries)
        .into_iter()
        .filter(|e| matches!(state.get(&e.archive_id), Some(Progress::Unknown(_))))
        .cloned()
        .collect()
}

/// Pause before the one automatic retry of archives that ended unknown.
const RETRY_UNKNOWN_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

/// Marks a migration abandoned (other PCs stop offering it).
pub(crate) fn abandon(rclone: &str, pool: &str, migration_id: &str) -> Result<()> {
    let journal = Journal::open(rclone, pool, migration_id)?;
    if journal.load_plan()?.is_none() {
        bail!("migration not found in the cloud: {migration_id}");
    }
    if let Some(adoption) = super::drive_journal::load_adoption(&journal)? {
        bail!(
            "the drive of migration {migration_id} was already adopted (epoch {}); it cannot be abandoned. Nothing was deleted",
            &adoption.epoch[..12]
        );
    }
    journal.append(&Record {
        entry: String::new(),
        state: RecordState::Abandoned,
        attempt_id: random_hex(12)?,
        pc_id: pc_id(),
        ts_unix: crate::utils::now_unix(),
        new_archive_id: None,
        new_manifest: None,
        losses: vec![],
        detail: Some("abandoned by user; nothing was deleted".into()),
    })?;
    println!("migration_abandoned={migration_id}");
    Ok(())
}

/// Name of this PC as recorded in the journal.
pub(crate) fn pc_id() -> String {
    for key in ["RPOOL_PC_ID", "HOSTNAME", "COMPUTERNAME"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if !value.is_empty() {
                return value.to_string();
            }
        }
    }
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown-pc".into())
}

/// `bytes` random bytes as lowercase hex; used for attempt and archive ids.
pub(crate) fn random_hex(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| anyhow!("random identifier: {e}"))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

// ---------------------------------------------------------------------------
// Journal folding for resume decisions.

/// Effective progress of one entry.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Progress {
    /// Latest claim (may be stale or from another PC).
    Claimed(Record),
    /// A replacement was built and verified but not yet switched.
    Verified(Record),
    /// The replacement is in use (done).
    Switched(Record),
    /// The entry cannot be recovered.
    Lost(Record),
    /// Last attempt ended with a provider error (no later claim).
    Unknown(Record),
}

/// Folds all records per entry. Completion states (`Switched` > `Verified`)
/// come from [`model::fold`] over the progress states only, so a transient
/// `Unknown`/`Orphan` record never hides a later success. `Unknown` counts
/// only when it is at least as recent as the latest claim.
pub(crate) fn progress(records: &[Record]) -> BTreeMap<String, Progress> {
    let progress_records: Vec<Record> = records
        .iter()
        .filter(|r| {
            !r.entry.is_empty()
                && matches!(
                    r.state,
                    RecordState::Claimed
                        | RecordState::Verified
                        | RecordState::Switched
                        | RecordState::Lost
                )
        })
        .cloned()
        .collect();
    let folded = model::fold(&progress_records);
    // Latest claim per entry (fold keeps the earliest among equal states).
    let mut latest_claim: BTreeMap<&str, &Record> = BTreeMap::new();
    let mut latest_unknown: BTreeMap<&str, &Record> = BTreeMap::new();
    for r in records {
        let map = match r.state {
            RecordState::Claimed => &mut latest_claim,
            RecordState::Unknown => &mut latest_unknown,
            _ => continue,
        };
        let slot = map.entry(r.entry.as_str()).or_insert(r);
        if (r.ts_unix, &r.attempt_id) > (slot.ts_unix, &slot.attempt_id) {
            *slot = r;
        }
    }
    let mut out = BTreeMap::new();
    for (entry, record) in folded {
        let state = match record.state {
            RecordState::Switched => Progress::Switched(record),
            RecordState::Verified => Progress::Verified(record),
            RecordState::Lost => Progress::Lost(record),
            _ => {
                let claim = latest_claim
                    .get(entry.as_str())
                    .map(|r| (*r).clone())
                    .unwrap_or(record);
                match latest_unknown.get(entry.as_str()) {
                    Some(u) if u.ts_unix >= claim.ts_unix => Progress::Unknown((*u).clone()),
                    _ => Progress::Claimed(claim),
                }
            }
        };
        out.insert(entry, state);
    }
    for (entry, unknown) in latest_unknown {
        if !entry.is_empty() && !out.contains_key(entry) {
            out.insert(entry.to_string(), Progress::Unknown(unknown.clone()));
        }
    }
    out
}

/// Migration-level abandonment.
pub(crate) fn is_abandoned(records: &[Record]) -> bool {
    records.iter().any(|r| r.state == RecordState::Abandoned)
}

/// Lowest redundancy margin (available - K over lossy groups); None when the
/// entry has no recorded losses.
fn margin(entry: &Entry) -> Option<i64> {
    entry
        .losses
        .iter()
        .map(|g| g.available as i64 - g.required_k as i64)
        .min()
}

/// Work order: entries with losses first (lowest margin first), then by size.
pub(crate) fn order(entries: &[Entry]) -> Vec<&Entry> {
    let mut out: Vec<&Entry> = entries
        .iter()
        .filter(|e| {
            matches!(
                e.action,
                Action::Relocate | Action::RelocateMinimal | Action::Reencode | Action::ReapplyPlacement
            )
        })
        .collect();
    out.sort_by(|a, b| {
        let key = |e: &Entry| (margin(e).is_none(), margin(e).unwrap_or(i64::MAX), e.size);
        key(a)
            .cmp(&key(b))
            .then_with(|| a.archive_id.cmp(&b.archive_id))
    });
    out
}

// ---------------------------------------------------------------------------
// Side-effect boundary, faked in tests.

/// A verified replacement.
#[derive(Debug, Clone)]
pub(crate) struct Replacement {
    /// Archive id of the replacement.
    pub new_archive_id: String,
    /// `remote:path/manifest.json` of one replica.
    pub new_manifest: String,
}

/// Shared by all run workers, hence `&self` and `Sync`: implementations
/// serialize whatever must not run concurrently (see [`LiveEffects`]).
pub(crate) trait Effects: Sync {
    /// Capture safe metadata; later stop errors must not replace it.
    fn note_failure(&self, _diagnostic: &FailureDiagnostic) {}
    /// Must be safe to call concurrently for records of different entries.
    fn append(&self, record: &Record) -> Result<()>;
    /// Fingerprint of the entry's current source manifest (Err: provider error).
    fn source_fingerprint(&self, entry: &Entry) -> Result<String>;
    /// Builds and fully verifies the replacement (relocate or re-encode).
    /// An [`Unrecoverable`] error means lost; any other error is unknown.
    fn build(&self, entry: &Entry, new_archive_id: &str) -> Result<Replacement>;
    /// Quick check that a recorded replacement manifest loads and validates.
    fn reverify(&self, entry: &Entry, new_archive_id: &str, new_manifest: &str) -> Result<()>;
    /// Makes the replacement visible (inventory + replacement note).
    fn switch(&self, entry: &Entry, replacement: &Replacement) -> Result<()>;
    /// Whether the stop file exists; checked between entries.
    fn stop_requested(&self) -> bool;
    /// Other PCs' unexpired claims may be taken over (the user asked for it).
    fn take_over(&self) -> bool {
        false
    }
    /// Current time, Unix seconds (fixed in tests).
    fn now(&self) -> u64 {
        crate::utils::now_unix()
    }
    /// A fresh random id (attempt ids, archive id suffixes).
    fn new_id(&self) -> Result<String> {
        random_hex(12)
    }
    /// Archive id of a fresh replacement.
    fn new_archive_id(&self) -> Result<String> {
        Ok(format!("migrate-{}", self.new_id()?))
    }
    /// One whole output line (`println!` locks stdout, so concurrent lines
    /// never interleave mid-line).
    fn say(&self, line: &str) {
        println!("{line}");
    }
}

/// Outcome of one run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct RunSummary {
    /// Entries in the run.
    pub total: usize,
    /// Entries switched during this run.
    pub switched_now: usize,
    /// Entries already switched by an earlier run or another PC.
    pub already_switched: usize,
    /// Entries found unrecoverable.
    pub lost: usize,
    /// Original names of entries that ended unknown (retry later).
    pub unknown: Vec<String>,
    /// Entries left alone because another PC holds a fresh claim.
    pub claimed_elsewhere: usize,
    /// The run stopped early because the stop file appeared.
    pub stopped: bool,
}

impl RunSummary {
    /// Prints the `migration_summary` line and turns a stopped run, unknown
    /// entries or entries claimed elsewhere into an error asking to run again.
    pub(crate) fn finish(self) -> Result<()> {
        println!(
            "migration_summary total={} switched_now={} already_switched={} lost={} unknown={} claimed_elsewhere={} stopped={}",
            self.total,
            self.switched_now,
            self.already_switched,
            self.lost,
            self.unknown.len(),
            self.claimed_elsewhere,
            self.stopped
        );
        if self.stopped {
            bail!("migration stopped by the stop file; run again to resume");
        }
        if !self.unknown.is_empty() {
            bail!(
                "{} entr(y/ies) ended unknown (provider errors or changed sources); run again to retry: {}",
                self.unknown.len(),
                self.unknown.join(", ")
            );
        }
        if self.claimed_elsewhere > 0 {
            bail!(
                "{} entr(y/ies) are claimed by another PC; run again later, or use --take-over if that PC stopped",
                self.claimed_elsewhere
            );
        }
        Ok(())
    }
}

/// A journal record of `state` for `entry` with the current time and no
/// replacement data; callers fill the optional fields.
fn record(
    effects: &dyn Effects,
    entry: &str,
    state: RecordState,
    attempt_id: &str,
    pc: &str,
) -> Record {
    Record {
        entry: entry.to_string(),
        state,
        attempt_id: attempt_id.to_string(),
        pc_id: pc.to_string(),
        ts_unix: effects.now(),
        new_archive_id: None,
        new_manifest: None,
        losses: vec![],
        detail: None,
    }
}

/// What happened to one work entry during this run.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// Switched by this run.
    SwitchedNow,
    /// Was already switched.
    AlreadySwitched,
    /// Unrecoverable.
    Lost,
    /// Original name, for the summary.
    Unknown(String),
    /// Another PC holds a fresh claim.
    ClaimedElsewhere,
}

/// The resume/run state machine over a frozen plan and the journal records.
///
/// Up to `parallel` archives (see [`effective_parallel`]) are processed at
/// once; each archive's own steps stay strictly ordered, and archives are
/// dispatched in [`order`]. With one worker this is the plain sequential
/// loop. An error that is not about one archive (e.g. the journal refusing
/// appends) stops dispatching, lets in-flight archives finish, and is
/// returned; the first such error wins.
///
/// Fixed-concurrency form (no live controls), kept as the shared contract
/// the fake-effects tests drive; [`run`] uses [`run_core_with`].
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn run_core(
    plan: &Plan,
    records: &[Record],
    pc: &str,
    effects: &dyn Effects,
    parallel: Option<usize>,
) -> Result<RunSummary> {
    run_core_with(plan, records, pc, effects, parallel, None)
}

/// [`run_core`] with optional live controls: then enough workers wait for
/// up to [`MAX_PARALLEL`] archives, and each archive is admitted only while
/// fewer than the current "archives at once" are in progress (re-read for
/// every admission). Lowering the value never interrupts an archive in
/// progress; raising it admits waiting archives within a moment.
pub(crate) fn run_core_with(
    plan: &Plan,
    records: &[Record],
    pc: &str,
    effects: &dyn Effects,
    parallel: Option<usize>,
    live: Option<&LiveControl>,
) -> Result<RunSummary> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use std::sync::PoisonError;

    if is_abandoned(records) {
        bail!(
            "migration {} was abandoned; create a new plan",
            plan.migration_id
        );
    }
    let state = progress(records);
    let mut summary = RunSummary::default();

    // Plan-time losses are recorded once so every PC's status shows them.
    for entry in plan.entries.iter().filter(|e| e.action == Action::Lost) {
        if unconfirmed_loss(&entry.losses) {
            summary.unknown.push(format!(
                "{} (legacy plan loss is unconfirmed; create a fresh plan)", entry.original_name
            ));
            continue;
        }
        if !matches!(state.get(&entry.archive_id), Some(Progress::Lost(_))) {
            let attempt = effects.new_id()?;
            let mut r = record(effects, &entry.archive_id, RecordState::Lost, &attempt, pc);
            r.losses = entry.losses.clone();
            r.detail = Some("unrecoverable at plan time".into());
            effects.append(&r)?;
        }
        summary.lost += 1;
    }
    for entry in plan.entries.iter().filter(|e| e.action == Action::Unknown) {
        summary.unknown.push(format!(
            "{} (not checked at plan time: {}; create a new plan)",
            entry.original_name,
            entry.detail.as_deref().unwrap_or("provider error")
        ));
    }

    let work = order(&plan.entries);
    summary.total = work.len();
    let total = work.len();
    let workers = match live {
        Some(_) => MAX_PARALLEL.min(total).max(1),
        None => effective_parallel(parallel, total),
    };

    let next = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    let halted = AtomicBool::new(false);
    let outcomes: Mutex<Vec<(usize, Outcome)>> = Mutex::new(Vec::with_capacity(total));
    let fatal: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let worker = || loop {
        if halted.load(SeqCst) || stopped.load(SeqCst) {
            break;
        }
        // Live admission: wait for a slot under the current limit.
        let _slot = match live {
            Some(live) => {
                let abort = || {
                    halted.load(SeqCst)
                        || stopped.load(SeqCst)
                        || next.load(SeqCst) >= total
                        || effects.stop_requested()
                };
                match live.admit(&abort) {
                    Some(slot) => Some(slot),
                    None => {
                        if effects.stop_requested() && !stopped.swap(true, SeqCst) {
                            effects.say("migration_stop_requested=true");
                        }
                        break;
                    }
                }
            }
            None => None,
        };
        let index = next.fetch_add(1, SeqCst);
        let Some(entry) = work.get(index) else {
            break;
        };
        if effects.stop_requested() {
            if !stopped.swap(true, SeqCst) {
                effects.say("migration_stop_requested=true");
            }
            break;
        }
        match process_entry(effects, &state, entry, index, total, pc) {
            Ok(outcome) => outcomes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((index, outcome)),
            Err(error) => {
                halted.store(true, SeqCst);
                fatal
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_or_insert(error);
                break;
            }
        }
    };
    if workers == 1 && live.is_none() {
        worker();
    } else {
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(worker);
            }
        });
    }
    if let Some(error) = fatal.into_inner().unwrap_or_else(PoisonError::into_inner) {
        return Err(error);
    }
    summary.stopped = stopped.into_inner();
    let mut outcomes = outcomes
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    // Deterministic summary (unknown names in work order) at any concurrency.
    outcomes.sort_by_key(|(index, _)| *index);
    for (_, outcome) in outcomes {
        match outcome {
            Outcome::SwitchedNow => summary.switched_now += 1,
            Outcome::AlreadySwitched => summary.already_switched += 1,
            Outcome::Lost => summary.lost += 1,
            Outcome::Unknown(name) => summary.unknown.push(name),
            Outcome::ClaimedElsewhere => summary.claimed_elsewhere += 1,
        }
    }
    Ok(summary)
}

/// One archive, start to finish: fingerprint check -> claim -> build ->
/// verified -> switch -> switched (or the resume shortcut of each state).
/// `Err` is reserved for failures that are not about this archive.
fn process_entry(
    effects: &dyn Effects,
    state: &BTreeMap<String, Progress>,
    entry: &Entry,
    index: usize,
    total: usize,
    pc: &str,
) -> Result<Outcome> {
    let label = format!(
        "Migration {}/{}: {} {}",
        index + 1,
        total,
        entry.original_name,
        match entry.action {
            Action::Relocate | Action::RelocateMinimal => "relocate",
            _ => "reencode",
        }
    );
    if entry.action == Action::RelocateMinimal
        && crate::backup::is_backup_archive_name(&entry.original_name)
    {
        let reason = format!("{label}: PC folder backup archives require ordinary migration");
        effects.say(&reason);
        return Ok(Outcome::Unknown(reason));
    }
    match state.get(&entry.archive_id) {
        Some(Progress::Switched(_)) => {
            effects.say(&format!("{label} already switched"));
            return Ok(Outcome::AlreadySwitched);
        }
        Some(Progress::Lost(r)) if unconfirmed_loss(&r.losses) => {
            effects.say(&format!("{label} prior loss unconfirmed; create a fresh plan"));
            return Ok(Outcome::Unknown(format!(
                "{} (prior loss unconfirmed; create a fresh plan)", entry.original_name
            )));
        }
        Some(Progress::Lost(_)) => {
            effects.say(&format!("{label} lost (recorded earlier)"));
            return Ok(Outcome::Lost);
        }
        Some(Progress::Verified(v)) => {
            let (Some(id), Some(location)) = (v.new_archive_id.clone(), v.new_manifest.clone())
            else {
                bail!(
                    "verified record without replacement for {}",
                    entry.archive_id
                );
            };
            effects.say(&format!("{label} re-verify {id}"));
            match effects.reverify(entry, &id, &location) {
                Ok(()) => {
                    let replacement = Replacement {
                        new_archive_id: id,
                        new_manifest: location,
                    };
                    return match switch(effects, entry, &replacement, &v.attempt_id, pc) {
                        Ok(()) => Ok(Outcome::SwitchedNow),
                        Err(e) => unknown(effects, entry, &v.attempt_id, pc, e),
                    };
                }
                Err(e) => {
                    effects.say(&format!(
                        "{label} recorded replacement failed re-verification ({e:#}); rebuilding"
                    ));
                }
            }
        }
        Some(Progress::Claimed(c))
            if c.pc_id != pc
                && !effects.take_over()
                && effects.now().saturating_sub(c.ts_unix) < CLAIM_LEASE_SECONDS =>
        {
            effects.say(&format!("{label} claimed by {}; skipped", c.pc_id));
            return Ok(Outcome::ClaimedElsewhere);
        }
        Some(Progress::Claimed(c)) => {
            // Stale or our own interrupted attempt: its partial copy is an orphan.
            if let Some(id) = &c.new_archive_id {
                let attempt = effects.new_id()?;
                let mut r = record(
                    effects,
                    &entry.archive_id,
                    RecordState::Orphan,
                    &attempt,
                    pc,
                );
                r.new_archive_id = Some(id.clone());
                r.detail = Some(format!(
                    "interrupted attempt {} by {}",
                    c.attempt_id, c.pc_id
                ));
                effects.append(&r)?;
            }
        }
        Some(Progress::Unknown(_)) | None => {}
    }

    // Fresh attempt.
    match effects.source_fingerprint(entry) {
        Ok(fp) if fp == entry.fingerprint => {}
        Ok(_) => {
            let e = anyhow!("source manifest changed since planning; create a new plan");
            return unknown(effects, entry, "", pc, e);
        }
        Err(e) => {
            return unknown(
                effects,
                entry,
                "",
                pc,
                e.context("source manifest unreadable"),
            );
        }
    }
    let attempt = effects.new_id()?;
    let new_archive_id = effects.new_archive_id()?;
    let mut claim = record(
        effects,
        &entry.archive_id,
        RecordState::Claimed,
        &attempt,
        pc,
    );
    claim.new_archive_id = Some(new_archive_id.clone());
    effects.append(&claim)?;
    effects.say(&format!("{label} -> {new_archive_id}"));
    let replacement = match effects.build(entry, &new_archive_id) {
        Ok(r) => r,
        Err(e) => {
            if let Some(Unrecoverable(losses)) = e.downcast_ref::<Unrecoverable>() {
                if unconfirmed_loss(losses) {
                    return unknown(effects, entry, &attempt, pc,
                        e.context("unconfirmed source loss; create a fresh plan"));
                }
                let mut r = record(effects, &entry.archive_id, RecordState::Lost, &attempt, pc);
                r.losses = losses.clone();
                r.new_archive_id = Some(new_archive_id.clone());
                r.detail = Some(format!("{e:#}"));
                effects.append(&r)?;
                effects.say(&format!("{label} lost: {e}"));
                return Ok(Outcome::Lost);
            }
            return unknown(effects, entry, &attempt, pc, e);
        }
    };
    let mut verified = record(
        effects,
        &entry.archive_id,
        RecordState::Verified,
        &attempt,
        pc,
    );
    verified.new_archive_id = Some(replacement.new_archive_id.clone());
    verified.new_manifest = Some(replacement.new_manifest.clone());
    effects.append(&verified)?;
    match switch(effects, entry, &replacement, &attempt, pc) {
        Ok(()) => Ok(Outcome::SwitchedNow),
        Err(e) => unknown(effects, entry, &attempt, pc, e),
    }
}

/// Makes `replacement` visible via [`Effects::switch`], then appends the
/// `Switched` record and prints the switch line.
fn switch(
    effects: &dyn Effects,
    entry: &Entry,
    replacement: &Replacement,
    attempt: &str,
    pc: &str,
) -> Result<()> {
    effects.switch(entry, replacement)?;
    let mut r = record(
        effects,
        &entry.archive_id,
        RecordState::Switched,
        attempt,
        pc,
    );
    r.new_archive_id = Some(replacement.new_archive_id.clone());
    r.new_manifest = Some(replacement.new_manifest.clone());
    r.detail = Some(format!(
        "replaces {}; the original is kept",
        entry.archive_id
    ));
    effects.append(&r)?;
    effects.say(&format!(
        "switched {} -> {}",
        entry.archive_id, replacement.new_archive_id
    ));
    Ok(())
}

/// Records `error` as this entry's provider problem. Only the append of the
/// Unknown record itself can fail the run.
fn unknown(
    effects: &dyn Effects,
    entry: &Entry,
    attempt: &str,
    pc: &str,
    error: anyhow::Error,
) -> Result<Outcome> {
    let attempt = if attempt.is_empty() {
        effects.new_id()?
    } else {
        attempt.to_string()
    };
    let mut r = record(
        effects,
        &entry.archive_id,
        RecordState::Unknown,
        &attempt,
        pc,
    );
    use crate::storage::error::{FailureCode, FailureDiagnostic, FailureOutcome, FailurePhase};
    let storage_error = error.chain().find_map(|cause| cause.downcast_ref::<StorageError>());
    let diagnostic = storage_error.and_then(StorageError::diagnostic).cloned().unwrap_or_else(|| {
        let outcome = match storage_error.map(StorageError::kind) {
            Some(StorageErrorKind::RateLimited) => FailureOutcome::NotPerformed,
            // This boundary cannot prove other errors preceded mutation.
            _ => FailureOutcome::Unknown,
        };
        let mut d = FailureDiagnostic::classify(format!("{error:#}").as_bytes(), FailurePhase::Migration, outcome, None);
        if matches!(storage_error.map(StorageError::kind), Some(StorageErrorKind::Cancelled)) {
            d.code = FailureCode::Interrupted;
        }
        d
    });
    // Existing optional detail field keeps old journal readers compatible.
    // Store only enums/numbers, never the raw error chain or provider stderr.
    effects.note_failure(&diagnostic);
    r.detail = Some(format!("rpool_failure={diagnostic}"));
    effects.append(&r)?;
    effects.say(&format!(
        "migration_entry_unknown={} error={diagnostic}",
        entry.archive_id
    ));
    Ok(Outcome::Unknown(entry.original_name.clone()))
}

// ---------------------------------------------------------------------------
// Real side effects.

/// Production [`Effects`] for archives over rclone and the cloud journal.
struct LiveEffects<'a> {
    runtime_target: &'a PoolDefinition,
    /// rclone executable.
    rclone: &'a str,
    /// The migration's cloud journal.
    journal: &'a Journal,
    /// The frozen migration plan (source and target policy).
    plan: &'a Plan,
    /// Local work directory (`<config>/migrations/<id>`).
    work_root: PathBuf,
    /// Stop cleanly between entries when this file exists.
    stop_file: Option<PathBuf>,
    /// Take over other PCs' unexpired claims.
    take_over: bool,
    /// Serializes switches: the inventory read-modify-write and the local
    /// replacement log. Cheap next to a build, and it does not rely on the
    /// inventory file lock excluding threads of the same process.
    switch_lock: Mutex<()>,
    first_failure: Mutex<Option<FailureDiagnostic>>,
    /// Live controls: shard transfers of an archive starting now.
    live: Option<&'a LiveControl>,
}

impl LiveEffects<'_> {
    /// Loads and validates the entry's current source manifest.
    fn load_source(&self, entry: &Entry) -> Result<Manifest> {
        let manifest = crate::manifest::load_manifest(self.rclone, &entry.source)?;
        crate::manifest::validate_manifest(&manifest)?;
        Ok(manifest)
    }
}

impl Effects for LiveEffects<'_> {
    fn note_failure(&self, diagnostic: &FailureDiagnostic) {
        if diagnostic.code == crate::storage::error::FailureCode::Interrupted { return; }
        let mut first = self.first_failure.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if first.as_ref().is_none_or(|old| diagnostic.ts_unix < old.ts_unix) {
            *first = Some(diagnostic.clone());
        }
    }
    fn append(&self, record: &Record) -> Result<()> {
        self.journal.append(record)
    }
    fn source_fingerprint(&self, entry: &Entry) -> Result<String> {
        crate::manifest::manifest_fingerprint(&self.load_source(entry)?)
    }
    fn build(&self, entry: &Entry, new_archive_id: &str) -> Result<Replacement> {
        let manifest = self.load_source(entry)?;
        if entry.action == Action::RelocateMinimal
            && crate::backup::is_backup_archive_name(&manifest.original_name)
        {
            bail!("PC folder backup archives require ordinary migration (without --minimal-transfer)");
        }
        let prepared=super::exact::prepare(self.rclone,entry,&manifest,&self.plan.target)?;
        let entry=&prepared;
        if crate::manifest::manifest_fingerprint(&manifest)? != entry.fingerprint {
            bail!("source manifest changed since planning");
        }

        let work = self.work_root.join(new_archive_id);
        fs::create_dir_all(&work)?;
        crate::utils::save_json_atomic(&work.join("derived-execution-contract.json"),entry)?;
        let admission=super::storage_preview::admit_entry(self.rclone,&self.plan.target,entry,new_archive_id,&work)?;
        super::discard::record_creation(self.rclone,self.journal,entry,&manifest, &self.plan.target,new_archive_id);
        // Shard transfers are fixed for this archive when it starts.
        let target = LiveControl::target_for_next_archive(self.live, self.runtime_target);
        if self.live.is_some() {
            println!(
                "  shard transfers: {} ({})",
                target.workers, entry.original_name
            );
        }
        let (produced, locations) = match entry.action {
            Action::Relocate | Action::RelocateMinimal => {
                let relocate = |rclone, source: &Manifest, target: &PoolDefinition, moves: &BTreeMap<u32,String>, id: &str, work: &Path| {
                    if entry.action == Action::RelocateMinimal { let create=entry.exact.as_ref().context("missing exact spec")?.objects.iter().filter(|o|!o.keep_ref).map(|o|o.index).collect(); super::relocate::relocate_minimal(rclone,source,target,moves,id,work,&create) }
                    else {super::relocate::relocate(rclone,source,target,moves,id,work)}
                };
                let r = relocate(
                    self.rclone,
                    &manifest,
                    &target,
                    &entry.moves,
                    new_archive_id,
                    &work,
                )?;
                // Tagged with the archive: several archives run at once.
                println!(
                    "  relocated: downloaded {}, uploaded {} ({})",
                    crate::presentation::format_bytes(r.downloaded_bytes),
                    crate::presentation::format_bytes(r.uploaded_bytes),
                    entry.original_name
                );
                (r.manifest, r.manifest_locations)
            }
            Action::Reencode | Action::ReapplyPlacement => crate::pool::reencode_manifest_frozen(
                self.rclone,
                &entry.source,
                &manifest,
                &target,
                &work,
                new_archive_id,
                Some(&super::full_copy::upload_plan(entry,&target,new_archive_id)?),
            )?,
            other => bail!("entry {} is not movable ({other:?})", entry.archive_id),
        };
        super::full_copy::verify_output(entry,&produced)?;
        if produced.archive_id != new_archive_id || produced.original_size != entry.size {
            bail!("replacement identity/size mismatch");
        }
        let new_manifest = locations
            .into_iter()
            .next()
            .context("replacement has no manifest replica")?;
        admission.written()?;
        // Best effort: the local copy is only a cache; failure is harmless.
        let _ = fs::remove_dir_all(&work);
        Ok(Replacement {
            new_archive_id: new_archive_id.to_string(),
            new_manifest,
        })
    }
    fn reverify(&self, entry: &Entry, new_archive_id: &str, new_manifest: &str) -> Result<()> {
        let manifest = crate::manifest::load_manifest(self.rclone, new_manifest)?;
        crate::manifest::validate_manifest(&manifest)?;
        if manifest.archive_id != new_archive_id || manifest.original_size != entry.size {
            bail!("replacement manifest identity/size mismatch");
        }
        crate::commands::verify(self.rclone,new_manifest,true,1)?;
        Ok(())
    }
    fn switch(&self, entry: &Entry, replacement: &Replacement) -> Result<()> {
        let _serialized = self
            .switch_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::inventory::add_manifest(self.rclone, &replacement.new_manifest)?;
        note_replacement(&self.plan.migration_id, entry, replacement)
    }
    fn take_over(&self) -> bool {
        self.take_over
    }
    fn stop_requested(&self) -> bool {
        self.stop_file.as_deref().is_some_and(Path::exists)
    }
}

/// Appends `old -> new` to the local replacement log
/// (`<config>/migrations/replacements.jsonl`) so the user and the GUI can see
/// which archive supersedes which. The old archive stays indexed and readable.
fn note_replacement(migration_id: &str, entry: &Entry, replacement: &Replacement) -> Result<()> {
    let dir = crate::config::app_config_dir()?.join("migrations");
    fs::create_dir_all(&dir)?;
    let line = serde_json::to_string(&serde_json::json!({
        "migration_id": migration_id,
        "old_archive_id": entry.archive_id,
        "old_manifest": entry.source,
        "new_archive_id": replacement.new_archive_id,
        "new_manifest": replacement.new_manifest,
        "original_name": entry.original_name,
        "ts_unix": crate::utils::now_unix(),
    }))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("replacements.jsonl"))?;
    writeln!(file, "{line}")?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
#[path = "execute_tests.rs"]
mod tests;

#[cfg(test)]
pub(crate) mod tests_support {
    use super::super::model::{Action, Counts, Entry, Plan, Record, RecordState};

    pub(crate) fn entry(id: &str, action: Action, size: u64) -> Entry {
        Entry {
            archive_id: id.into(),
            original_name: format!("{id}.bin"),
            size,
            source: format!("r:{id}/manifest.json"),
            fingerprint: format!("fp-{id}"),
            action,
            download_bytes: 0,
            upload_bytes: 0,
            losses: vec![],
            detail: None,
            moves: Default::default(),
            exact: None,
        }
    }

    pub(crate) fn plan(entries: Vec<Entry>) -> Plan {
        Plan {
            version: 1,
            migration_id: "mig".into(),
            pool: "p".into(),
            created_unix: 100,
            created_by: "pc1".into(),
            target: crate::models::PoolDefinition::default(),
            reapply_placement: false,
            minimal_ack: None,
            storage_preview: None,
            entries,
            counts: Counts::default(),
            download_bytes: 0,
            upload_bytes: 0,
            new_storage_bytes: 0,
            estimated_seconds: None,
            download_mib_s: None,
            upload_mib_s: None,
            quota_ok: None,
            notes: vec![],
        }
    }

    pub(crate) fn rec(entry: &str, state: RecordState, ts: u64, pc: &str) -> Record {
        Record {
            entry: entry.into(),
            state,
            attempt_id: format!("att-{entry}-{ts}"),
            pc_id: pc.into(),
            ts_unix: ts,
            new_archive_id: matches!(
                state,
                RecordState::Verified | RecordState::Switched | RecordState::Claimed
            )
            .then(|| format!("new-{entry}-{ts}")),
            new_manifest: matches!(state, RecordState::Verified | RecordState::Switched)
                .then(|| format!("t:new-{entry}-{ts}/manifest.json")),
            losses: vec![],
            detail: None,
        }
    }
}

/// Whether legacy loss evidence only says a source remote was unavailable.
/// Shared by run/status/adoption/GUI so access failures never authorize loss.
/// Immutable records remain readable; affected migrations need a fresh plan.
pub(crate) fn unconfirmed_loss(losses: &[GroupLoss]) -> bool {
    losses.iter().flat_map(|g| &g.missing).any(|m| {
        m.reason == super::model::MissingReason::RemoteRemoved
    })
}
