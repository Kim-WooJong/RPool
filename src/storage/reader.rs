//! Backend-neutral verified read service. Manifest strings are lookup keys only;
//! runtime bindings never alter or enter the persisted manifest representation.
use super::error::{StorageError, StorageErrorKind};
use super::rclone::{RcloneBackend, RcloneContext};
use super::reference::{BackendId, ObjectKey, ObjectRef};
use super::registry::BackendRegistry;
use super::traits::{ObjectMetadata, OperationContext, ReadRange, StorageBackend};
use super::verified::Fingerprint;
use crate::prelude::*;
use crate::utils::write_all_at;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

mod mount;

/// Live byte progress of one staged shard download, shared with the hedged
/// restore in `commands::get_hedged` to decide when to start a backup read.
pub(crate) struct ReadProgress {
    /// When the download started; times below are relative to it.
    started: Instant,
    /// Bytes delivered so far.
    bytes: AtomicU64,
    /// Milliseconds after `started` of the last delivered bytes (0 = none yet).
    updated_ms: AtomicU64,
}
impl ReadProgress {
    /// Progress of a download starting now.
    pub(crate) fn new() -> Self {
        Self {
            started: Instant::now(),
            bytes: AtomicU64::new(0),
            updated_ms: AtomicU64::new(0),
        }
    }
    /// Time since the download started.
    pub(crate) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
    /// True when no bytes arrived for at least `delay`.
    pub(crate) fn stalled(&self, delay: Duration) -> bool {
        self.elapsed().saturating_sub(Duration::from_millis(
            self.updated_ms.load(Ordering::Acquire),
        )) >= delay
    }
    /// True when idle for `delay`, or when the observed rate projects the remaining
    /// bytes of a `size`-byte shard to need more than `delay`.
    pub(crate) fn slow(&self, size: u64, delay: Duration) -> bool {
        let elapsed = self.elapsed();
        let idle = elapsed.saturating_sub(Duration::from_millis(
            self.updated_ms.load(Ordering::Acquire),
        ));
        let bytes = self.bytes.load(Ordering::Acquire);
        idle >= delay
            || (elapsed >= delay
                && bytes > 0
                && bytes < size
                && elapsed.as_secs_f64() * (size - bytes) as f64 / bytes as f64
                    > delay.as_secs_f64())
    }
    /// Records `bytes` delivered (ignored when 0).
    fn update(&self, bytes: usize) {
        if bytes != 0 {
            self.bytes.fetch_add(bytes as u64, Ordering::Release);
            self.updated_ms.store(
                self.started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                Ordering::Release,
            );
        }
    }
}

/// Largest metadata object (manifest, replica) [`StorageReader::read_metadata`] accepts: 64 MiB.
const METADATA_LIMIT: usize = 64 * 1024 * 1024;
/// Raw address -> backend bindings, created lazily for legacy rclone addresses.
struct Routes {
    /// Backends that serve the bound objects.
    registry: BackendRegistry,
    /// Raw address (as stored in manifests) -> backend and key.
    bindings: BTreeMap<String, ObjectRef>,
}

/// Verified, read-only access to shards and metadata objects by their raw
/// manifest address. Used by restore (`commands::get`), scan/repair, manifest
/// loading and, inside `StorageWriter`, for post-upload verification.
pub(crate) struct StorageReader {
    /// Present only for the data-plane reader of a running virtual drive.
    mount: Option<Arc<crate::monitor::performance::Meter>>,
    /// Bindings; locked only while resolving an address.
    routes: Mutex<Routes>,
    /// rclone context that resolves unbound addresses (`None` = registry-only, tests).
    legacy: Option<RcloneContext>,
    /// Exact alias table for a strict candidate; no rclone fallback.
    fixed: Option<BTreeMap<String, Arc<dyn StorageBackend>>>,
    /// Cancellation/deadline applied to every read of this reader.
    context: OperationContext,
    /// Remote aliases that must never be read (recovery around a failed account).
    excluded_remotes: BTreeSet<String>,
}

/// True for errors that prove the object is gone or damaged (not found, corrupt),
/// as opposed to outages. Used by the upload journal and `StorageWriter`.
pub(crate) fn is_recoverable_loss(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<StorageError>().map(StorageError::kind),
        Some(StorageErrorKind::NotFound | StorageErrorKind::CorruptData)
    )
}

/// Read-only availability policy. Never use this to authorize a mutation or
/// invalidate an upload journal: a network outage is not evidence of data loss.
pub(crate) fn is_restore_unavailable(error: &anyhow::Error) -> bool {
    is_recoverable_loss(error)
        || matches!(
            error.downcast_ref::<StorageError>().map(StorageError::kind),
            Some(
                StorageErrorKind::Timeout
                    | StorageErrorKind::ReadExcluded
                    | StorageErrorKind::TransientIo
                    | StorageErrorKind::RateLimited
            )
        )
}

/// Stat-based identity of an object, used by `storage::verified` to tell whether it changed.
fn fingerprint(metadata: &ObjectMetadata) -> Fingerprint {
    Fingerprint {
        size: metadata.size,
        modified: metadata.modified.clone(),
        version: metadata.version.clone(),
    }
}

/// A [`StorageError::CorruptData`] with the found and expected descriptions.
fn corrupt(found: impl Into<String>, expected: impl Into<String>) -> StorageError {
    StorageError::CorruptData {
        found: found.into(),
        expected: expected.into(),
    }
}

impl StorageReader {
    /// Reader that resolves every address through rclone with the inherited config, no deadline.
    pub(crate) fn rclone(executable: &str) -> Self {
        Self::with_rclone_context(RcloneContext::inherited(executable))
    }
    /// Explicit, read-only recovery policy. Names are remote aliases, never
    /// remote paths. The deadline bounds this reader's entire recovery attempt;
    /// create a fresh reader for each independently resumable file.
    pub(crate) fn rclone_with_excluded_remotes(
        executable: &str,
        excluded: &BTreeSet<String>,
    ) -> Result<Self> {
        validate_excluded_remotes(excluded)?;
        let mut reader = Self::rclone(executable);
        reader.excluded_remotes = excluded.clone();
        reader.context = OperationContext::with_deadline(Instant::now() + Duration::from_secs(120));
        Ok(reader)
    }
    /// The same reader with every read failing with `Timeout` after `deadline`
    /// (bounded metadata checks, e.g. the migration journal before mounting).
    pub(crate) fn with_deadline(mut self, deadline: Instant) -> Self {
        self.context = OperationContext::with_deadline(deadline);
        self
    }
    /// Reader over an explicit rclone context (used by `StorageWriter` and tests).
    pub(crate) fn with_rclone_context(context: RcloneContext) -> Self {
        Self {
            mount: None,
            routes: Mutex::new(Routes {
                registry: BackendRegistry::new(),
                bindings: BTreeMap::new(),
            }),
            legacy: Some(context),
            fixed: None,
            context: OperationContext::none(),
            excluded_remotes: BTreeSet::new(),
        }
    }
    #[cfg(test)]
    pub(crate) fn from_registry(
        registry: BackendRegistry,
        bindings: BTreeMap<String, ObjectRef>,
        context: OperationContext,
    ) -> Self {
        Self {
            mount: None,
            routes: Mutex::new(Routes { registry, bindings }),
            legacy: None,
            fixed: None,
            context,
            excluded_remotes: BTreeSet::new(),
        }
    }
    /// Freeze the logical alias table for a conditional backup publisher.
    pub(crate) fn with_fixed_routes(
        fixed: BTreeMap<String, Arc<dyn StorageBackend>>,
    ) -> Result<Self> {
        anyhow::ensure!(
            !fixed.is_empty()
                && fixed.iter().all(|(alias, backend)| {
                    !alias.is_empty()
                        && !alias.contains([':', '/', '\\'])
                        && backend.capabilities().conditional_create
                            == super::capabilities::Capability::Supported
                }),
            "strict backup has an unsupported or invalid destination"
        );
        Ok(Self {
            mount: None,
            routes: Mutex::new(Routes {
                registry: BackendRegistry::new(),
                bindings: BTreeMap::new(),
            }),
            legacy: None,
            fixed: Some(fixed),
            context: OperationContext::none(),
            excluded_remotes: BTreeSet::new(),
        })
    }

    /// Distinguish a frozen-only reader from all legacy rclone readers.
    pub(super) fn is_frozen(&self) -> bool {
        self.fixed.is_some() && self.legacy.is_none()
    }

    /// First-level directory names from exactly one frozen crypt root.
    pub(crate) fn fixed_root_directories(&self, raw: &str) -> Result<Vec<String>> {
        self.ensure_bound_destination(raw)?;
        let alias = raw
            .strip_suffix(':')
            .context("fixed backup catalog requires a complete root")?;
        let routes = self.fixed.as_ref().context("missing fixed backup routes")?;
        let page = routes[alias].list(&self.context, "", None)?;
        anyhow::ensure!(
            page.next_page.is_none(),
            "incomplete fixed backup directory listing"
        );
        let mut names = BTreeSet::new();
        for entry in page.entries.into_iter().filter(|entry| entry.is_dir) {
            let name = entry.key.as_str();
            anyhow::ensure!(
                !name.contains('/'),
                "fixed backup listing returned a non-child directory"
            );
            anyhow::ensure!(
                names.insert(name.to_owned()),
                "fixed backup listing returned a duplicate directory"
            );
        }
        Ok(names.into_iter().collect())
    }

    /// Physical filesystem `(total, free)` bytes of exactly one frozen root
    /// (`alias:`), answered only by that alias's pinned backend: no rclone
    /// process, configuration callback or legacy fallback. Errors are returned,
    /// never replaced by another destination's answer.
    pub(crate) fn fixed_filesystem_quota(&self, raw: &str) -> Result<(u64, u64)> {
        self.ensure_bound_destination(raw)?;
        let alias = raw
            .strip_suffix(':')
            .context("fixed backup quota requires a complete root")?;
        let backend = self
            .fixed
            .as_ref()
            .and_then(|routes| routes.get(alias))
            .context("destination is not in the fixed backup routes")?;
        Ok(backend.fixed_filesystem_quota(&self.context)?)
    }

    /// Strict backup can issue I/O only for a pre-qualified alias.
    pub(super) fn ensure_bound_destination(&self, raw: &str) -> Result<()> {
        anyhow::ensure!(
            raw.split_once(':').is_some_and(|(alias, key)| {
                self.fixed
                    .as_ref()
                    .is_some_and(|routes| routes.contains_key(alias))
                    && (key.is_empty() || ObjectKey::new(key).is_ok())
            }),
            "destination is not in the fixed backup routes"
        );
        Ok(())
    }

    /// Maps a raw address to its backend and key, binding unknown addresses to a
    /// legacy rclone backend on first use. Excluded remotes fail with `ReadExcluded`
    /// before any lookup or I/O.
    pub(super) fn resolve(&self, raw: &str) -> Result<(Arc<dyn StorageBackend>, ObjectKey)> {
        // Check before route lookup, backend construction, or any remote I/O.
        // Match the complete alias, not a path prefix or a similar alias.
        if let Some((remote, _)) = raw.split_once(':') {
            if self.excluded_remotes.contains(remote) {
                return Err(StorageError::ReadExcluded {
                    remote: remote.into(),
                }
                .into());
            }
        }
        if let Some(routes) = &self.fixed {
            self.ensure_bound_destination(raw)?;
            let (alias, key) = raw.split_once(':').expect("validated fixed route");
            return Ok((routes[alias].clone(), ObjectKey::new(key)?));
        }
        let mut routes = self.routes.lock().map_err(|_| StorageError::Other {
            detail: "read route lock poisoned".into(),
        })?;
        if !routes.bindings.contains_key(raw) {
            let context = self
                .legacy
                .as_ref()
                .ok_or_else(|| StorageError::invalid_input("unbound read address"))?;
            // In-flight transfers hold their own Arcs. Do not retain every
            // object ever visited in this drive's long-lived reader.
            if self.mount.is_some() && routes.bindings.len() >= 64 {
                routes.bindings.clear();
                routes.registry = BackendRegistry::new();
            }
            let id = BackendId::new(format!("legacy-read-{}", routes.bindings.len()))?;
            let key = ObjectKey::new("legacy-object")?;
            let backend = Arc::new(RcloneBackend::for_legacy_object(
                id.clone(),
                context.clone(),
                raw.to_owned(),
            ));
            routes.registry.register(backend)?;
            routes
                .bindings
                .insert(raw.to_owned(), ObjectRef::new(id, key));
        }
        let reference = routes.bindings.get(raw).expect("binding inserted");
        Ok((
            routes
                .registry
                .resolve(reference)
                .map_err(|_| StorageError::invalid_input("read backend is not registered"))?
                .clone(),
            reference.key().clone(),
        ))
    }
    /// Cancellation/deadline of this reader.
    pub(crate) fn operation_context(&self) -> &OperationContext {
        &self.context
    }
    /// The rclone context behind legacy addresses, if any (used by `StorageWriter`/`upload_session`).
    pub(super) fn legacy_context(&self) -> Option<&RcloneContext> {
        self.legacy.as_ref()
    }
    /// Stats an object; a directory is an error.
    pub(crate) fn stat(&self, raw: &str) -> Result<ObjectMetadata> {
        let (backend, key) = self.resolve(raw)?;
        let metadata = backend.stat(&self.context, &key)?;
        if metadata.is_dir {
            return Err(StorageError::invalid_input("expected object, found directory").into());
        }
        Ok(metadata)
    }
    /// Reads a whole metadata object (at most [`METADATA_LIMIT`]) and checks its
    /// length against the stat size. Used by manifest load/recover/replica checks.
    pub(crate) fn read_metadata(&self, raw: &str) -> Result<Vec<u8>> {
        self.read_metadata_bounded(raw, METADATA_LIMIT)
    }
    /// The same stat/length-checked read with a tighter caller budget. The
    /// limit cannot exceed the global metadata bound; cancellation and the
    /// reader deadline apply unchanged to both stat and body reads.
    pub(crate) fn read_metadata_bounded(&self, raw: &str, limit: usize) -> Result<Vec<u8>> {
        let limit = limit.min(METADATA_LIMIT);
        let (backend, key) = self.resolve(raw)?;
        let metadata = backend.stat(&self.context, &key)?;
        self.read_metadata_body(backend.as_ref(), &key, metadata, limit)
    }

    /// Immutable metadata: only a definite initial NotFound permits creation.
    /// Keep the same stat for the bounded body read; a lost body is an error.
    pub(crate) fn shared_record_exists(&self, raw: &str, expected: &[u8]) -> Result<bool> {
        anyhow::ensure!(expected.len() <= METADATA_LIMIT, "oversized shared record");
        let (backend, key) = self.resolve(raw)?;
        let metadata = match backend.stat(&self.context, &key) {
            Ok(meta) => meta,
            Err(e) if e.kind() == StorageErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        if metadata.is_dir
            || metadata.size != expected.len() as u64
            || self.read_metadata_body(backend.as_ref(), &key, metadata, expected.len())?
                != expected
        {
            bail!("existing shared event differs; refusing overwrite");
        }
        Ok(true)
    }

    /// Only an absent object at the start of the read is optional. A failed
    /// body read after a successful stat cannot establish absence.
    pub(crate) fn read_optional_metadata(&self, raw: &str) -> Result<Option<Vec<u8>>> {
        let (backend, key) = self.resolve(raw)?;
        match backend.stat(&self.context, &key) {
            Ok(metadata) => self
                .read_metadata_body(backend.as_ref(), &key, metadata, METADATA_LIMIT)
                .map(Some),
            Err(error) if error.kind() == StorageErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn read_metadata_body(
        &self,
        backend: &dyn StorageBackend,
        key: &ObjectKey,
        metadata: ObjectMetadata,
        limit: usize,
    ) -> Result<Vec<u8>> {
        if metadata.is_dir || metadata.size > limit as u64 {
            return Err(StorageError::invalid_input(
                "metadata object exceeds bounds or is a directory",
            )
            .into());
        }
        let bytes = backend.read_all(&self.context, key, Some(limit + 1))?;
        if bytes.len() > limit {
            return Err(StorageError::invalid_input("metadata object exceeds bounds").into());
        }
        if bytes.len() as u64 != metadata.size {
            return Err(corrupt(bytes.len().to_string(), metadata.size.to_string()).into());
        }
        Ok(bytes)
    }
    /// Always reads the whole object when `full` (never trusts memory); a
    /// successful full read is remembered for `verify_unchanged`.
    pub(crate) fn verify(&self, shard: &Shard, full: bool) -> Result<()> {
        let metadata = self.stat(&shard.object)?;
        let size = metadata.size;
        if size != shard.size {
            self.forget_verified(&shard.object);
            return Err(corrupt(format!("size:{size}"), format!("size:{}", shard.size)).into());
        }
        if full {
            match self.verified_route() {
                Some(route) => self.full_read_recorded(&route, shard, fingerprint(&metadata))?,
                None => self.verified_read(shard, &mut std::io::sink())?,
            }
        }
        Ok(())
    }
    /// Full verification that may reuse a full verified read made earlier in
    /// this process, when the object's stat fingerprint has not changed since
    /// (see `storage::verified`). Still stats the object every time. Use it only
    /// to re-confirm objects this process already uploaded or checked; explicit
    /// verify/scrub/repair keep using `verify(shard, true)`.
    pub(crate) fn verify_unchanged(&self, shard: &Shard) -> Result<()> {
        let route = self.verified_route();
        let metadata = self.stat(&shard.object)?;
        if metadata.size != shard.size {
            if let Some(route) = &route {
                super::verified::forget(route, &shard.object);
            }
            return Err(corrupt(
                format!("size:{}", metadata.size),
                format!("size:{}", shard.size),
            )
            .into());
        }
        let Some(route) = route else {
            return self.verified_read(shard, &mut std::io::sink());
        };
        let fingerprint = fingerprint(&metadata);
        if super::verified::unchanged(&route, shard, &fingerprint) {
            return Ok(());
        }
        self.full_read_recorded(&route, shard, fingerprint)
    }
    /// Forgets any in-process proof for `object` (it is about to change).
    pub(crate) fn forget_verified(&self, object: &str) {
        if let Some(route) = self.verified_route() {
            super::verified::forget(&route, object);
        }
    }
    /// Full verified read; records the proof on success and forgets it on failure.
    fn full_read_recorded(&self, route: &str, shard: &Shard, seen: Fingerprint) -> Result<()> {
        match self.verified_read(shard, &mut std::io::sink()) {
            Ok(()) => {
                super::verified::record(route, shard, seen);
                Ok(())
            }
            Err(error) => {
                super::verified::forget(route, &shard.object);
                Err(error)
            }
        }
    }
    /// Records an upload the provider's hash already proved (see
    /// `stored_hash`): the object is stat'ed (size must match) and remembered
    /// as verified, so the post-upload re-check only stats it.
    pub(crate) fn record_hash_verified(&self, shard: &Shard) -> Result<()> {
        let metadata = self.stat(&shard.object)?;
        if metadata.size != shard.size {
            self.forget_verified(&shard.object);
            return Err(corrupt(
                format!("size:{}", metadata.size),
                format!("size:{}", shard.size),
            )
            .into());
        }
        if let Some(route) = self.verified_route() {
            super::verified::record(&route, shard, fingerprint(&metadata));
        }
        Ok(())
    }
    /// Only rclone-addressed readers take part: their addresses are stable
    /// names under one rclone config.
    fn verified_route(&self) -> Option<String> {
        self.legacy.as_ref().map(RcloneContext::route_identity)
    }
    /// Checks one shard without failing: size mismatch, missing, corrupt or other
    /// error as a [`Probe`]; `full` adds a verified read. Used by scan and status.
    pub(crate) fn probe(&self, shard: &Shard, full: bool) -> Probe {
        match self.stat(&shard.object) {
            Ok(metadata) if metadata.size != shard.size => Probe::BadSize {
                found: metadata.size,
                expected: shard.size,
            },
            Ok(_) if !full => Probe::Ok,
            Ok(_) => match self.verified_read(shard, &mut std::io::sink()) {
                Ok(()) => Probe::Ok,
                Err(error) => probe_error(error),
            },
            Err(error) => probe_error(error),
        }
    }
    /// Reads the whole shard into `sink`, checking exact size and BLAKE3 against the manifest.
    pub(crate) fn verified_read(&self, shard: &Shard, sink: &mut dyn Write) -> Result<()> {
        self.verified_read_context(shard, sink, &self.context, None)
    }
    /// Unverified read of `[offset, offset + length)` of a shard, for interactive
    /// reads far from where its full download stands (seeks). The bytes are not
    /// BLAKE3-checked here: pool remotes are rclone crypt remotes, which
    /// authenticate every 64 KiB block, and the shard's full download still
    /// verifies it before it enters the cache. Fails unless exactly `length`
    /// bytes arrive. Retries retriable errors up to `retries` times.
    pub(crate) fn read_range(
        &self,
        shard: &Shard,
        offset: u64,
        length: u64,
        retries: u32,
    ) -> Result<Vec<u8>> {
        let end = offset
            .checked_add(length)
            .filter(|end| *end <= shard.size)
            .ok_or_else(|| StorageError::invalid_input("shard range outside the shard"))?;
        let capacity = usize::try_from(end - offset)
            .map_err(|_| StorageError::invalid_input("shard range too large"))?;
        for attempt in 1..=retries.max(1) {
            check_read_context(&self.context)?;
            let (backend, key) = self.resolve(&shard.object)?;
            let mut bytes = Vec::with_capacity(capacity);
            let result = backend.read(
                &self.context,
                &key,
                &ReadRange::new(offset, length)?,
                &mut bytes,
            );
            match result {
                Ok(receipt) if receipt.bytes_read == length && bytes.len() as u64 == length => {
                    return Ok(bytes);
                }
                Ok(receipt) => {
                    return Err(corrupt(
                        format!("range bytes:{}", receipt.bytes_read),
                        format!("range bytes:{length}"),
                    )
                    .into())
                }
                Err(error) if error.is_retriable() && attempt < retries.max(1) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        unreachable!()
    }
    /// Verified read of a shard into a new file at `path` with its own context and
    /// progress (deleted on failure). Used by the hedged restore.
    pub(crate) fn download_staged(
        &self,
        shard: &Shard,
        path: &Path,
        context: &OperationContext,
        progress: &ReadProgress,
    ) -> Result<()> {
        let mut file = File::create(path)?;
        let result = self.verified_read_context(shard, &mut file, context, Some(progress));
        drop(file);
        if result.is_err() {
            let _ = fs::remove_file(path);
        }
        result
    }
    /// Core verified read: reads one byte past the expected size to detect oversized
    /// objects, hashes while writing to `sink`, and maps size/hash mismatch to
    /// corrupt data and local sink failures to a distinct error.
    fn verified_read_context(
        &self,
        shard: &Shard,
        sink: &mut dyn Write,
        context: &OperationContext,
        progress: Option<&ReadProgress>,
    ) -> Result<()> {
        check_read_context(context)?;
        match self.performance() {
            Some(meter) => meter.attempt(shard, crate::monitor::performance::Route::Rclone, || {
                self.verify_stream(shard, sink, context, progress)
            }),
            None => self.verify_stream(shard, sink, context, progress),
        }
    }
    fn verify_stream(
        &self, shard: &Shard, sink: &mut dyn Write, context: &OperationContext,
        progress: Option<&ReadProgress>,
    ) -> Result<()> {
        let (backend, key) = self.resolve(&shard.object)?;
        let length = shard
            .size
            .checked_add(1)
            .ok_or_else(|| StorageError::invalid_input("shard verification range overflow"))?;
        let mut verified = VerifiedSink {
            sink,
            hash: Hasher::new(),
            count: 0,
            size: shard.size,
            overflow: false,
            local_error: false,
            sink_cancelled: false,
            progress,
            context,
        };
        let result = backend.read(context, &key, &ReadRange::new(0, length)?, &mut verified);
        if verified.overflow {
            return Err(corrupt("oversized object", format!("size:{}", shard.size)).into());
        }
        if verified.local_error {
            return Err(StorageError::Other {
                detail: "local restore output write failed".into(),
            }
            .into());
        }
        if verified.sink_cancelled
            && result.as_ref().err().is_some_and(|e| {
                matches!(
                    e.kind(),
                    StorageErrorKind::TransientIo
                        | StorageErrorKind::Other
                        | StorageErrorKind::Cancelled
                )
            })
        {
            // Only a cancellation observed by this sink can explain an adapter's
            // generic pipe/sink error. Unrelated fatal adapter errors survive.
            check_read_context(context)?;
        }
        let receipt = result?;
        if verified.count != shard.size || receipt.bytes_read != verified.count {
            return Err(corrupt(
                format!("size:{} receipt:{}", verified.count, receipt.bytes_read),
                format!("size:{}", shard.size),
            )
            .into());
        }
        let hash = verified.hash.finalize().to_hex().to_string();
        if hash != shard.blake3 {
            return Err(corrupt(hash, shard.blake3.clone()).into());
        }
        check_read_context(context)?;
        verified.flush()?;
        Ok(())
    }
    /// Verified read of a shard into `path`, retrying retriable errors up to `retries`
    /// times. `at_offset` writes into an existing file at the shard's offset (restore);
    /// otherwise a new file is created and removed on failure (repair, writer).
    pub(crate) fn download(
        &self,
        shard: &Shard,
        path: &Path,
        retries: u32,
        at_offset: bool,
    ) -> Result<()> {
        for attempt in 1..=retries.max(1) {
            let result = if at_offset {
                let file = OpenOptions::new().read(true).write(true).open(path)?;
                self.verified_read(
                    shard,
                    &mut OffsetSink {
                        file,
                        position: shard.offset,
                    },
                )
            } else {
                let mut file = File::create(path)?;
                let result = self.verified_read(shard, &mut file);
                drop(file);
                if result.is_err() {
                    let _ = fs::remove_file(path);
                }
                result
            };
            match result {
                Ok(()) => return Ok(()),
                Err(error) => {
                    let retryable = error
                        .downcast_ref::<StorageError>()
                        .is_some_and(StorageError::is_retriable);
                    if !retryable || attempt == retries.max(1) {
                        return Err(error);
                    }
                }
            }
        }
        unreachable!()
    }
}

/// Accepts only plain remote aliases (letters, digits, `_-. `, no leading hyphen or surrounding spaces).
fn validate_excluded_remotes(excluded: &BTreeSet<String>) -> Result<()> {
    for remote in excluded {
        if remote.is_empty()
            || remote == "."
            || remote == ".."
            || remote.starts_with('-')
            || remote.trim() != remote
            || !remote
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-. ".contains(&b))
        {
            return Err(StorageError::invalid_input(
                "excluded remote must be an alias using letters, digits, underscore, hyphen, dot, or internal ASCII spaces, without a leading hyphen",
            ).into());
        }
    }
    Ok(())
}

/// Maps a read error to a [`Probe`] (not found -> missing, corrupt -> corrupt, else error text).
fn probe_error(error: anyhow::Error) -> Probe {
    match error.downcast_ref::<StorageError>() {
        Some(StorageError::NotFound { .. }) => Probe::Missing,
        Some(StorageError::CorruptData { found, expected }) => Probe::Corrupt {
            found: found.clone(),
            expected: expected.clone(),
        },
        _ => Probe::Error(format!("{error:#}")),
    }
}
/// Sink of a verified read: forwards bytes, hashes them, and records why a write failed.
struct VerifiedSink<'a> {
    /// Caller's destination.
    sink: &'a mut dyn Write,
    /// BLAKE3 of the bytes forwarded.
    hash: Hasher,
    /// Bytes forwarded so far.
    count: u64,
    /// Expected shard size; more bytes is an overflow.
    size: u64,
    /// The object turned out larger than the shard.
    overflow: bool,
    /// Writing to the caller's sink failed (local problem, not remote).
    local_error: bool,
    /// The write was refused because the context was cancelled or timed out.
    sink_cancelled: bool,
    /// Progress to update, for staged downloads.
    progress: Option<&'a ReadProgress>,
    /// Context checked on every write.
    context: &'a OperationContext,
}
impl Write for VerifiedSink<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.context.is_cancelled() || self.context.deadline_passed() {
            self.sink_cancelled = true;
            return Err(std::io::Error::other("read request cancelled"));
        }
        if bytes.len() as u64 > self.size.saturating_sub(self.count) {
            self.overflow = true;
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "oversized shard",
            ));
        }
        if let Err(error) = self.sink.write_all(bytes) {
            self.local_error = true;
            return Err(error);
        }
        if let Some(progress) = self.progress {
            progress.update(bytes.len());
        }
        self.hash.update(bytes);
        self.count += bytes.len() as u64;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.sink.flush()
    }
}
/// Sink writing at absolute positions of an existing file (restoring a shard in place).
struct OffsetSink {
    /// Output file opened read/write.
    file: File,
    /// Next write position (bytes from the file start).
    position: u64,
}
impl Write for OffsetSink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let next = self
            .position
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "offset overflow")
            })?;
        write_all_at(&self.file, bytes, self.position)
            .map_err(|_| std::io::Error::other("restore output write failed"))?;
        self.position = next;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Fails with `Cancelled` or `Timeout` when `context` was cancelled or its deadline passed.
pub(crate) fn check_read_context(context: &OperationContext) -> Result<()> {
    if context.is_cancelled() {
        return Err(StorageError::Cancelled {
            detail: "read cancelled".into(),
        }
        .into());
    }
    if context.deadline_passed() {
        return Err(StorageError::Timeout {
            detail: "read deadline elapsed".into(),
        }
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod recovery_exclusion_tests {
    use super::*;
    use crate::storage::memory::faults::{Fault, FaultBackend, Operation, Rule};
    use crate::storage::memory::MemoryBackend;
    use crate::storage::traits::WriteOptions;

    #[test]
    fn folder_checkpoint_metadata_is_optional_only_before_a_successful_stat() {
        let id = BackendId::new("metadata-fixture").unwrap();
        let memory = Arc::new(MemoryBackend::new(id.clone()));
        let found = ObjectKey::new("drive-freeze.json").unwrap();
        let absent = ObjectKey::new("drive-adoption.json").unwrap();
        let context = OperationContext::none();
        let bytes = b"fixture";
        memory
            .write(
                &context,
                &found,
                &mut std::io::Cursor::new(bytes),
                &WriteOptions::default(),
            )
            .unwrap();
        let fault = Fault::Error(StorageError::not_found("body disappeared after stat"));
        let backend = Arc::new(
            FaultBackend::new(
                memory,
                vec![Rule {
                    operation: Operation::ReadAll,
                    call: 1,
                    fault,
                }],
            )
            .unwrap(),
        );
        let mut registry = BackendRegistry::new();
        registry.register(backend).unwrap();
        let reader = StorageReader::from_registry(
            registry,
            BTreeMap::from([
                ("freeze".into(), ObjectRef::new(id.clone(), found)),
                ("adoption".into(), ObjectRef::new(id, absent)),
            ]),
            context,
        );
        assert_eq!(reader.read_optional_metadata("adoption").unwrap(), None);
        assert_eq!(reader.stat("freeze").unwrap().size, bytes.len() as u64);
        let error = reader.read_optional_metadata("freeze").unwrap_err();
        assert_eq!(
            error.downcast_ref::<StorageError>().unwrap().kind(),
            StorageErrorKind::NotFound
        );
        assert_eq!(
            reader.read_optional_metadata("freeze").unwrap().as_deref(),
            Some(bytes.as_slice())
        );
    }

    #[test]
    fn exclusion_is_explicit_read_only_and_precedes_route_lookup() {
        let excluded = BTreeSet::from(["failed-crypt".into()]);
        let reader =
            StorageReader::rclone_with_excluded_remotes("never-executed", &excluded).unwrap();
        let error = reader.stat("failed-crypt:archive/shard").unwrap_err();
        assert_eq!(
            error.downcast_ref::<StorageError>().unwrap().kind(),
            StorageErrorKind::ReadExcluded
        );
        assert!(is_restore_unavailable(&error));
        assert!(!is_recoverable_loss(&error));
        assert!(!error.downcast_ref::<StorageError>().unwrap().is_retriable());
        assert!(reader.routes.lock().unwrap().bindings.is_empty());
        assert!(reader.operation_context().deadline().is_some());
        // Similar aliases must not be excluded, and resolution itself does not execute rclone.
        assert!(reader.resolve("failed-crypt-other:archive/shard").is_ok());
        assert!(StorageReader::rclone("never-executed")
            .resolve("failed-crypt:archive/shard")
            .is_ok());
        let auth: anyhow::Error = StorageError::Authentication {
            detail: "synthetic".into(),
        }
        .into();
        assert!(!is_restore_unavailable(&auth));
    }

    #[test]
    fn malformed_exclusion_names_are_rejected() {
        for name in [
            "",
            ".",
            "..",
            "bad:",
            "bad:path",
            "bad/path",
            "bad\\path",
            " bad",
            "bad ",
            "bad\nname",
            "-bad",
            "bad\tname",
            "bad@name",
            "bad\u{a0}name",
        ] {
            let result = StorageReader::rclone_with_excluded_remotes(
                "never-executed",
                &BTreeSet::from([name.into()]),
            );
            assert!(result.is_err(), "accepted {name:?}");
        }
    }

    #[test]
    fn internal_ascii_spaces_are_exact_remote_aliases() {
        let reader = StorageReader::rclone_with_excluded_remotes(
            "never-executed",
            &BTreeSet::from(["another crypt".into()]),
        )
        .unwrap();
        let error = reader.stat("another crypt:archive/shard").unwrap_err();
        assert_eq!(
            error.downcast_ref::<StorageError>().unwrap().kind(),
            StorageErrorKind::ReadExcluded
        );
        assert!(reader.routes.lock().unwrap().bindings.is_empty());
        assert!(reader.resolve("another crypt extra:archive/shard").is_ok());
        assert!(reader.resolve("another:crypt/archive/shard").is_ok());
    }

    #[test]
    fn excluded_data_shard_restores_from_healthy_parity_without_auth_operation() {
        let id = BackendId::new("recovery-memory").unwrap();
        let memory = Arc::new(MemoryBackend::new(id.clone()));
        let mut blocks = vec![b"ABCD".to_vec(), b"EFGH".to_vec(), vec![0; 4]];
        ReedSolomon::new(2, 1).unwrap().encode(&mut blocks).unwrap();
        let coding = Some(Coding {
            algorithm: RS_ALGORITHM.into(),
            data_shards: 2,
            parity_shards: 1,
            stripe_size: 2,
        });
        let mut bindings = BTreeMap::new();
        let mut shards = Vec::new();
        for (index, bytes) in blocks.iter().enumerate() {
            let key = ObjectKey::new(format!("part-{index}")).unwrap();
            memory
                .write(
                    &OperationContext::none(),
                    &key,
                    &mut std::io::Cursor::new(bytes),
                    &WriteOptions::default(),
                )
                .unwrap();
            let remote = if index == 0 {
                "failed-crypt:"
            } else {
                "healthy-crypt:"
            };
            let object = format!("{remote}archive/part-{index}");
            bindings.insert(object.clone(), ObjectRef::new(id.clone(), key));
            shards.push(Shard {
                index: index as u32,
                offset: if index < 2 { (index * 4) as u64 } else { 0 },
                size: 4,
                remote: remote.into(),
                object,
                blake3: blake3::hash(bytes).to_hex().to_string(),
                kind: if index < 2 {
                    ShardKind::Data
                } else {
                    ShardKind::Parity
                },
                group: 0,
                slot: index as u16,
            });
        }
        let manifest = Manifest {
            shared: None,
            version: 2,
            archive_id: "recovery-fixture".into(),
            original_name: "input".into(),
            original_size: 8,
            shard_size: 4,
            created_unix: 0,
            content_root_blake3: crate::manifest::content_root_v2(8, 4, &coding, &shards),
            coding,
            shards,
        };
        let backend = Arc::new(FaultBackend::keyed_reads(
            memory,
            vec![(
                ObjectKey::new("part-0").unwrap(),
                Fault::Error(StorageError::Authentication {
                    detail: "excluded backend must never be read".into(),
                }),
            )],
        ));
        let mut registry = BackendRegistry::new();
        registry.register(backend).unwrap();
        let mut reader = StorageReader::from_registry(registry, bindings, OperationContext::none());
        reader.excluded_remotes = BTreeSet::from(["failed-crypt".into()]);
        let temp = tempfile::tempdir().unwrap();
        let metadata = temp.path().join("manifest.json");
        fs::write(&metadata, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let output = temp.path().join("restored");
        crate::commands::get_with_storage(&reader, metadata.to_str().unwrap(), &output, 1, 1)
            .unwrap();
        assert_eq!(fs::read(output).unwrap(), b"ABCDEFGH");
    }
}
