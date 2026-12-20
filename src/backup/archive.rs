//! Backup data uses ordinary verified RPool archives, never the drive namespace.
use super::model::{self, INDEX_LIMIT};
use crate::models::{Manifest, PhysicalSpec, Placement, ResolvedPutOptions, UploadPlan};
use crate::storage::{
    error::StorageErrorKind, rclone::RcloneContext, reader::StorageReader, writer::StorageWriter,
};
use crate::utils::{relative_remote_object, remote_join};
use anyhow::{anyhow, ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

/// Verified I/O for a single named pool.
pub(super) struct Store<'a> {
    /// Rclone executable used by the existing put planner.
    rclone: &'a str,
    /// Configured roots, shard layout, upload concurrency and encryption route.
    options: ResolvedPutOptions,
    /// Inherits the consumer PC's active crypt configuration.
    context: RcloneContext,
    /// Writer and its verified reader share the pool's remote bindings.
    storage: StorageWriter,
    /// Digest of the loaded immutable strict routes and trust inputs.
    bindings: Option<String>,
    /// Keep the inspected Windows source open through all remote work. The
    /// private trust inputs may never be members of this source tree.
    #[cfg(all(windows, feature = "windows-strict-backup"))]
    source_pin: Option<super::LocalRoot>,
    quota_placement: Option<super::placement::StrictPlacement>,
    /// Present only for the cancellable, single-attempt transfer facade.
    pub(super) cancel: Option<&'a std::sync::atomic::AtomicBool>,
}

/// Snapshot archive locations by stable id, including known relocated copies.
#[derive(Default)]
pub(super) struct Catalog {
    /// Physical candidates ordered by the immutable snapshot identity.
    pub indices: BTreeMap<String, Vec<Manifest>>,
    /// Relocated blob candidates, keyed by the original stable logical name.
    moved_blobs: BTreeMap<String, Vec<Manifest>>,
}

impl<'a> Store<'a> {
    /// Resolve a named pool with the same defaults as ordinary put/get.
    pub fn new(rclone: &'a str, pool: &str) -> Result<Self> {
        let options = crate::pool::resolve_put_options(
            Some(pool),
            vec![],
            None,
            None,
            None,
            None,
            None,
            None,
        )?;
        let storage = StorageWriter::for_pool(rclone, options.native_crypt);
        Ok(Self {
            rclone,
            options,
            context: RcloneContext::inherited(rclone),
            storage,
            bindings: None,
            #[cfg(all(windows, feature = "windows-strict-backup"))]
            source_pin: None,
            quota_placement: None,
            cancel: None,
        })
    }

    /// Resolve only the caller's requested transport. No silent downgrade. A
    /// subsequent locked resume rechecks the journal after this local preflight.
    pub fn for_backup(
        rclone: &'a str,
        pool: &str,
        name: &str,
        routes: Option<&Path>,
        intent: super::Intent,
        _source: Option<&Path>,
    ) -> Result<Self> {
        use super::Intent;
        model::check_job(name)?;
        let Some(path) = routes else {
            ensure!(
                intent != Intent::Resume,
                "resume requires the original strict routes"
            );
            // Even a standard installation must not silently start a legacy
            // upload over the same profile's unfinished strict generation.
            if intent == Intent::Create {
                ensure!(
                    super::run::inspect_current(pool, name)?.is_none_or(|prior| prior.completed),
                    "unfinished strict backup; reconcile the original run first"
                );
            }
            return Self::new(rclone, pool);
        };
        ensure!(
            super::STRICT_ROUTES,
            "strict SFTP routes are disabled in this build"
        );
        let mut store = Self::new(rclone, pool)?;
        ensure!(
            matches!(
                store.options.placement,
                Placement::RoundRobin | Placement::FreeRatioUnbounded
            ),
            "strict SFTP backup requires round-robin or free-ratio-unbounded placement"
        );
        store.context.check_strict_sftp_environment()?;
        #[cfg(all(windows, feature = "windows-strict-backup"))]
        let (config, config_pin, config_path) = store
            .context
            .windows_backup_config(store.reader().operation_context())?;
        #[cfg(not(all(windows, feature = "windows-strict-backup")))]
        let config = store
            .context
            .fresh_config_dump(store.reader().operation_context())?;
        if store.options.placement == Placement::FreeRatioUnbounded {
            store.quota_placement = Some(super::placement::StrictPlacement::new(
                &config,
                &store.options.remotes,
            )?);
        }
        let remotes = store.options.remotes.clone();
        let reader = super::sftp_routes::load(path, &remotes, &config, |binding, _trust| {
            #[cfg(all(windows, feature = "windows-strict-backup"))]
            if intent != Intent::Read {
                let source = _source.context("fixed backup requires an explicit source")?;
                crate::mount::offline::inspection::plain(source)?;
                let root = super::local::source_root(source)?;
                for input in
                    _trust
                        .iter()
                        .copied()
                        .chain([path, config_path.as_path(), Path::new(rclone)])
                {
                    super::local::exclude_input(&root, input)?;
                }
                store.source_pin = Some(root);
            }
            #[cfg(all(windows, feature = "windows-strict-backup"))]
            let binding = format!("win-v1:{binding}:{config_pin}");
            store.bindings = Some(binding.to_owned());
            if intent != Intent::Read {
                let current = super::run::inspect_current(pool, name)?;
                match intent {
                    Intent::Resume => {
                        let prior = current.context("no backup run to resume")?;
                        ensure!(
                            prior.version == store.journal_version()
                                && prior.policy == store.policy(&prior.id)?,
                            "strict backup policy or trust configuration changed; not resumed; no SSH connection made"
                        );
                    }
                    Intent::Create => ensure!(
                        current.is_none_or(|p| p.completed),
                        "unfinished strict backup; reconcile the original run first"
                    ),
                    Intent::Read => unreachable!(),
                }
            }
            Ok(())
        })?;
        store.storage = StorageWriter::fixed_backup(reader)?;
        Ok(store)
    }

    /// Pinned SFTP routes for a repository transfer only (never Windows, never a
    /// legacy rclone fallback). `before_connect` sees the final binding, so the
    /// caller can compare its already locked journal before any SSH connection.
    pub fn for_transfer(
        rclone: &'a str,
        pool: &str,
        path: &Path,
        cancel: &'a std::sync::atomic::AtomicBool,
        before_connect: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<Self> {
        ensure!(
            super::transfer::ENABLED && cfg!(any(target_os = "macos", target_os = "linux")),
            "repository transfers are unavailable in this build"
        );
        let mut store = Self::new(rclone, pool)?;
        store.cancel = Some(cancel);
        super::transfer::checkpoint(store.cancel)?;
        ensure!(
            matches!(
                store.options.placement,
                Placement::RoundRobin | Placement::FreeRatioUnbounded
            ),
            "strict SFTP backup requires round-robin or free-ratio-unbounded placement"
        );
        store.context.check_strict_sftp_environment()?;
        let config = store
            .context
            .fresh_config_dump(store.reader().operation_context())?;
        if store.options.placement == Placement::FreeRatioUnbounded {
            store.quota_placement = Some(super::placement::StrictPlacement::new(
                &config,
                &store.options.remotes,
            )?);
        }
        let remotes = store.options.remotes.clone();
        let reader = super::sftp_routes::load(path, &remotes, &config, |binding, _trust| {
            store.bindings = Some(binding.to_owned());
            super::transfer::checkpoint(store.cancel)?;
            before_connect(&store)
        })?;
        store.storage = StorageWriter::fixed_backup(reader)?;
        super::transfer::checkpoint(store.cancel)?;
        Ok(store)
    }

    /// Override attempts, not the immutable configured policy used for binding.
    fn attempts(&self) -> u32 {
        if self.cancel.is_some() {
            1
        } else {
            self.options.retries
        }
    }

    /// Strict runs never adopt old mutable-route journals.
    pub fn journal_version(&self) -> u32 {
        if self.bindings.is_some() {
            2
        } else {
            1
        }
    }

    /// Bind an exact effective configuration to this run without persisting secrets.
    pub fn policy(&self, run_id: &str) -> Result<String> {
        if let Some(binding) = &self.bindings {
            let material = serde_json::to_vec(&(run_id, format!("{:?}", self.options), binding))?;
            let mut digest = blake3::Hasher::new();
            digest.update(b"rpool-strict-sftp-backup-policy-v2\0");
            digest.update(&material);
            if let Some(quota) = &self.quota_placement {
                digest.update(b"rpool-frozen-placement-v1\0");
                digest.update(quota.fingerprint().as_bytes());
            }
            return Ok(digest.finalize().to_hex().to_string());
        }
        let config = self
            .context
            .config_dump(self.reader().operation_context())?;
        let mut digest = blake3::Hasher::new();
        digest.update(b"rpool-backup-resume-v1\0");
        digest.update(run_id.as_bytes());
        digest.update(format!("{:?}", self.options).as_bytes());
        digest.update(&serde_json::to_vec(&config)?);
        Ok(digest.finalize().to_hex().to_string())
    }

    /// Install reservations only in this private archive writer.
    pub fn with_reservations(mut self, receipts: super::receipts::Receipts) -> Self {
        self.storage = if self.bindings.is_some() {
            let lookup = receipts.clone();
            self.storage.with_dispatch_journal(
                Arc::new(move |address, size, hash| lookup.has_dispatch(address, size, hash)),
                Arc::new(move |address, size, hash| receipts.claim(address, size, hash)),
            )
        } else {
            self.storage
                .with_write_reservations(Arc::new(move |address, size, hash| {
                    receipts.claim(address, size, hash)
                }))
        };
        self
    }

    /// Finish the exact already prepared manifest, or prepare it with the usual upload path.
    pub fn put_resumable(&self, input: &Path, id: &str, size: u64, hash: &str) -> Result<()> {
        super::transfer::checkpoint(self.cancel)?;
        let saved = crate::utils::append_suffix(input, ".rpool.json");
        match std::fs::symlink_metadata(&saved) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => self.put(input, id),
            Err(error) => Err(error.into()),
            Ok(meta) => {
                ensure!(
                    meta.file_type().is_file(),
                    "invalid backup manifest journal"
                );
                let manifest: Manifest = crate::utils::read_json(&saved)?;
                crate::manifest::validate_manifest(&manifest)?;
                ensure!(
                    manifest.archive_id == id
                        && manifest.original_name == id
                        && manifest.original_size == size,
                    "backup manifest journal does not match frozen file"
                );
                self.check_manifest(&manifest)?;
                if self.bindings.is_some() {
                    self.check_frozen_plan(input, &manifest)?;
                }
                ensure!(
                    self.reusable(&manifest, hash)?,
                    "previously prepared backup data cannot be proved; no rewrite sent"
                );
                let targets = crate::manifest::publication_remotes(
                    &manifest,
                    &self.options.remotes,
                    self.options.placement,
                );
                super::transfer::checkpoint(self.cancel)?;
                crate::manifest::replicate_manifest_with_storage(
                    &self.storage,
                    &manifest,
                    &targets,
                    1,
                )?;
                Ok(())
            }
        }
    }

    /// The finalized manifest must still be the exact previously planned wire layout.
    fn check_frozen_plan(&self, input: &Path, manifest: &Manifest) -> Result<()> {
        let path = crate::utils::append_suffix(input, ".rpool.upload.json");
        ensure!(
            std::fs::symlink_metadata(&path)?.file_type().is_file(),
            "invalid fixed backup plan file"
        );
        let plan: UploadPlan = crate::utils::read_json(&path)?;
        crate::planning::validate_fixed_plan(&plan)?;
        ensure!(
            plan.archive_id == manifest.archive_id
                && plan.source_size == manifest.original_size
                && plan.shard_size == manifest.shard_size
                && plan.coding == manifest.coding
                && plan.remotes == self.options.remotes
                && plan.placement == self.options.placement
                && plan.shards.len() == manifest.shards.len(),
            "frozen backup manifest differs from its upload plan"
        );
        for (planned, saved) in plan.shards.iter().zip(&manifest.shards) {
            ensure!(
                planned.index == saved.index
                    && planned.remote == saved.remote
                    && planned.object == saved.object
                    && planned.offset == saved.offset
                    && planned.size == saved.size
                    && planned.kind == saved.kind
                    && planned.group == saved.group
                    && planned.slot == saved.slot,
                "frozen backup manifest shard differs from its upload plan"
            );
        }
        Ok(())
    }

    /// The existing put path also guards every write; fail before scanning or staging.
    pub fn check_destinations(&self) -> Result<()> {
        for remote in &self.options.remotes {
            self.storage.ensure_destination(remote)?;
        }
        Ok(())
    }

    /// Upload a sealed, private image with a random archive identity.
    pub fn put(&self, input: &Path, id: &str) -> Result<()> {
        let options = &self.options;
        if let Some(quota) = &self.quota_placement {
            let fixed = |remotes: &[String], specs: &[PhysicalSpec]| {
                quota.assign(self.reader(), remotes, specs)
            };
            return crate::commands::put_sealed_with_fixed_placement(
                &self.storage,
                self.rclone,
                input,
                options.remotes.clone(),
                options.shard_mib,
                options.workers,
                options.placement,
                self.attempts(),
                options.data_shards,
                options.parity_shards,
                id.to_owned(),
                options.pool_name.clone(),
                &fixed,
            );
        }
        crate::commands::put_sealed_with_storage(
            &self.storage,
            self.rclone,
            input,
            options.remotes.clone(),
            options.shard_mib,
            options.workers,
            options.placement,
            self.attempts(),
            options.data_shards,
            options.parity_shards,
            Some(id.to_owned()),
            options.pool_name.clone(),
        )
    }

    /// Hydrate a scoped manifest into a private staging file using the normal shard verifier.
    pub fn get(&self, manifest: &Manifest, output: &Path) -> Result<()> {
        super::transfer::checkpoint(self.cancel)?;
        self.check_manifest(manifest)?;
        crate::commands::get_manifest_with_storage(
            self.reader(),
            manifest,
            output,
            self.options.workers,
            self.attempts(),
        )
    }

    /// Prove the exact file bytes and protection shards before sharing this archive.
    pub fn reusable(&self, manifest: &Manifest, expected_hash: &str) -> Result<bool> {
        let mut hash = blake3::Hasher::new();
        for shard in &manifest.shards {
            super::transfer::checkpoint(self.cancel)?;
            let result = match shard.kind {
                crate::models::ShardKind::Data => self.reader().verified_read(shard, &mut hash),
                crate::models::ShardKind::Parity => self.reader().verify_unchanged(shard),
            };
            match result {
                Ok(()) => {}
                Err(error) if crate::storage::reader::is_recoverable_loss(&error) => {
                    return Ok(false)
                }
                Err(error) => return Err(error),
            }
        }
        Ok(hash.finalize().to_hex().as_str() == expected_hash)
    }

    /// Query first-level names only, never a recursive data-shard listing.
    pub fn catalog(&self, job: &str, strict: bool) -> Result<Catalog> {
        let mut locations: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        let mut failures = Vec::new();
        let mut listed = 0;
        for remote in &self.options.remotes {
            super::transfer::checkpoint(self.cancel)?;
            let items = if self.bindings.is_some() {
                self.reader().fixed_root_directories(remote)
            } else {
                match self.context.capture(
                    self.reader().operation_context(),
                    &["lsf", "--dirs-only", "--", remote],
                ) {
                    Ok(raw) => String::from_utf8(raw)
                        .context("invalid archive root listing")
                        .map(|s| {
                            s.lines()
                                .filter_map(|line| line.strip_suffix('/').map(str::to_owned))
                                .collect()
                        }),
                    Err(error) if error.kind() == StorageErrorKind::NotFound => Ok(Vec::new()),
                    Err(error) => Err(error.into()),
                }
            };
            match items {
                Ok(items) => {
                    listed += 1;
                    for name in items {
                        if model::snapshot_id(job, &name) || moved_id(&name) {
                            locations.entry(name).or_default().push(remote);
                        }
                    }
                }
                Err(error) => failures.push(format!("{remote}: {error:#}")),
            }
        }
        ensure!(
            listed > 0 && (!strict || failures.is_empty()),
            "cannot establish the backup catalog: {}",
            failures.join("; ")
        );
        if self.cancel.is_none() {
            for failure in failures {
                eprintln!("[backup] incomplete catalog: {failure}");
            }
        }
        let mut catalog = Catalog::default();
        for (physical_id, roots) in locations {
            let direct = model::snapshot_id(job, &physical_id);
            let result = self.find_manifest(&physical_id, roots.into_iter(), |manifest| {
                let name = &manifest.original_name;
                if direct {
                    ensure!(name == &physical_id, "snapshot archive identity mismatch");
                }
                if model::snapshot_id(job, name) {
                    self.check_index(manifest)?;
                }
                Ok(())
            });
            let manifest = match result {
                Ok(Some(manifest)) => manifest,
                Ok(None) => continue,
                Err(error) if strict => return Err(error),
                Err(error) => {
                    if self.cancel.is_none() {
                        eprintln!("[backup] incomplete catalog: {error:#}");
                    }
                    continue;
                }
            };
            let name = manifest.original_name.clone();
            if model::snapshot_id(job, &name) {
                catalog.indices.entry(name).or_default().push(manifest);
            } else if !direct && model::blob_id(&name) {
                catalog.moved_blobs.entry(name).or_default().push(manifest);
            }
        }
        Ok(catalog)
    }

    /// Exact restore can access a snapshot even when the pool directory cannot be listed.
    pub fn direct_index(&self, id: &str) -> Result<Option<Manifest>> {
        self.find_manifest(
            id,
            self.options.remotes.iter().map(String::as_str),
            |manifest| {
                ensure!(
                    manifest.original_name == id,
                    "snapshot archive identity mismatch"
                );
                self.check_index(manifest)
            },
        )
    }

    /// Load the original blob, validating identity, size and pool scope on each replica.
    pub fn direct_blob(&self, id: &str, size: u64) -> Result<Option<Manifest>> {
        self.find_manifest(
            id,
            self.options.remotes.iter().map(String::as_str),
            |manifest| self.check_blob(manifest, id, size),
        )
    }

    /// Return candidates discovered by scan after a physical relocation.
    pub fn moved_blobs<'b>(&self, catalog: &'b Catalog, id: &str, size: u64) -> Vec<&'b Manifest> {
        catalog
            .moved_blobs
            .get(id)
            .into_iter()
            .flatten()
            .filter(|manifest| self.check_blob(manifest, id, size).is_ok())
            .collect()
    }

    /// Validate a backup index replica's scope and maximum size.
    fn check_index(&self, manifest: &Manifest) -> Result<()> {
        ensure!(
            (1..=INDEX_LIMIT).contains(&manifest.original_size),
            "backed-up index exceeds size limit"
        );
        self.check_manifest(manifest)
    }

    /// Validate a backup data replica against the snapshot's reference.
    fn check_blob(&self, manifest: &Manifest, id: &str, size: u64) -> Result<()> {
        ensure!(
            manifest.original_name == id && manifest.original_size == size,
            "backup blob identity or size mismatch"
        );
        self.check_manifest(manifest)
    }

    /// The first semantically valid replica wins. Failed reads never prove absence.
    fn find_manifest<'b>(
        &self,
        physical_id: &str,
        roots: impl Iterator<Item = &'b str>,
        check: impl Fn(&Manifest) -> Result<()>,
    ) -> Result<Option<Manifest>> {
        let mut errors = Vec::new();
        for root in roots {
            super::transfer::checkpoint(self.cancel)?;
            let address = remote_join(root, &format!("{physical_id}/manifest.json"));
            match self.reader().read_optional_metadata(&address) {
                Ok(Some(bytes)) => {
                    let parsed = serde_json::from_slice::<Manifest>(&bytes)
                        .map_err(anyhow::Error::from)
                        .and_then(|manifest| {
                            crate::manifest::validate_manifest(&manifest)?;
                            ensure!(
                                manifest.archive_id == physical_id,
                                "physical archive id mismatch"
                            );
                            check(&manifest)?;
                            Ok(manifest)
                        });
                    match parsed {
                        Ok(manifest) => return Ok(Some(manifest)),
                        Err(error) => errors.push(format!("{address}: {error:#}")),
                    }
                }
                Ok(None) => {}
                Err(error) => errors.push(format!("{address}: {error:#}")),
            }
        }
        if !errors.is_empty() {
            return Err(anyhow!(
                "could not read archive {physical_id}: {}",
                errors.join("; ")
            ));
        }
        Ok(None)
    }

    /// Scope every read to ordinary v2 shards of this archive on the selected pool's roots.
    fn check_manifest(&self, manifest: &Manifest) -> Result<()> {
        ensure!(
            manifest.version == 2 && manifest.shared.is_none(),
            "unsupported backup archive layout"
        );
        let prefix = format!("{}/", manifest.archive_id);
        let mut paths = BTreeSet::new();
        for shard in &manifest.shards {
            ensure!(
                paths.insert(&shard.object),
                "duplicate backup archive shard address"
            );
            ensure!(
                self.options.remotes.iter().any(|root| {
                    relative_remote_object(root, &shard.object)
                        .ok()
                        .is_some_and(|path| {
                            path.starts_with(&prefix)
                                && path.split('/').all(|p| {
                                    !p.is_empty()
                                        && p != "."
                                        && p != ".."
                                        && !p.contains(['\\', ':'])
                                })
                        })
                }),
                "backup shard is outside its selected pool archive"
            );
        }
        Ok(())
    }

    /// Reader used by the normal crypto/storage layer and this archive catalog.
    fn reader(&self) -> &StorageReader {
        self.storage.reader()
    }
}

/// The relocation path preserves original_name and issues a new physical id.
fn moved_id(id: &str) -> bool {
    id.strip_prefix("migrate-").is_some_and(|tail| {
        tail.len() == 24
            && tail
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
