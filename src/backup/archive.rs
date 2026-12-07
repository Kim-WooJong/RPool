//! Backup data uses ordinary verified RPool archives, never the drive namespace.
use super::model::{self, INDEX_LIMIT};
use crate::models::{Manifest, ResolvedPutOptions};
use crate::storage::{
    error::StorageErrorKind, rclone::RcloneContext, reader::StorageReader, writer::StorageWriter,
};
use crate::utils::{relative_remote_object, remote_join};
use anyhow::{anyhow, ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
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
        })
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
        crate::commands::put_sealed_with_storage(
            &self.storage,
            self.rclone,
            input,
            options.remotes.clone(),
            options.shard_mib,
            options.workers,
            options.placement,
            options.retries,
            options.data_shards,
            options.parity_shards,
            Some(id.to_owned()),
            options.pool_name.clone(),
        )
    }

    /// Hydrate a scoped manifest into a private staging file using the normal shard verifier.
    pub fn get(&self, manifest: &Manifest, output: &Path) -> Result<()> {
        self.check_manifest(manifest)?;
        crate::commands::get_manifest_with_storage(
            self.reader(),
            manifest,
            output,
            self.options.workers,
            self.options.retries,
        )
    }

    /// Prove the exact file bytes and protection shards before sharing this archive.
    pub fn reusable(&self, manifest: &Manifest, expected_hash: &str) -> Result<bool> {
        let mut hash = blake3::Hasher::new();
        for shard in &manifest.shards {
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
            let items = match self.context.capture(
                self.reader().operation_context(),
                &["lsf", "--dirs-only", "--", remote],
            ) {
                Ok(raw) => String::from_utf8(raw).context("invalid archive root listing"),
                Err(error) if error.kind() == StorageErrorKind::NotFound => Ok(String::new()),
                Err(error) => Err(error.into()),
            };
            match items {
                Ok(items) => {
                    listed += 1;
                    for name in items.lines().filter_map(|line| line.strip_suffix('/')) {
                        if model::snapshot_id(job, name) || moved_id(name) {
                            locations.entry(name.to_owned()).or_default().push(remote);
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
        for failure in failures {
            eprintln!("[backup] incomplete catalog: {failure}");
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
                    eprintln!("[backup] incomplete catalog: {error:#}");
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
