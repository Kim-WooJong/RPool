//! Opening a virtual drive workspace (normal, epoch-pinned and recovery-only).

use super::*;

/// The only workspace and namespace format: pool sync (v6).
pub(crate) const FORMAT_VERSION: u32 = 6;

impl VirtualDrive {
    /// Recovery-only opener: never initializes, saves, synchronizes or cleans source state.
    pub(crate) fn open_recovery_source(
        rclone: &str,
        root: &Path,
        cache: ShardCache,
    ) -> Result<Self> {
        #[derive(Deserialize)]
        struct Binding {
            version: u32,
            pool: String,
            policy: PoolDefinition,
            metadata_roots: Vec<String>,
        }
        let binding: Binding = crate::utils::read_json(&root.join("virtual.json"))?;
        if binding.version != FORMAT_VERSION || binding.metadata_roots.is_empty() {
            bail!("account recovery requires an existing v6 pool workspace");
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join("virtual.lock"))?;
        lock.try_lock()
            .context("stop the source mount before recovery")?;
        if !root.join("namespace.json").is_file() {
            bail!("source primary namespace missing; preserve workspace");
        }
        let state = Namespace::load(root, "recovery-reader")?;
        if state.version != binding.version {
            bail!("source binding/namespace version mismatch");
        }
        Ok(Self {
            root: root.into(),
            state: StateLock::new(state),
            policy: binding.policy,
            pool: binding.pool,
            rclone: rclone.into(),
            cache,
            capacity: Mutex::new(None),
            reuse_versions: false,
            reception: Default::default(),
            sync_gate: Mutex::new(()),
            commit_gate: Mutex::new(()),
            pins: Mutex::new(BTreeMap::new()),
            local_leases: Mutex::new(BTreeMap::new()),
            spool_limit: 0,
            spool_writes: Mutex::new(Default::default()),
            pool_sync_roots: binding.metadata_roots,
            peer_read_pins: Mutex::new(BTreeMap::new()),
            layout_deferral: None,
            upload: UploadControl::default(),
            publish: UploadControl::default(),
            publish_gate: Mutex::new(()),
            reclaim_gate: Mutex::new(None),
            publisher_running: std::sync::atomic::AtomicBool::new(false),
            _lock: lock,
        })
    }

    /// Opens (or initializes, when empty) the workspace at `root` for `pool`
    /// with the binding's epoch. Used by `run` and pool transitions.
    pub(crate) fn open(
        rclone: &str,
        pool: &str,
        root: &Path,
        worker: &str,
        cache_limit: u64,
    ) -> Result<Self> {
        Self::open_internal(rclone, pool, root, worker, cache_limit, None, false)
    }

    /// [`Self::open`] for `rpool mount`: also accepts a pool that only gained
    /// accounts, copying the drive metadata to them first (`add_accounts`).
    pub(crate) fn open_for_mount(
        rclone: &str,
        pool: &str,
        root: &Path,
        worker: &str,
        cache_limit: u64,
    ) -> Result<Self> {
        Self::open_internal(rclone, pool, root, worker, cache_limit, None, true)
    }

    /// Initialize a private transition generation; callers persist the epoch in their journal.
    pub(crate) fn open_with_epoch(
        rclone: &str,
        pool: &str,
        root: &Path,
        worker: &str,
        cache_limit: u64,
        epoch: &str,
    ) -> Result<Self> {
        if root.join("virtual.json").exists() {
            bail!("epoch initialization requires a fresh workspace");
        }
        Self::open_internal(rclone, pool, root, worker, cache_limit, Some(epoch), false)
    }

    /// Shared opener: validates or writes the `virtual.json` binding, takes the
    /// workspace lock, loads the namespace and cache, and resolves the effective
    /// pool layout. A changed pool membership is refused (use a transition),
    /// except, with `add_accounts`, a pool that only gained accounts.
    pub(super) fn open_internal(
        rclone: &str,
        pool: &str,
        root: &Path,
        worker: &str,
        cache_limit: u64,
        requested_epoch: Option<&str>,
        add_accounts: bool,
    ) -> Result<Self> {
        #[derive(Deserialize)]
        struct Epoch {
            #[serde(default)]
            epoch: Option<String>,
        }
        let epoch = if root.join("virtual.json").exists() {
            crate::utils::read_json::<Epoch>(&root.join("virtual.json"))?.epoch
        } else {
            requested_epoch.map(str::to_owned)
        };
        if let Some(value) = &epoch {
            validate_workspace_epoch(value)?;
        }
        if root.join(".rpool/catalog.json").exists() {
            bail!(
                "Use a new virtual workspace; existing replica/cache is never silently converted"
            );
        }
        if !root.exists() {
            fs::create_dir_all(root)?;
        }
        if !root.join("virtual.json").exists() && fs::read_dir(root)?.next().is_some() {
            bail!("virtual workspace must initially be empty");
        }
        Event {
            moved: None,
            version: 1,
            worker: worker.into(),
            device: "validation".into(),
            path: "validation".into(),
            parents: vec![],
            content: None,
        }
        .validate()?;
        let current_policy = crate::pool::load_pool_store()?
            .pools
            .get(pool)
            .cloned()
            .context("unknown pool")?;
        crate::pool::validate_pool(&current_policy)?;
        let mut auto_roots = drive_metadata_roots(pool, &current_policy.remotes, epoch.as_deref())?;
        let shared = auto_roots.first().cloned();
        let root = root.canonicalize()?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("virtual.lock"))?;
        lock.try_lock()
            .context("virtual workspace is already in use")?;
        let config = root.join("virtual.json");
        let existing = config.exists();
        if requested_epoch.is_some() && existing {
            bail!("epoch initialization requires a fresh workspace");
        }
        #[derive(Serialize, Deserialize)]
        struct Binding {
            version: u32,
            pool: String,
            shared: Option<String>,
            policy: PoolDefinition,
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            metadata_roots: Vec<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            epoch: Option<String>,
        }
        let mut binding: Binding = if existing {
            crate::utils::read_json(&config)?
        } else {
            let b = Binding {
                version: FORMAT_VERSION,
                pool: pool.into(),
                shared: shared.clone(),
                metadata_roots: auto_roots.clone(),
                epoch: epoch.clone(),
                policy: current_policy.clone(),
            };
            durable_json(&config, &b)?;
            b
        };
        if binding.version != FORMAT_VERSION {
            bail!(
                "this workspace uses a removed drive mode (format v{}); create a new workspace",
                binding.version
            );
        }
        // Renames do not change physical membership. Compare via validated name-only aliases;
        // leave persisted bindings, epochs, journals and pending plans untouched.
        let catalog = crate::storage::admin::BackendAdmin::catalog(
            &crate::storage::admin::RcloneAdmin::inherited(rclone),
        )?;
        let canonical = |raw: &str| catalog.canonical_crypt_address(raw);
        let mut comparison_policy = binding.policy.clone();
        comparison_policy.remotes = comparison_policy.remotes.iter().map(|r| canonical(r)).collect::<Result<Vec<_>>>()?;
        let mut comparison_current = current_policy.clone();
        comparison_current.remotes = comparison_current.remotes.iter().map(|r| canonical(r)).collect::<Result<Vec<_>>>()?;
        let mut comparison_roots = binding.metadata_roots.iter().map(|r| canonical(r)).collect::<Result<Vec<_>>>()?;
        let mut comparison_auto = auto_roots.iter().map(|r| canonical(r)).collect::<Result<Vec<_>>>()?;
        comparison_roots.sort();
        comparison_auto.sort();
        // The first replica can change order after a rename; it is not new membership.
        let shared_valid = binding.shared.as_deref().map(canonical).transpose()?.is_none_or(|r| comparison_roots.contains(&r));
        let changed = !shared_valid || comparison_roots != comparison_auto;
        // Accounts only added: the metadata is copied to them below.
        let adding = changed
            && add_accounts
            && binding.epoch == epoch
            && binding.pool == pool
            && super::add_accounts::only_adds(&binding.policy, &current_policy)?
            && binding.metadata_roots
                == drive_metadata_roots(pool, &binding.policy.remotes, epoch.as_deref())?;
        if binding.epoch != epoch || binding.pool != pool || (changed && !adding) {
            bail!("workspace pool changed; keep this workspace and use Apply pool changes to transition its account membership (adding accounts only needs a normal mount). Reprocess alone does not update mount metadata");
        }
        if !adding {
            crate::mount::layout_refresh::validate_membership(&comparison_policy, &comparison_current)?;
        }
        for name in ["spool", "clean-cache", "anchor", ".rpool"] {
            fs::create_dir_all(root.join(name))?;
            checked_directory(&root.join(name))?;
        }
        if let Some(root) = &shared {
            SharedTransport::new(rclone, root)?;
        }
        if existing && !root.join("namespace.json").exists() {
            bail!("existing virtual workspace lost its primary namespace; preserve spool and use recovery");
        }
        let mut state = Namespace::load(&root, worker)?;
        pending_cancel::resume(&root, &mut state)?;
        state.version = FORMAT_VERSION;
        state.seed_folders()?;
        state.save(&root)?;
        let cache = if existing {
            ShardCache::for_workspace(&root, cache_limit, &state)?
        } else {
            ShardCache::new(root.join("clean-cache"), cache_limit)?
        };
        // Started uploads resume with the layout they were planned with; a
        // layout change waits for them (see `layout_refresh`).
        let pending = crate::mount::layout_refresh::pending_layout_work(
            &root,
            state.pending.iter().map(|intent| intent.id.as_str()),
        )?;
        let (mut effective_policy, layout_deferral) =
            crate::mount::layout_refresh::resolve(&binding.policy, &current_policy, pending)?;
        // Started uploads resume with the accounts they were planned with;
        // a failed copy is tried again on the next mount.
        let keep_previous = if adding && pending > 0 {
            println!("Pool accounts added: {pending} pending upload(s) use the previous accounts; the new accounts join on the next mount after they finish");
            true
        } else if adding {
            let added = auto_roots.len() - binding.metadata_roots.len();
            println!("Pool accounts added: copying the drive metadata to {added} new account(s); file data stays where it is");
            match super::add_accounts::copy_metadata(
                rclone,
                &binding.metadata_roots,
                &auto_roots,
                current_policy.native_crypt,
            ) {
                Ok(copied) => {
                    println!("Drive metadata copied to the new account(s): {copied} object(s)");
                    binding.metadata_roots = auto_roots.clone();
                    binding.shared = shared.clone();
                    binding.policy.remotes = current_policy.remotes.clone();
                    durable_json(&config, &binding)?;
                    false
                }
                Err(error) => {
                    eprintln!("[warning] new pool accounts not added yet ({error:#}); this mount uses the previous accounts and tries again next time");
                    true
                }
            }
        } else {
            false
        };
        if keep_previous {
            effective_policy.remotes = binding.policy.remotes.clone();
            crate::pool::validate_pool(&effective_policy)?;
            auto_roots = binding.metadata_roots.clone();
        }
        if serde_json::to_value(&binding.policy)? != serde_json::to_value(&effective_policy)? {
            binding.policy = effective_policy;
            durable_json(&config, &binding)?;
        }
        Ok(Self {
            root,
            state: StateLock::new(state),
            policy: binding.policy,
            pool: pool.into(),
            rclone: rclone.into(),
            cache,
            capacity: Mutex::new(None),
            reuse_versions: false,
            reception: Arc::new(crate::monitor::reception::Tracker::with_catalog(&catalog, &auto_roots)),
            sync_gate: Mutex::new(()),
            commit_gate: Mutex::new(()),
            pins: Mutex::new(BTreeMap::new()),
            local_leases: Mutex::new(BTreeMap::new()),
            spool_limit: 64 * 1073741824,
            spool_writes: Mutex::new(Default::default()),
            pool_sync_roots: auto_roots,
            peer_read_pins: Mutex::new(BTreeMap::new()),
            layout_deferral,
            upload: UploadControl::default(),
            publish: UploadControl::default(),
            publish_gate: Mutex::new(()),
            reclaim_gate: Mutex::new(None),
            publisher_running: std::sync::atomic::AtomicBool::new(false),
            _lock: lock,
        })
    }
}
