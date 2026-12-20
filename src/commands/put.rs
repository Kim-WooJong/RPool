//! `rpool put`: splits one local file into shards, optionally adds
//! Reed-Solomon parity, uploads everything in parallel and publishes the
//! manifest. Uploads resume from `<file>.rpool.upload.json` (plan) and
//! `<file>.rpool.upload.state.json` (journal); the local manifest is written
//! to `<file>.rpool.json`. The mount's uploader uses [`put_sealed_with_storage`].
use crate::erasure::{generate_parity_group, validate_rs_counts};
use crate::journal::{load_or_create_upload_journal, record_upload_shard, validate_upload_journal};
use crate::manifest::{content_root_v2, replicate_manifest_with_storage, validate_manifest};
use crate::planning::shard_from_plan;
use crate::planning::{
    build_upload_plan, build_upload_plan_with, validate_fixed_plan, warn_plan_failure_domains,
};
use crate::prelude::*;
use anyhow::ensure;
use crate::storage::scheduler;
use crate::storage::writer::Scratch;
use crate::storage::{source::UploadSource, upload_one_data_shard, writer::StorageWriter};
use crate::utils::{
    append_suffix, ensure_positive, make_archive_id, now_unix, read_json, save_json_atomic,
};

#[allow(clippy::too_many_arguments)]
/// CLI entry for `rpool put`: uploads `source` through rclone (or RPool-native
/// crypt when `native_crypt`), then indexes the new manifest in the local
/// inventory (best effort). Called by `application::dispatch`.
pub(crate) fn put(
    rclone: &str,
    source: &Path,
    remotes: Vec<String>,
    shard_mib: u64,
    workers: usize,
    placement: Placement,
    retries: u32,
    data_shards: usize,
    parity_shards: usize,
    explicit_id: Option<String>,
    pool_name: Option<String>,
    native_crypt: bool,
    pricing: Option<(PathBuf, Vec<String>)>,
    bucket_reuse_only: bool,
) -> Result<()> {
    let _traffic = crate::progress::TrafficReporter::start();
    let original = source.canonicalize()?;
    let storage = if bucket_reuse_only {
        StorageWriter::for_cli_put(rclone, native_crypt, &remotes)?
    } else {
        StorageWriter::for_pool(rclone, native_crypt)
    };
    let choose = |targets: &[String], specs: &[PhysicalSpec]| {
        let (prices, input) = pricing.as_ref().context("missing requested rates")?;
        crate::placement::cost::assign_new(rclone, input, targets, prices, specs, placement, parity_shards)
    };
    if pricing.is_some() {
        put_source(&storage, rclone, &original, remotes, shard_mib, workers, placement,
            retries, data_shards, parity_shards, explicit_id, pool_name, false, Some(&choose))?;
    } else {
        put_with_storage(&storage, rclone, &original, remotes, shard_mib, workers, placement,
            retries, data_shards, parity_shards, explicit_id, pool_name)?;
    }
    let manifest_source = append_suffix(&original, ".rpool.json")
        .to_string_lossy()
        .into_owned();
    if let Err(error) = crate::inventory::add_manifest(rclone, &manifest_source) {
        eprintln!("[inventory] archive completed but local index update failed: {error:#}");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// Uploads `source` with a caller-supplied [`StorageWriter`], snapshotting the
/// file first so concurrent edits cannot mix into the archive. Used by [`put`]
/// and storage tests.
pub(crate) fn put_with_storage(
    storage: &StorageWriter,
    rclone: &str,
    source: &Path,
    remotes: Vec<String>,
    shard_mib: u64,
    workers: usize,
    placement: Placement,
    retries: u32,
    data_shards: usize,
    parity_shards: usize,
    explicit_id: Option<String>,
    pool_name: Option<String>,
) -> Result<()> {
    put_source(
        storage,
        rclone,
        source,
        remotes,
        shard_mib,
        workers,
        placement,
        retries,
        data_shards,
        parity_shards,
        explicit_id,
        pool_name,
        false,
        None,
    )
}

/// `put_with_storage` for a sealed, immutable source (a drive spool image):
/// read in place instead of snapshotting it first.
#[allow(clippy::too_many_arguments)]
pub(crate) fn put_sealed_with_storage(
    storage: &StorageWriter,
    rclone: &str,
    source: &Path,
    remotes: Vec<String>,
    shard_mib: u64,
    workers: usize,
    placement: Placement,
    retries: u32,
    data_shards: usize,
    parity_shards: usize,
    explicit_id: Option<String>,
    pool_name: Option<String>,
) -> Result<()> {
    put_source(
        storage,
        rclone,
        source,
        remotes,
        shard_mib,
        workers,
        placement,
        retries,
        data_shards,
        parity_shards,
        explicit_id,
        pool_name,
        true,
        None,
    )
}

/// Supplies indices into the exact fixed destination list, in shard planning order.
type FixedAssignment<'a> = dyn Fn(&[String], &[PhysicalSpec]) -> Result<Vec<usize>> + 'a;

#[allow(clippy::too_many_arguments)]
pub(crate) fn put_sealed_with_fixed_placement(
    storage: &StorageWriter,
    rclone: &str,
    source: &Path,
    remotes: Vec<String>,
    shard_mib: u64,
    workers: usize,
    placement: Placement,
    retries: u32,
    data_shards: usize,
    parity_shards: usize,
    explicit_id: String,
    pool_name: Option<String>,
    assign: &FixedAssignment<'_>,
) -> Result<()> {
    ensure!(
        storage.uses_fixed_backup() && placement == Placement::FreeRatioUnbounded,
        "fixed quota assignment requires a strict free-ratio-unbounded backup"
    );
    put_source(
        storage,
        rclone,
        source,
        remotes,
        shard_mib,
        workers,
        placement,
        retries,
        data_shards,
        parity_shards,
        Some(explicit_id),
        pool_name,
        true,
        Some(assign),
    )
}

#[allow(clippy::too_many_arguments)]
/// Shared upload implementation: validates options, captures (or, when
/// `sealed`, reads in place) the source, creates or resumes the upload plan and
/// journal, uploads data shards and parity groups (at most two groups staged at
/// once), rejects shards the provider hashes could not prove, then writes,
/// validates and replicates the manifest and removes the plan/journal files.
fn put_source(
    storage: &StorageWriter,
    rclone: &str,
    source: &Path,
    remotes: Vec<String>,
    shard_mib: u64,
    workers: usize,
    placement: Placement,
    retries: u32,
    data_shards: usize,
    parity_shards: usize,
    explicit_id: Option<String>,
    pool_name: Option<String>,
    sealed: bool,
    fixed_assign: Option<&FixedAssignment<'_>>,
) -> Result<()> {
    ensure_positive(workers, "workers")?;
    let fixed = storage.uses_fixed_backup();
    let quiet = fixed && crate::backup::transfer::quiet();
    if fixed {
        ensure!(
            (placement == Placement::RoundRobin && fixed_assign.is_none())
                || (placement == Placement::FreeRatioUnbounded && fixed_assign.is_some()),
            "strict SFTP backup placement must have its fixed assignment policy"
        );
    }
    let shard_size = crate::models::shard_size::shard_bytes(shard_mib)
        .context("invalid --shard-mib")?
        .get();
    if remotes.is_empty() {
        bail!("at least one --remote is required");
    }
    for remote in &remotes {
        storage.ensure_destination(remote)?;
    }

    let coding = if parity_shards > 0 {
        validate_rs_counts(data_shards, parity_shards)?;
        Some(Coding {
            algorithm: RS_ALGORITHM.to_string(),
            data_shards,
            parity_shards,
            stripe_size: EC_STRIPE_SIZE,
        })
    } else {
        None
    };

    let source = source
        .canonicalize()
        .with_context(|| format!("cannot open source: {}", source.display()))?;
    let meta = fs::metadata(&source)?;
    if !meta.is_file() {
        bail!("put currently accepts one regular file at a time");
    }
    if meta.len() == 0 && coding.is_some() {
        bail!("Reed-Solomon coding for an empty file is not useful; use --parity-shards 0");
    }

    let snapshot = if sealed {
        UploadSource::sealed(&source, meta.len())?
    } else {
        UploadSource::capture(&source, meta.len())?
    };
    let snapshot_path = snapshot.path();
    let source_size = snapshot.size();
    let archive_id = explicit_id.unwrap_or_else(|| make_archive_id(&source, &meta));
    let plan_path = append_suffix(&source, ".rpool.upload.json");
    let journal_path = append_suffix(&source, ".rpool.upload.state.json");

    // The configured size is the maximum; small coded files use smaller
    // shards. A plan saved before that change keeps its full-size shards.
    let full_shard = shard_size;
    let shard_size = crate::models::shard_size::shard_size_for(
        source_size,
        full_shard,
        data_shards,
        parity_shards,
    );
    let plan = if plan_path.exists() {
        let plan: UploadPlan = read_json(&plan_path)?;
        if plan.source_size != source_size
            || (plan.shard_size != shard_size && plan.shard_size != full_shard)
            || plan.archive_id != archive_id
            || plan.remotes != remotes
            || plan.placement != placement
            || plan.coding != coding
        {
            bail!(
                "existing upload plan does not match this invocation: {}\n\
                 remove it only if you intentionally want to start a new layout",
                plan_path.display()
            );
        }
        if !quiet {
            eprintln!("[resume] using upload plan: {}", plan_path.display());
        }
        if fixed {
            validate_fixed_plan(&plan)?;
        } else {
            crate::placement::validate_resilient_plan(rclone, &plan)?;
        }
        plan
    } else {
        ensure!(
            (!fixed && fixed_assign.is_none()) || (!journal_path.try_exists()? && !append_suffix(&source, ".rpool.json").try_exists()?),
            "fixed or priced upload plan is missing after journal creation; refusing to reassign"
        );
        let plan = if let Some(assign) = fixed_assign {
            build_upload_plan_with(
                source_size,
                shard_size,
                archive_id.clone(),
                remotes.clone(),
                placement,
                coding.clone(),
                assign,
            )?
        } else {
            build_upload_plan(
                rclone,
                source_size,
                shard_size,
                archive_id.clone(),
                remotes.clone(),
                placement,
                coding.clone(),
            )?
        };
        if storage.tracks_writes() {
            crate::mount::namespace::durable_json(&plan_path, &plan)?;
        } else {
            save_json_atomic(&plan_path, &plan)?;
        }
        plan
    };
    let shard_size = plan.shard_size;

    if !quiet {
        if let Some(coding) = &plan.coding {
            warn_plan_failure_domains(&plan, coding);
        }
    }

    // No journal yet: nothing of this archive was written by an earlier try.
    let fresh = !journal_path.exists();
    let mut upload_journal = load_or_create_upload_journal(&journal_path, &plan)?;
    let invalidated = validate_upload_journal(storage, &snapshot_path, &plan, &mut upload_journal)?;
    if invalidated > 0 {
        if !quiet {
            eprintln!("[resume] invalidated {invalidated} stale upload journal entries");
        }
        save_json_atomic(&journal_path, &upload_journal)?;
    }
    let completed_indexes: BTreeSet<u32> = upload_journal.completed.keys().copied().collect();
    let data_plan: Vec<PlanShard> = plan
        .shards
        .iter()
        .filter(|s| s.kind == ShardKind::Data && !completed_indexes.contains(&s.index))
        .cloned()
        .collect();

    let parity_count = plan
        .shards
        .iter()
        .filter(|s| s.kind == ShardKind::Parity)
        .count();

    if !quiet {
        eprintln!(
            "[put] {} bytes -> {} data + {} parity shards, {} workers",
            source_size,
            data_plan.len(),
            parity_count,
            workers
        );
    }

    let shared_journal = Arc::new(Mutex::new(upload_journal));
    let mut jobs: Vec<UploadJob> = data_plan.into_iter().map(UploadJob::Data).collect();
    let group_count = plan
        .shards
        .iter()
        .filter(|s| s.kind == ShardKind::Parity)
        .map(|s| s.group + 1)
        .max()
        .unwrap_or(0);
    let mut next_group = 0;
    let mut live_groups = 0;
    let mut outstanding = BTreeMap::<u32, usize>::new();
    if group_count > 0 {
        jobs.push(UploadJob::Encode(next_group));
        next_group += 1;
        live_groups += 1;
    }
    // Concurrent virtual-drive uploads share one shard-transfer budget
    // (`transfer_budget`); a plain `put` has none and is unchanged.
    let budget = crate::storage::transfer_budget::current();
    let slot = || budget.as_deref().map(|b| b.acquire());
    storage.begin_upload_session(fresh);
    let run = scheduler::run(
        jobs,
        workers,
        retries,
        |job| match job {
            UploadJob::Data(s) => scheduler::remote_key(&s.remote),
            UploadJob::Parity { item, .. } => scheduler::remote_key(&item.plan.remote),
            UploadJob::Encode(_) => "\0parity-encoder".into(),
        },
        |job| match job {
            UploadJob::Data(p) => {
                let _slot = slot();
                let remote = p.remote.clone();
                Ok(UploadResult::Stored(
                    upload_one_data_shard(storage, &snapshot_path, p, 1)
                        .with_context(|| format!("upload to {remote} failed"))?,
                ))
            }
            UploadJob::Parity { item, .. } => {
                let _slot = slot();
                let shard = shard_from_plan(&item.plan, item.blake3.clone());
                storage
                    .write_file(&item.path, 0, &shard, 1)
                    .with_context(|| format!("upload to {} failed", shard.remote))?;
                Ok(UploadResult::Stored(shard))
            }
            UploadJob::Encode(group) => {
                let owner = Arc::new(Scratch::new(storage.reader())?);
                let items = generate_parity_group(
                    &snapshot_path,
                    &plan,
                    coding.as_ref().expect("parity coding"),
                    *group,
                    owner.path(),
                )?;
                Ok(UploadResult::Encoded(owner, items))
            }
        },
        crate::storage::writer::upload_retry,
        |job, result| {
            let result = result?;
            let mut more = Vec::new();
            match result {
                UploadResult::Stored(shard) => {
                    record_upload_shard(&journal_path, &shared_journal, shard)?;
                    if let UploadJob::Parity { item, .. } = &job {
                        let left = outstanding
                            .get_mut(&item.plan.group)
                            .expect("encoded group");
                        *left -= 1;
                        if *left == 0 {
                            live_groups -= 1;
                        }
                    }
                }
                UploadResult::Encoded(owner, items) => {
                    let group = match job {
                        UploadJob::Encode(g) => g,
                        _ => unreachable!(),
                    };
                    outstanding.insert(group, items.len());
                    more.extend(items.into_iter().map(|item| UploadJob::Parity {
                        item,
                        _owner: owner.clone(),
                    }));
                }
            }
            // At most two parity groups occupy staging space, independent of
            // archive length; encoding and verified transfers share one budget.
            if live_groups < 2 && next_group < group_count {
                more.push(UploadJob::Encode(next_group));
                next_group += 1;
                live_groups += 1;
            }
            Ok(more)
        },
    );
    // Provider hashes of the whole archive, one listing per account.
    let unproven = storage.finish_upload_session();
    run?;
    if !unproven.is_empty() {
        // Their journal entries would let a retry skip them: drop those so
        // the next attempt uploads them again.
        let mut journal = shared_journal.lock().expect("upload journal poisoned");
        for shard in &unproven {
            journal.completed.remove(&shard.index);
        }
        save_json_atomic(&journal_path, &*journal)?;
        bail!(
            "{} uploaded shard(s) could not be verified ({}); they will be uploaded again",
            unproven.len(),
            unproven
                .iter()
                .map(|s| s.object.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let mut shards: Vec<Shard> = shared_journal
        .lock()
        .expect("upload journal poisoned")
        .completed
        .values()
        .cloned()
        .collect();

    shards.sort_by_key(|s| s.index);

    let manifest = Manifest {
        shared: None,
        version: 2,
        archive_id: archive_id.clone(),
        original_name: source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_string()),
        original_size: source_size,
        shard_size,
        created_unix: now_unix(),
        content_root_blake3: content_root_v2(source_size, shard_size, &coding, &shards),
        coding: coding.clone(),
        shards,
    };

    validate_manifest(&manifest)?;

    let local_manifest = append_suffix(&source, ".rpool.json");
    if storage.tracks_writes() {
        crate::mount::namespace::durable_json(&local_manifest, &manifest)?;
    } else {
        save_json_atomic(&local_manifest, &manifest)?;
    }
    let publication = crate::manifest::publication_remotes(&manifest, &remotes, placement);
    for dst in replicate_manifest_with_storage(storage, &manifest, &publication, retries)? {
        if !quiet {
            eprintln!("[manifest] {dst}");
        }
    }

    if !storage.tracks_writes() {
        if plan_path.exists() {
            fs::remove_file(&plan_path).ok();
        }
        if journal_path.exists() {
            fs::remove_file(&journal_path).ok();
        }
    }

    if quiet {
        return Ok(());
    }
    println!("manifest={}", local_manifest.display());
    println!("archive_id={archive_id}");
    if let Some(pool_name) = pool_name {
        println!("pool={pool_name}");
    }
    if let Some(coding) = coding {
        println!(
            "erasure_coding={}+{} algorithm={}",
            coding.data_shards, coding.parity_shards, coding.algorithm
        );
    } else {
        println!("erasure_coding=disabled");
    }
    Ok(())
}

// Scratch ownership follows queued/in-flight parity jobs, including error paths.
/// Unit of work for the upload scheduler.
enum UploadJob {
    /// Upload one planned data shard from the source snapshot.
    Data(PlanShard),
    /// Generate the parity shards of this coding group into a temp directory.
    Encode(u32),
    /// Upload one generated parity shard.
    Parity {
        /// Generated parity shard (staged file, plan entry and hash).
        item: GeneratedParity,
        /// Keeps the group's staging directory alive until this upload finishes.
        _owner: Arc<Scratch>,
    },
}
/// Outcome of an [`UploadJob`].
enum UploadResult {
    /// A shard was uploaded; it is recorded in the journal.
    Stored(Shard),
    /// A group was encoded: its staging directory and the parity shards to upload.
    Encoded(Arc<Scratch>, Vec<GeneratedParity>),
}
