//! Planner (work package A): classify every archive of a pool against its
//! saved policy, estimate bytes and time, and list unrecoverable archives.
use super::classify::{reencode_reason, shards_to_move};
use super::enumerate::{
    enumerate, parse_lsjson, Cloud, CopyFeatures, Found, Loaded, RemoteListing,
};
use super::estimate::{reencode_transfer, relocate_transfer, Transfer};
use super::model::{Action, Counts, Entry, Plan};
use super::probe::{assess, full_states, quick_states, ShardState};
use crate::prelude::*;
use crate::storage::admin::{BackendAdmin, RcloneAdmin, RemoteCatalog};
use crate::storage::rclone::RcloneContext;
use crate::storage::reader::StorageReader;
use crate::storage::traits::OperationContext;

#[derive(Debug, Clone, Default)]
/// Planner settings from `pool migrate plan` (CLI) and the GUI migration
/// screen; consumed by [`plan_listed`].
pub(crate) struct PlanOptions {
    /// Hash every shard of affected archives instead of listing sizes.
    pub probe_full: bool,
    pub minimal_transfer: bool,
    pub all_pcs_upgraded: bool,
    pub all_pcs_stopped: bool,
    /// Assumed aggregate download rate in MiB/s for the time estimate; `None`
    /// leaves the estimate open. Must be finite and positive.
    pub download_mib_s: Option<f64>,
    /// Assumed aggregate upload rate in MiB/s; same rules as `download_mib_s`.
    pub upload_mib_s: Option<f64>,
    /// Parallel archive workers; 0 uses the target pool's `workers` (min 1).
    pub workers: usize,
    /// Leave the pool's drive out (archives only). The drive is planned by
    /// default when the pool has one.
    pub skip_drive: bool,
    /// Also move shards of otherwise unaffected archives to repair account
    /// limits or sufficiently large free-ratio gaps (see `rebalance`).
    pub rebalance: bool,
    /// Restore and re-upload every nonempty selected archive with the target
    /// pool's current placement, even when coding and shard size are unchanged.
    /// Unlike `rebalance`, this runs the same placement path as a new upload.
    pub reapply_placement: bool,
    /// Shared rebalance state, set by the planner when `rebalance` is on.
    pub(crate) rebalancer: Option<Arc<super::rebalance::Rebalancer>>,
}

/// Builds a plan for `pool` (the saved pool is the target policy) with the
/// drive part (unless `options.skip_drive`): the drive's files read from the
/// cloud, classified against the same listings. Read-only: nothing is
/// written anywhere. Blocking; may take a while.
pub(crate) fn plan_with_drive(
    rclone: &str,
    pool: &str,
    options: &PlanOptions,
) -> Result<(Plan, Option<super::drive_model::DrivePlan>)> {
    if options.minimal_transfer && (!options.all_pcs_upgraded || !options.all_pcs_stopped || options.reapply_placement) { bail!("minimal transfer requires all PCs upgraded and stopped; incompatible with reapply placement"); }
    if options.rebalance && options.reapply_placement {
        bail!("choose either rebalance or reapply placement, not both");
    }
    let store = crate::pool::load_pool_store()?;
    let mut target = store
        .pools
        .get(pool)
        .cloned()
        .ok_or_else(|| anyhow!("pool not found: {pool}"))?;
    crate::pool::validate_pool(&target)?;
    target.remotes = crate::remote_root::apply_remote_roots(target.remotes)?;
    let inventory = crate::inventory::load_inventory()?;
    let mut phases = Phases::start();
    let cloud = RcloneCloud::new(rclone, target.placement == Placement::Resilient);
    Phases::reading("earlier migration journals");
    let (replaced, mut note) = replaced_archives(rclone, pool);
    if options.reapply_placement {
        note.push("Reapply placement: every nonempty selected file is restored and fully re-uploaded using the saved pool placement. This requires temporary local disk and additional cloud space until the verified originals are retired; it does not merely move changed shards.".into());
    }
    phases.lap("earlier migrations");
    let mut options = options.clone();
    if options.rebalance {
        Phases::reading("account quotas");
        let quotas = cloud
            .quotas(&target)
            .context("rebalance needs the quota of every pool account")?;
        let rebalancer =
            super::rebalance::Rebalancer::new(&target, &quotas, &|r| cloud.failure_domain(r))
                .map(super::rebalance::Rebalancer::with_peak_gate)
                .context("rebalance needs the quota of every pool account")?;
        options.rebalancer = Some(Arc::new(rebalancer));
        phases.lap("account quotas");
        note.push(format!("Rebalance: shards of unaffected archives may move to satisfy the {} placement or an explicit account shard limit, then to spread each coding group's data shards evenly over the accounts (reads fetch data shards first). Additional free-ratio moves require a destination more than {:.0} percentage points freer and a whole-shard move that does not reverse the ratio gap. The old account's space is free only after the originals are retired.", target.placement.cli_value(), super::rebalance::MIN_GAP * 100.0));
    }
    let options = &options;
    let (mut plan, mut listed) = plan_listed(&cloud, pool, target, &inventory, options, &replaced)?;
    plan.notes.append(&mut note);
    let drive = if options.skip_drive {
        None
    } else {
        let source = super::drive_source::CloudDrive::new(rclone, pool, &plan.target);
        super::drive_plan::plan_drive(&cloud, &source, &mut plan, &mut listed, options)?
    };
    // A drive-only minimal plan must also carry an unknown enum in the main
    // plan, because historical drive loaders silently skipped unknown actions.
    if options.minimal_transfer && drive.as_ref().is_some_and(|d|d.entries.iter().any(|e|e.action==Action::RelocateMinimal)) && !plan.entries.iter().any(|e|e.action==Action::RelocateMinimal) {
        plan.entries.push(Entry{archive_id:"capability-minimal-transfer".into(),original_name:"immutable-object capability".into(),size:0,source:"capability:immutable-borrowed-objects-v1".into(),fingerprint:String::new(),action:Action::ImmutableObjectCapability,download_bytes:0,upload_bytes:0,losses:Vec::new(),detail:Some("execution capability sentinel, no data".into()),moves:BTreeMap::new(),exact:None});
    }
    if let Some(rebalancer) = &options.rebalancer {
        plan.notes.extend(rebalancer.summary());
    }
    let mut combined=plan.entries.clone();
    if let Some(d)=&drive { combined.extend(d.entries.iter().map(super::drive_run::as_entry)); }
    let mut preview=super::storage_preview::preview(&cloud.quotas(&plan.target).unwrap_or_default(),combined);
    if let Some(previous)=&plan.storage_preview {preview.blocked_reasons.extend(previous.blocked_reasons.iter().filter(|r|r.starts_with("incomplete-drive:")).cloned());}
    preview.admitted &= preview.blocked_reasons.is_empty();
    plan.quota_ok=Some(preview.admitted);
    plan.storage_preview=Some(preview);
    Ok((plan, drive))
}

/// Prints how long each planning phase took, to stderr (the GUI log; `--json`
/// output on stdout stays clean), so a slow plan shows where its time goes.
pub(super) struct Phases(std::time::Instant);
impl Phases {
    /// Starts timing the first phase.
    pub(super) fn start() -> Self {
        Self(std::time::Instant::now())
    }
    /// A phase without a fixed record total is indeterminate, not a percent.
    pub(super) fn reading(phase: &str) {
        eprintln!("[plan] reading {phase}...");
    }
    /// Reports the phase that just ended and starts the next one.
    pub(super) fn lap(&mut self, phase: &str) {
        eprintln!("[plan] {phase}: {:.1} s", self.0.elapsed().as_secs_f64());
        self.0 = std::time::Instant::now();
    }
}

/// Originals that an earlier migration of this pool already replaced
/// (`Switched` in its cloud journal). Their replacement is what the drive and
/// inventory use, so they are neither moved again nor reported as lost.
/// Read-only; an unreadable journal only adds a note.
fn replaced_archives(rclone: &str, pool: &str) -> (BTreeSet<String>, Vec<String>) {
    let mut replaced = BTreeSet::new();
    let mut notes = Vec::new();
    let ids = match super::journal::discover(rclone, pool) {
        Ok(ids) => ids,
        Err(e) => {
            notes.push(format!("earlier migrations could not be read ({e:#}); already replaced originals may be planned again"));
            return (replaced, notes);
        }
    };
    for id in ids {
        let records = super::journal::Journal::open(rclone, pool, &id).and_then(|j| j.records());
        match records {
            Ok(records) => {
                for (archive, state) in super::execute::progress(&records) {
                    // Drive records are keyed by file, not by archive.
                    if super::drive_model::is_drive_key(&archive) {
                        continue;
                    }
                    if matches!(state, super::execute::Progress::Switched(_)) {
                        replaced.insert(archive);
                    }
                }
            }
            Err(e) => notes.push(format!("migration {id} could not be read ({e:#})")),
        }
    }
    (replaced, notes)
}

/// Production cloud access: rclone listings, metadata reads, scans and quota
/// queries only.
pub(super) struct RcloneCloud {
    /// rclone context for listings and remote calls.
    context: RcloneContext,
    /// Reads manifests and shard metadata.
    reader: StorageReader,
    /// Quota and backend feature queries.
    admin: RcloneAdmin,
    /// Configured rclone remotes, loaded only for resilient placement; `None`
    /// when not needed or unavailable.
    catalog: Option<RemoteCatalog>,
    /// Copy features per rclone remote name, queried once per plan.
    features: Mutex<BTreeMap<String, Arc<std::sync::OnceLock<Option<CopyFeatures>>>>>,
    /// Account quotas of the last target asked (`None` inside: unavailable),
    /// so one plan queries every account's `about` once, not per phase.
    capacity: Mutex<Option<(Vec<String>, Option<crate::mount::capacity::CapacityStatus>)>>,
}

impl RcloneCloud {
    /// Builds the production cloud from the rclone binary path; `need_catalog`
    /// loads the remote catalog (resilient placement). Used by `plan` and
    /// `drive_adopt_live`.
    pub(super) fn new(rclone: &str, need_catalog: bool) -> Self {
        let admin = RcloneAdmin::inherited(rclone);
        let catalog = need_catalog.then(|| admin.catalog().ok()).flatten();
        Self {
            context: RcloneContext::inherited(rclone),
            reader: StorageReader::rclone(rclone),
            admin,
            catalog,
            features: Mutex::new(BTreeMap::new()),
            capacity: Mutex::new(None),
        }
    }
    /// Quotas of `target`'s accounts, queried once per plan and target.
    fn capacity(&self, target: &PoolDefinition) -> Option<crate::mount::capacity::CapacityStatus> {
        let Ok(mut cached) = self.capacity.lock() else {
            return crate::mount::capacity::CapacityStatus::inspect(&self.admin, target).ok();
        };
        if let Some((remotes, status)) = cached.as_ref() {
            if *remotes == target.remotes {
                return status.clone();
            }
        }
        let status = crate::mount::capacity::CapacityStatus::inspect(&self.admin, target).ok();
        *cached = Some((target.remotes.clone(), status.clone()));
        status
    }
}

impl Cloud for RcloneCloud {
    fn configured(&self) -> Option<BTreeSet<String>> {
        let names = self.admin.discover().ok()?;
        Some(
            names
                .into_iter()
                .map(|n| n.trim_end_matches(':').to_owned())
                .collect(),
        )
    }
    fn list(&self, remote: &str) -> RemoteListing {
        match self
            .context
            .list_recursive(&OperationContext::none(), remote)
        {
            Ok(bytes) => match parse_lsjson(&bytes) {
                Ok(files) => RemoteListing::Listed(files),
                Err(error) => RemoteListing::Failed(format!("{error:#}")),
            },
            Err(error) if error.kind() == crate::storage::error::StorageErrorKind::NotFound => {
                RemoteListing::Listed(BTreeMap::new())
            }
            Err(error) => RemoteListing::Failed(error.to_string()),
        }
    }
    fn read(&self, address: &str) -> Result<Vec<u8>> {
        crate::manifest::load_manifest_bytes_with_storage(&self.reader, address)
    }
    fn probe_full(&self, manifest: &Manifest, workers: usize) -> Result<Vec<(Shard, Probe)>> {
        crate::maintenance::scan_manifest_with_storage(&self.reader, manifest, true, workers)
            .map(|(_, probes)| probes)
    }
    fn failure_domain(&self, remote: &str) -> Option<String> {
        let binding = self.catalog.as_ref()?.capacity(remote).ok()?;
        binding.failure_domain.map(|d| d.as_str().to_owned())
    }
    fn quota_ok(&self, target: &PoolDefinition, specs: &[Vec<PhysicalSpec>]) -> Option<bool> {
        super::estimate::quota_ok(|| self.capacity(target), target, specs)
    }
    fn quotas(
        &self,
        target: &PoolDefinition,
    ) -> Option<Vec<crate::storage::admin::budget::TargetBudget>> {
        let status = self.capacity(target)?;
        status.excluded.is_empty().then_some(status.targets)
    }
    /// `rclone backend features` of the crypt remote (Copy) and of its base
    /// (Hashes). Errors (including non-crypt remotes) mean unknown.
    fn copy_features(&self, remote: &str) -> Option<CopyFeatures> {
        let name = remote_name(remote).to_owned();
        // A lookup followed by an unlocked fetch let concurrent drive entries
        // all miss and repeat config/features calls for the same remote. Keep
        // one in-flight result per plan/remote, without locking other accounts.
        let slot = self.features.lock().ok()?
            .entry(name.clone()).or_default().clone();
        *slot.get_or_init(|| {
            self.context
                .crypt_copy_capabilities(&OperationContext::none(), &format!("{name}:"))
                .ok()
                .map(|c| CopyFeatures {
                    server_side_copy: c.server_side_copy,
                    ciphertext_hash: !c.hashes.is_empty(),
                })
        })
    }
}

/// rclone remote name of `name:path` (the part before the first `:`).
fn remote_name(remote: &str) -> &str {
    remote.split_once(':').map_or(remote, |(name, _)| name)
}

/// One listing per remote, in parallel; unconfigured remotes are not called.
pub(super) fn list_all(
    cloud: &dyn Cloud,
    remotes: &BTreeSet<String>,
    configured: Option<&BTreeSet<String>>,
) -> BTreeMap<String, RemoteListing> {
    remotes
        .par_iter()
        .map(|remote| {
            let listing = match configured {
                Some(names) if !names.contains(remote_name(remote)) => RemoteListing::NotConfigured,
                _ => cloud.list(remote),
            };
            (remote.clone(), listing)
        })
        .collect()
}

/// PC label for `Plan::created_by`: `RPOOL_PC_NAME`, `COMPUTERNAME`,
/// `HOSTNAME`, then the `hostname` command, else `unknown-pc`.
fn pc_name() -> String {
    for key in ["RPOOL_PC_NAME", "COMPUTERNAME", "HOSTNAME"] {
        if let Ok(value) = std::env::var(key) {
            if !value.trim().is_empty() {
                return value.trim().to_owned();
            }
        }
    }
    std::process::Command::new("hostname")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown-pc".into())
}

/// 32 hex characters from 16 random bytes; the new plan's `migration_id`.
fn random_hex32() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("random identifier: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// First probe error among `states`, used as the Unknown reason.
fn first_unknown(states: &[ShardState]) -> Option<&str> {
    states.iter().find_map(|s| match s {
        ShardState::Unknown(e) => Some(e.as_str()),
        _ => None,
    })
}

/// One unit classified and probed, before any rebalance decision. Building it
/// never touches the shared rebalance budgets, so units can be prepared in any
/// order (or in parallel) and then decided as one staged batch.
pub(super) struct Prepared {
    base: Action,
    action: Action,
    moving: BTreeSet<u32>,
    notes: Vec<String>,
    states: Vec<ShardState>,
    availability: super::probe::Availability,
}

/// Classification, probe and availability of one unit (no rebalance).
pub(super) fn prepare_entry(
    cloud: &dyn Cloud,
    manifest: &Manifest,
    target: &PoolDefinition,
    target_set: &BTreeSet<String>,
    listings: &BTreeMap<String, RemoteListing>,
    options: &PlanOptions,
    workers: usize,
) -> Prepared {
    let mut reencode = reencode_reason(manifest, target);
    if options.reapply_placement && manifest.original_size > 0 {
        let reason = "reapply current placement by full restore and re-upload";
        reencode = Some(reencode.map_or_else(
            || reason.to_owned(),
            |existing| format!("{existing}, {reason}"),
        ));
    }
    let (moving, move_reasons) =
        shards_to_move(manifest, target, target_set, &|r| cloud.failure_domain(r));
    let base = if reencode.is_some() {
        if options.reapply_placement {
            Action::ReapplyPlacement
        } else {
            Action::Reencode
        }
    } else if !moving.is_empty() {
        Action::Relocate
    } else {
        Action::Unaffected
    };
    let mut notes: Vec<String> = reencode.into_iter().chain(move_reasons).collect();
    let mut states = quick_states(manifest, listings, target_set);
    if options.probe_full && base != Action::Unaffected {
        match cloud.probe_full(manifest, workers) {
            Ok(probes) => states = full_states(manifest, &probes, target_set),
            Err(error) => notes.push(format!("full probe failed, sizes only: {error:#}")),
        }
    }
    let availability = assess(manifest, &states);
    let action = if availability.lost {
        Action::Lost
    } else if availability.undetermined {
        Action::Unknown
    } else {
        base
    };
    Prepared { base, action, moving, notes, states, availability }
}

/// Rebalance only what is otherwise kept or relocated (a re-encode gets a
/// fresh placement anyway; lost or unchecked archives are not touched).
fn rebalance_eligible(prepared: &Prepared, manifest: &Manifest) -> bool {
    matches!(prepared.action, Action::Unaffected | Action::Relocate) && manifest.original_size > 0
}

/// Adopts a nonempty rebalance decision; returns the unit's move map.
fn apply_rebalance(
    prepared: &mut Prepared,
    planned: BTreeMap<u32, String>,
    reasons: Vec<String>,
) -> BTreeMap<u32, String> {
    if planned.is_empty() {
        // A deferred optional-only unit stays in place, but the reason still
        // belongs in the preview. It is not a failed copy or a planned move.
        prepared.notes.extend(reasons.into_iter().filter(|s| s.starts_with("rebalance deferred:")));
        return BTreeMap::new();
    }
    prepared.moving.extend(planned.keys().copied());
    prepared.notes.extend(reasons);
    prepared.base = Action::Relocate;
    prepared.action = Action::Relocate;
    planned
}

/// Rebalance decisions for prepared units as one staged batch (see
/// `Rebalancer::plan_batch`): all mandatory departures first, then optional
/// moves, preferring units that are written anyway. Results in input order.
pub(super) fn rebalance_prepared(
    rebalancer: &super::rebalance::Rebalancer,
    manifests: &[&Manifest],
    prepared: &mut [Prepared],
    full_copy: bool,
) -> Vec<BTreeMap<u32, String>> {
    let mut moves = vec![BTreeMap::new(); prepared.len()];
    let eligible: Vec<usize> = (0..prepared.len())
        .filter(|&k| rebalance_eligible(&prepared[k], manifests[k]))
        .collect();
    let planned = {
        let units: Vec<super::rebalance::BatchUnit<'_>> = eligible
            .iter()
            .map(|&k| super::rebalance::BatchUnit {
                manifest: manifests[k],
                forced: &prepared[k].moving,
                relocating: prepared[k].base == Action::Relocate,
            })
            .collect();
        rebalancer.plan_batch(&units, full_copy)
    };
    for (k, (planned, reasons)) in eligible.into_iter().zip(planned) {
        moves[k] = apply_rebalance(&mut prepared[k], planned, reasons);
    }
    moves
}

/// Estimate, frozen execution contract and entry of a prepared unit.
pub(super) fn finish_entry(
    cloud: &dyn Cloud,
    loaded: &Loaded,
    target: &PoolDefinition,
    options: &PlanOptions,
    prepared: Prepared,
    mut moves: BTreeMap<u32, String>,
) -> Result<(Entry, Transfer)> {
    let manifest = &loaded.manifest;
    let Prepared { base, mut action, moving, mut notes, states, availability } = prepared;
    if options.minimal_transfer && matches!(action, Action::Reencode | Action::ReapplyPlacement) { action = Action::Unknown; notes.push("Blocked: layout differs; minimal-transfer never silently re-encodes".into()); }
    let planned = match (action, base) {
        (Action::Lost, _) | (_, Action::Unaffected) => Ok(Transfer::default()),
        (_, Action::Relocate) => {
            relocate_transfer(manifest, &states, &moving, &|r| cloud.copy_features(r))
        }
        (_, _) => reencode_transfer(manifest, target),
    };
    let mut transfer = match planned {
        Ok(transfer) => transfer,
        Err(error) => {
            notes.push(format!("estimate unavailable: {error:#}"));
            Transfer::default()
        }
    };
    let degraded = availability.losses.len();
    let losses = match action {
        Action::Unaffected => {
            if degraded > 0 {
                notes.push(format!(
                    "{degraded} group(s) degraded on pool remotes; run a scrub and repair"
                ));
            }
            Vec::new()
        }
        _ => availability.losses,
    };
    match action {
        Action::Unknown => notes.insert(
            0,
            format!(
                "could not be checked (planned: {base:?}); provider error: {}",
                first_unknown(&states).unwrap_or("unknown")
            ),
        ),
        Action::Lost => notes.insert(0, "some group has fewer than K readable shards".into()),
        _ => {}
    }
    if options.minimal_transfer && action == Action::Relocate {
        if crate::backup::is_backup_archive_name(&manifest.original_name) {
            action = Action::Unknown;
            notes.push("Blocked: PC folder backup archives require ordinary migration (without --minimal-transfer)".into());
        } else {
            action = Action::RelocateMinimal;
        }
    }
    let exact = if matches!(action, Action::RelocateMinimal | Action::Relocate) {
        let domain_freeze=if target.placement==Placement::Resilient {cloud.quotas(target).context("Resilient frozen layout quota bindings unavailable").and_then(|q|super::exact::freeze_resilient_destinations(manifest,target,&mut moves,&q))}else{Ok(())};
        match domain_freeze.and_then(|_|super::exact::freeze_loaded(loaded,target,&mut moves,options.minimal_transfer,&states.iter().enumerate().filter(|(_,s)|!s.is_ok()).map(|(i,_)|manifest.shards[i].index).collect())) {
            Ok(mut spec) => {
                if let Some(q)=cloud.quotas(target) { spec.bindings=q.into_iter().map(|q|(q.remote,(q.backing,q.capacity_domain,q.failure_domain))).collect(); }
                transfer.new_storage = spec.additional_bytes;
                if options.minimal_transfer {
                    transfer.upload = spec.copied_bytes; transfer.download = spec.transfer_bytes.saturating_sub(spec.copied_bytes);
                    transfer.specs = spec.objects.iter().filter(|o|!o.keep_ref).map(|o|PhysicalSpec{group:manifest.shards[o.index as usize].group,size:o.size}).collect();
                }
                Some(spec)
            },
            Err(e) if options.minimal_transfer => { action=Action::Unknown; notes.push(format!("blocked exact plan: {e:#}")); None },
            Err(e) => { notes.push(format!("blocked exact full-copy plan: {e:#}")); None },
        }
    } else if matches!(action,Action::Reencode|Action::ReapplyPlacement) {
        match cloud.quotas(target).context("full-copy quota/bindings unavailable").and_then(|q|super::full_copy::freeze(manifest,target,&q)) {
            Ok(spec)=>{transfer.new_storage=spec.additional_bytes;Some(spec)},
            Err(e)=>{notes.push(format!("blocked full-copy contract: {e:#}"));None}
        }
    } else { None };
    let entry = Entry {
        exact,
        archive_id: manifest.archive_id.clone(),
        original_name: manifest.original_name.clone(),
        size: manifest.original_size,
        source: loaded.source.clone(),
        fingerprint: loaded.fingerprint.clone(),
        action,
        download_bytes: transfer.download,
        upload_bytes: transfer.upload,
        losses,
        detail: (!notes.is_empty()).then(|| notes.join("; ")),
        moves,
    };
    Ok((entry, transfer))
}

/// Classifies, probes and estimates one archive on its own (rebalance, if
/// any, decided for this unit alone). Returns the entry and the new shards to
/// charge against quota. Batches use [`plan_loaded`].
pub(super) fn plan_entry(
    cloud: &dyn Cloud,
    loaded: &Loaded,
    target: &PoolDefinition,
    target_set: &BTreeSet<String>,
    listings: &BTreeMap<String, RemoteListing>,
    options: &PlanOptions,
    workers: usize,
) -> Result<(Entry, Transfer)> {
    let manifest = &loaded.manifest;
    let mut prepared =
        prepare_entry(cloud, manifest, target, target_set, listings, options, workers);
    let mut moves = BTreeMap::new();
    if let Some(rebalancer) = &options.rebalancer {
        if rebalance_eligible(&prepared, manifest) {
            let (planned, reasons) = rebalancer.plan(manifest, &prepared.moving);
            moves = apply_rebalance(&mut prepared, planned, reasons);
        }
    }
    finish_entry(cloud, loaded, target, options, prepared, moves)
}

/// Plans archives in order. With rebalance, every archive is prepared first
/// and the shared budget is spent as one staged batch, so an early unaffected
/// archive can no longer balance into space that later mandatory departures
/// need (and are then charged for again).
pub(super) fn plan_loaded(
    cloud: &dyn Cloud,
    loaded: &[&Loaded],
    target: &PoolDefinition,
    target_set: &BTreeSet<String>,
    listings: &BTreeMap<String, RemoteListing>,
    options: &PlanOptions,
    workers: usize,
) -> Result<Vec<(Entry, Transfer)>> {
    let Some(rebalancer) = options.rebalancer.as_deref() else {
        return loaded
            .iter()
            .map(|l| plan_entry(cloud, l, target, target_set, listings, options, workers))
            .collect();
    };
    let manifests: Vec<&Manifest> = loaded.iter().map(|l| &l.manifest).collect();
    let mut prepared: Vec<Prepared> = manifests
        .iter()
        .map(|m| prepare_entry(cloud, m, target, target_set, listings, options, workers))
        .collect();
    let moves = rebalance_prepared(rebalancer, &manifests, &mut prepared, !options.minimal_transfer);
    loaded
        .iter()
        .zip(prepared)
        .zip(moves)
        .map(|((l, p), m)| finish_entry(cloud, l, target, options, p, m))
        .collect()
}

/// Planner core over an abstract cloud. `target.remotes` must be resolved.
#[cfg(test)]
pub(crate) fn plan_with(
    cloud: &dyn Cloud,
    pool: &str,
    target: PoolDefinition,
    inventory: &InventoryStore,
    options: &PlanOptions,
) -> Result<Plan> {
    plan_with_replaced(cloud, pool, target, inventory, options, &BTreeSet::new())
}

/// `plan_with`, skipping archives in `replaced` (already migrated originals).
/// Production planning uses [`plan_listed`].
#[cfg(test)]
pub(crate) fn plan_with_replaced(
    cloud: &dyn Cloud,
    pool: &str,
    target: PoolDefinition,
    inventory: &InventoryStore,
    options: &PlanOptions,
    replaced: &BTreeSet<String>,
) -> Result<Plan> {
    plan_listed(cloud, pool, target, inventory, options, replaced).map(|(plan, _)| plan)
}

/// What archive planning learned that the drive part reuses.
pub(super) struct Listed {
    /// Listing per target and departed remote, reused by drive planning.
    pub listings: BTreeMap<String, RemoteListing>,
    /// New shards of the archive entries, for the combined quota check.
    pub specs: Vec<Vec<PhysicalSpec>>,
}

/// `plan_with_replaced`, also returning the listings and quota specs.
pub(super) fn plan_listed(
    cloud: &dyn Cloud,
    pool: &str,
    target: PoolDefinition,
    inventory: &InventoryStore,
    options: &PlanOptions,
    replaced: &BTreeSet<String>,
) -> Result<(Plan, Listed)> {
    for rate in [options.download_mib_s, options.upload_mib_s]
        .into_iter()
        .flatten()
    {
        if !rate.is_finite() || rate <= 0.0 {
            bail!("bandwidth must be a finite positive aggregate MiB/s rate");
        }
    }
    let workers = if options.workers > 0 {
        options.workers
    } else {
        target.workers.max(1)
    };
    let target_set: BTreeSet<String> = target.remotes.iter().cloned().collect();
    let mut phases = Phases::start();
    Phases::reading("account listings");
    let configured = cloud.configured();
    let mut listings = list_all(cloud, &target_set, configured.as_ref());
    // Remotes of pool archives in the inventory that left the pool.
    let extra: BTreeSet<String> = inventory
        .entries
        .values()
        .filter(|e| super::enumerate::in_pool(e, &target_set))
        .flat_map(|e| e.remotes.iter().cloned())
        .filter(|r| !listings.contains_key(r))
        .collect();
    listings.extend(list_all(cloud, &extra, configured.as_ref()));
    phases.lap(&format!("list {} account(s)", listings.len()));
    Phases::reading("archive manifests");
    let enumerated = enumerate(cloud, &target_set, inventory, &listings);
    // Shard remotes of manifests found only in the cloud.
    let extra: BTreeSet<String> = enumerated
        .found
        .iter()
        .filter_map(|f| match f {
            Found::Loaded(l) => Some(l),
            Found::Unreadable { .. } => None,
        })
        .flat_map(|l| l.manifest.shards.iter().map(|s| s.remote.clone()))
        .filter(|r| !listings.contains_key(r))
        .collect();
    listings.extend(list_all(cloud, &extra, configured.as_ref()));
    phases.lap(&format!("read {} manifest(s)", enumerated.found.len()));

    let mut notes = Vec::new();
    for (remote, listing) in &listings {
        let in_pool = target_set.contains(remote);
        match (listing, in_pool) {
            (RemoteListing::NotConfigured, true) => notes.push(format!(
                "pool remote {remote} is not configured on this PC; its shards are unknown"
            )),
            (RemoteListing::Failed(e), true) => notes.push(format!(
                "pool remote {remote} could not be listed ({e}); its shards are unknown"
            )),
            (RemoteListing::NotConfigured, false) => notes.push(format!(
                "removed remote {remote} is not configured; its shards count as unavailable (re-add it and plan again to copy them)"
            )),
            (RemoteListing::Failed(e), false) => notes.push(format!(
                "removed remote {remote} could not be listed ({e}); its shards count as unavailable"
            )),
            _ => {}
        }
    }

    Phases::reading(if options.probe_full {
        "archive classification and affected-shard hashes"
    } else {
        "archive classification (presence and sizes, no payload hashing)"
    });
    let mut results: Vec<(Entry, Transfer)> = Vec::new();
    let mut skipped_replaced = 0usize;
    let mut selected: Vec<&Found> = Vec::new();
    for found in &enumerated.found {
        let id = match found {
            Found::Loaded(l) => l.manifest.archive_id.as_str(),
            Found::Unreadable { archive_id, .. } => archive_id.as_str(),
        };
        if replaced.contains(id) {
            skipped_replaced += 1;
            continue;
        }
        selected.push(found);
    }
    // Readable archives are planned together (one staged rebalance batch when
    // rebalancing), then merged back in enumeration order.
    let loaded: Vec<&Loaded> = selected
        .iter()
        .filter_map(|found| match found {
            Found::Loaded(l) => Some(l),
            Found::Unreadable { .. } => None,
        })
        .collect();
    let mut planned =
        plan_loaded(cloud, &loaded, &target, &target_set, &listings, options, workers)?
            .into_iter();
    for found in selected {
        match found {
            Found::Loaded(_) => results.push(
                planned
                    .next()
                    .context("planned archive count does not match the readable archives")?,
            ),
            Found::Unreadable {
                archive_id,
                original_name,
                size,
                source,
                detail,
            } => results.push((
                Entry {
                    archive_id: archive_id.clone(),
                    original_name: original_name.clone(),
                    size: *size,
                    source: source.clone(),
                    fingerprint: String::new(),
                    action: Action::Unknown,
                    download_bytes: 0,
                    upload_bytes: 0,
                    losses: Vec::new(),
                    detail: Some(detail.clone()),
                    moves: BTreeMap::new(),
                    exact: None,
                },
                Transfer::default(),
            )),
        }
    }
    results.sort_by(|a, b| a.0.archive_id.cmp(&b.0.archive_id));
    phases.lap(&format!("plan {} archive(s)", results.len()));

    if skipped_replaced > 0 {
        notes.push(format!(
            "{skipped_replaced} original archive(s) already replaced by an earlier migration are skipped (their replacements are planned instead)"
        ));
    }
    let mut counts = Counts::default();
    let (mut download, mut upload, mut new_storage) = (0u64, 0u64, 0u64);
    let add = |a: u64, b: u64| a.checked_add(b).context("transfer estimate overflow");
    let (mut server_shards, mut server_bytes, mut server_readback) = (0usize, 0u64, 0usize);
    for (entry, transfer) in &results {
        match entry.action {
            Action::Unaffected | Action::ImmutableObjectCapability => counts.unaffected += 1,
            Action::Relocate | Action::RelocateMinimal => counts.relocate += 1,
            Action::Reencode | Action::ReapplyPlacement => counts.reencode += 1,
            Action::Lost => counts.lost += 1,
            Action::Unknown => counts.unknown += 1,
        }
        download = add(download, entry.download_bytes)?;
        upload = add(upload, entry.upload_bytes)?;
        new_storage = add(new_storage, transfer.new_storage)?;
        if entry.action == Action::Relocate {
            server_shards += transfer.server_side_shards;
            server_bytes = add(server_bytes, transfer.server_side_bytes)?;
            server_readback += transfer.server_side_readback_shards;
        }
    }
    let specs: Vec<Vec<PhysicalSpec>> = results.iter().map(|(_, t)| t.specs.clone()).collect();
    let quota_ok = cloud.quota_ok(&target, &specs);
    phases.lap("account quotas");

    if enumerated.drive_skipped > 0 {
        notes.push(if options.skip_drive {
            format!(
                "{} drive archive(s) (virtual-*) are not included: the drive was left out of this plan",
                enumerated.drive_skipped
            )
        } else {
            format!(
                "{} drive archive(s) (virtual-*) are not migrated as archives: the drive's visible files are planned in its own part and adopted into a new drive generation",
                enumerated.drive_skipped
            )
        });
    }
    notes.extend(enumerated.notes);
    if counts.unknown > 0 {
        notes.push(format!(
            "{} archive(s) could not be checked because of provider errors; they are never treated as lost. Plan again later",
            counts.unknown
        ));
    }
    if counts.lost > 0 {
        notes.push(format!(
            "{} archive(s) are unrecoverable: some group has fewer than K readable shards",
            counts.lost
        ));
    }
    if options.probe_full {
        notes.push("Full probe: shards of affected archives were read and hashed.".into());
    } else {
        notes.push("Quick probe: shard presence and sizes from one listing per remote; contents were not hashed.".into());
    }
    if target.native_crypt {
        notes.push("Native crypt writes the same rclone-crypt format, so existing archives are not re-encoded for it.".into());
    }
    if server_shards > 0 {
        let readback = if server_readback > 0 {
            format!(
                "; {server_readback} of them are read back because the provider reports no hash"
            )
        } else {
            "; they are verified by ciphertext hash".into()
        };
        notes.push(format!(
            "{server_shards} shard(s) ({}) are copied server-side by the provider (no transfer through this PC){readback}.",
            crate::presentation::format_bytes(server_bytes)
        ));
    }
    notes.push("Physical admission uses exact object contracts and zero retirement credit. Minimal mode references verified unchanged objects without upload; only create actions allocate new namespaces. Unknown source/layout/capacity blocks execution. Whole-shard balancing is not exact uniformity (5 percentage-point threshold). Older clients must not reconnect after borrowing.".into());
    notes.push("Legacy full-copy estimates count Unknown archives as if they will move. Relocation moves only shards on removed remotes (or over the outage bound): kept shards are copied on their remote (server-side when the provider can), readable moving shards are streamed, unreadable ones are rebuilt from K shards per group; every shard is verified by ciphertext hash or readback. Remotes whose copy features are unknown are estimated as streamed copies. Originals are kept, so new_storage_bytes is additional space.".into());

    let estimated_seconds = super::speed::estimate_seconds(
        download,
        upload,
        options.download_mib_s,
        options.upload_mib_s,
    );
    let plan = Plan {
        version: 1,
        migration_id: random_hex32()?,
        pool: pool.to_owned(),
        created_unix: crate::utils::now_unix(),
        created_by: pc_name(),
        target,
        reapply_placement: options.reapply_placement,
        storage_preview: None,
        minimal_ack: options.minimal_transfer.then(|| super::model::MinimalAck { all_pcs_upgraded: options.all_pcs_upgraded, all_pcs_stopped: options.all_pcs_stopped }),
        entries: results.into_iter().map(|(e, _)| e).collect(),
        counts,
        download_bytes: download,
        upload_bytes: upload,
        new_storage_bytes: new_storage,
        estimated_seconds,
        download_mib_s: options.download_mib_s,
        upload_mib_s: options.upload_mib_s,
        quota_ok,
        notes,
    };
    Ok((plan, Listed { listings, specs }))
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;

pub(crate) fn block_incomplete_drive(plan:&mut Plan,reason:String){
 let reason=format!("incomplete-drive: {reason}. Create a fresh plan when every replica is readable; only explicit --no-drive permits archive-only planning");
 plan.notes.push(reason.clone());plan.quota_ok=Some(false);
 let preview=plan.storage_preview.get_or_insert_with(||super::storage_preview::preview(&[],Vec::new()));
 preview.admitted=false;preview.blocked_reasons.push(reason);
}
pub(crate) fn ensure_complete(plan:&Plan)->Result<()> {
 if let Some(reason)=plan.storage_preview.as_ref().and_then(|p|p.blocked_reasons.iter().find(|r|r.starts_with("incomplete-drive:"))) {bail!("{reason}");}
 // Historical plans encoded this omission only as a note. Do not silently run them.
 if plan.notes.iter().any(|n|n.contains("it is not part of this plan") && (n.contains("drive could not") || n.contains("could not be read"))) {bail!("incomplete included drive in historical plan; make a fresh plan (or explicitly --no-drive)");}
 Ok(())
}
