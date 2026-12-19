//! Verified archive mutations. Writes go through rclone crypt, or, for pools with
//! `native_crypt`, through RPool's own rclone-compatible encryption onto the crypt
//! remote's base. Readback always uses rclone crypt, so every native write is
//! proven readable by rclone. Synthetic routes are available only in tests.
use super::error::{StorageError, StorageErrorKind};
use super::native_crypt::route::{NativeCrypt, RecordCipher};
use super::rclone::bucket::{BucketPath, BucketProbe};
use super::rclone::RcloneContext;
use super::reader::{is_recoverable_loss, StorageReader};
use super::traits::WriteOptions;
use crate::prelude::*;

mod scratch;
pub(crate) use scratch::Scratch;

#[derive(Debug)]
/// Error context marking that a write was acknowledged but its readback failed;
/// [`upload_retry`] never retries it.
struct ReadbackFailed;
#[derive(Debug)]
/// A backup request failed and must be reconciled by exact object identity.
struct BackupWriteUnconfirmed;
impl std::fmt::Display for BackupWriteUnconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "backup write not confirmed; no retry sent")
    }
}
impl std::fmt::Display for ReadbackFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "upload acknowledged but readback failed")
    }
}

/// Retry policy for shard uploads (`commands::put`): like `scheduler::read_retry`,
/// except an acknowledged write whose readback failed is never replayed.
pub(crate) fn upload_retry(error: &anyhow::Error, attempt: u32) -> Option<std::time::Duration> {
    // A readback failure must NEVER replay the acknowledged write transaction.
    if error.downcast_ref::<ReadbackFailed>().is_some()
        || error.downcast_ref::<BackupWriteUnconfirmed>().is_some()
    {
        return None;
    }
    super::scheduler::read_retry(error, attempt)
}

/// `RPOOL_UPLOAD_VERIFY=readback` always reads uploads back in full, even
/// when the provider's hash already proved them.
fn full_readback_forced() -> bool {
    static FORCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| {
        std::env::var("RPOOL_UPLOAD_VERIFY").is_ok_and(|v| v.eq_ignore_ascii_case("readback"))
    })
}

/// Reserve the exact bytes durably before the backend can mutate their object.
type ReserveWrite = dyn Fn(&str, u64, &str) -> Result<bool> + Send + Sync;

/// Verified archive mutations: shard/metadata uploads with readback, migration
/// copies and deletes. Built per pool by `put`, migration, replication and the
/// virtual drive.
pub(crate) struct StorageWriter {
    /// Verified reader used for readback, reuse checks and address resolution.
    reader: StorageReader,
    /// Native crypt writer (`None` = writes go through rclone crypt).
    native: Option<NativeCrypt>,
    /// Set by `put` for one archive upload (`upload_session`).
    pub(super) session: Mutex<Option<super::upload_session::UploadSession>>,
    /// Optional backup-only write-ahead reservation. False means verify, never replay.
    reserve_write: Option<Arc<ReserveWrite>>,
    saw_dispatch: Option<Arc<ReserveWrite>>,
    /// Published test candidate must have an atomic no-replace route.
    strict_create: bool,
    /// Locked read-only if the standalone CLI put selected S3 destinations.
    bucket_reuse_only: bool,
}
impl StorageWriter {
    /// Writer that writes through rclone crypt with the inherited rclone config.
    pub(crate) fn rclone(executable: &str) -> Self {
        Self {
            reader: StorageReader::rclone(executable),
            native: None,
            session: Mutex::new(None),
            reserve_write: None,
            saw_dispatch: None,
            strict_create: false,
            bucket_reuse_only: false,
        }
    }
    /// Writer for a pool: native crypt writes when the pool opts in.
    pub(crate) fn for_pool(executable: &str, native_crypt: bool) -> Self {
        if !native_crypt {
            return Self::rclone(executable);
        }
        Self::native(RcloneContext::inherited(executable))
    }
    /// Do not change backup, mount, repair, delete or shared-record policy.
    /// Reject mixed destinations before another worker can start an upload.
    pub(crate) fn for_cli_put(
        executable: &str,
        native_crypt: bool,
        remotes: &[String],
    ) -> Result<Self> {
        let mut writer = Self::for_pool(executable, native_crypt);
        let context = writer.reader.legacy_context().context("missing CLI put context")?;
        let mut buckets = 0;
        for remote in remotes {
            writer.ensure_destination(remote)?;
            if context.put_bucket(writer.reader.operation_context(), remote)?.is_some() {
                buckets += 1;
            }
        }
        anyhow::ensure!(
            buckets != 0 && buckets == remotes.len(),
            "bucket reuse requires only qualified S3 remotes; no writes sent"
        );
        writer.bucket_reuse_only = true;
        Ok(writer)
    }
    /// Writer with RPool's native crypt on `context`; readback still goes through rclone crypt.
    pub(crate) fn native(context: RcloneContext) -> Self {
        Self {
            reader: StorageReader::with_rclone_context(context.clone()),
            native: Some(NativeCrypt::new(context)),
            session: Mutex::new(None),
            reserve_write: None,
            saw_dispatch: None,
            strict_create: false,
            bucket_reuse_only: false,
        }
    }
    /// One independent writer sharing just its chunk's cipher for a native replica.
    pub(crate) fn native_record(executable: &str, cipher: Arc<RecordCipher>) -> Self {
        let context = RcloneContext::inherited(executable);
        Self {
            reader: StorageReader::with_rclone_context(context.clone()),
            native: Some(NativeCrypt::for_record(context, cipher)),
            session: Mutex::new(None),
            reserve_write: None,
            saw_dispatch: None,
            strict_create: false,
            bucket_reuse_only: false,
        }
    }
    #[cfg(test)]
    pub(crate) fn synthetic(reader: StorageReader) -> Self {
        Self {
            reader,
            native: None,
            session: Mutex::new(None),
            reserve_write: None,
            saw_dispatch: None,
            strict_create: false,
            bucket_reuse_only: false,
        }
    }
    #[cfg(test)]
    pub(crate) fn is_native(&self) -> bool {
        self.native.is_some()
    }
    /// Turn on conservative, object-by-object mutations for a resumable backup.
    pub(crate) fn with_write_reservations(mut self, reserve: Arc<ReserveWrite>) -> Self {
        self.reserve_write = Some(reserve);
        self
    }

    /// Install separate lookup and mark hooks for strict publication.
    pub(crate) fn with_dispatch_journal(
        mut self,
        lookup: Arc<ReserveWrite>,
        mark: Arc<ReserveWrite>,
    ) -> Self {
        self.saw_dispatch = Some(lookup);
        self.reserve_write = Some(mark);
        self
    }

    /// Build the candidate strict publisher on an already frozen object reader.
    /// No inherited rclone or alternate route is used by this writer.
    #[cfg(test)]
    pub(crate) fn strict_backup(
        reader: StorageReader,
        reserve_write: Arc<ReserveWrite>,
    ) -> Result<Self> {
        Ok(Self::fixed_backup(reader)?
            .with_dispatch_journal(Arc::new(|_, _, _| Ok(false)), reserve_write))
    }

    /// Fixed routes can read immediately, but writes require an installed run journal.
    pub(crate) fn fixed_backup(reader: StorageReader) -> Result<Self> {
        anyhow::ensure!(
            reader.is_frozen(),
            "strict backup must use only fixed routes"
        );
        Ok(Self {
            reader,
            native: None,
            session: Mutex::new(None),
            reserve_write: None,
            saw_dispatch: None,
            strict_create: true,
            bucket_reuse_only: false,
        })
    }

    /// Fixed conditional publication must not use ambient rclone planning I/O.
    pub(crate) fn uses_fixed_backup(&self) -> bool {
        self.strict_create
    }

    /// Whether uploads must persist their plan/manifest before using this writer.
    pub(crate) fn tracks_writes(&self) -> bool {
        self.reserve_write.is_some()
    }

    /// The verified reader behind this writer.
    pub(crate) fn reader(&self) -> &StorageReader {
        &self.reader
    }
    /// Checks that `raw` is a writable crypt destination (native route or rclone crypt
    /// gate) before anything is written. Called by journals, migration and replication.
    pub(crate) fn ensure_destination(&self, raw: &str) -> Result<()> {
        if self.strict_create {
            return self.reader.ensure_bound_destination(raw);
        }
        if let Some(native) = &self.native {
            native.ensure(self.reader.operation_context(), raw)?;
        } else if let Some(context) = self.reader.legacy_context() {
            context.ensure_crypt(self.reader.operation_context(), raw)?;
        } else {
            #[cfg(not(test))]
            return Err(StorageError::unsupported("native archive encryption binding").into());
        }
        Ok(())
    }
    /// Whether the stored `shard.object` holds exactly the `shard.size` bytes
    /// of `path` from `offset` (the caller has checked their BLAKE3), proven by
    /// the provider's own hash of the stored ciphertext instead of a download:
    /// native crypt re-encrypts the local bytes with the object's nonce and
    /// compares hashes (SFTP servers compute them on their disk). On success
    /// the shard is remembered as verified. `false` whenever this cannot be
    /// proven (rclone crypt pools, providers without hashes such as SMB,
    /// `RPOOL_UPLOAD_VERIFY=readback`, any error); callers then read it back.
    pub(crate) fn proven_by_provider_hash(&self, path: &Path, offset: u64, shard: &Shard) -> bool {
        let Some(native) = &self.native else {
            return false;
        };
        if full_readback_forced() {
            return false;
        }
        let ctx = self.reader.operation_context();
        let Ok(Some((backend, key))) = native.route(ctx, &shard.object) else {
            return false;
        };
        let proven = (|| -> Result<bool> {
            let mut input = File::open(path)?;
            input.seek(SeekFrom::Start(offset))?;
            let mut window = input.take(shard.size);
            Ok(backend.proves_stored(ctx, &key, &mut window, shard.size)?)
        })();
        matches!(proven, Ok(true)) && self.reader.record_hash_verified(shard).is_ok()
    }
    /// Reuse requires the expected content, never just its length. Operational
    /// errors propagate; they are not permission to overwrite an unknown object.
    pub(crate) fn reusable(&self, shard: &Shard) -> Result<bool> {
        self.ensure_destination(&shard.object)?;
        match self.reader.verify_unchanged(shard) {
            Ok(()) => Ok(true),
            Err(error) if is_recoverable_loss(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }
    /// Read-only terminal branch. No result, including a failed verification or a
    /// changed marker, may fall through to a fresh write or a repair overwrite.
    fn reuse_bucket_file(
        &self,
        probe: &BucketProbe<'_>,
        path: &Path,
        offset: u64,
        shard: &Shard,
    ) -> Result<()> {
        for marker in crate::manifest::object_fence::probe_addresses(&shard.object) {
            match probe.inspect(&marker).context("cannot prove bucket namespace is unshared")? {
                BucketPath::Missing => {}
                _ => bail!("immutable namespace marker or conflicting prefix; bucket put blocked"),
            }
        }
        let stored = match probe.inspect(&shard.object)? {
            BucketPath::Directory => bail!("bucket destination is a directory; no write sent"),
            BucketPath::Missing => {
                return Err(StorageError::unsupported(
                    "bucket key absent but rclone has no atomic create-if-absent; no write sent",
                ).into());
            }
            BucketPath::File(size) => size,
        };
        anyhow::ensure!(
            crate::crypt::data::decrypted_size(stored)? == shard.size,
            "existing bucket object has a different size; no replacement sent"
        );
        anyhow::ensure!(
            crate::utils::hash_file_range(path, offset, shard.size)? == shard.blake3,
            "source content changed before bucket reuse"
        );
        self.reader.verify(shard, true)
            .context("existing bucket object failed full readback; no replacement sent")
    }

    /// Uploads `shard.size` bytes of `path` from `offset` as `shard.object`: stages
    /// them in a private spool, checks their BLAKE3, skips already-verified objects
    /// (unless the session is fresh), writes with retries, then proves the stored object
    /// by provider hash, deferred session check or full readback.
    /// Called by `storage::data_upload`.
    pub(crate) fn write_file(
        &self,
        path: &Path,
        offset: u64,
        shard: &Shard,
        retries: u32,
    ) -> Result<()> {
        if self.bucket_reuse_only {
            anyhow::ensure!(!self.strict_create && !self.tracks_writes(), "invalid CLI put route");
            self.ensure_destination(&shard.object)?;
            let context = self.reader.legacy_context().context("missing CLI put context")?;
            let probe = context.put_bucket(self.reader.operation_context(), &shard.object)?
                .context("bucket put route changed; no write sent")?;
            return self.reuse_bucket_file(&probe, path, offset, shard);
        }
        if self.strict_create {
            anyhow::ensure!(
                self.tracks_writes() && self.saw_dispatch.is_some(),
                "fixed backup write requires a durable run journal"
            );
            self.ensure_destination(&shard.object)?;
            crate::manifest::object_fence::guard_strict(self.reader(), &shard.object)?;
        } else {
            crate::manifest::object_fence::guard(self.reader(), &shard.object)?;
            self.ensure_destination(&shard.object)?;
        }
        let mut input = File::open(path)?;
        let end = offset
            .checked_add(shard.size)
            .ok_or_else(|| anyhow!("source range overflow"))?;
        if input.metadata()?.len() < end {
            bail!("source size changed");
        }
        input.seek(SeekFrom::Start(offset))?;
        self.stage_and_write(input.take(shard.size), shard, retries, None)
    }

    /// One immutable sync record. Only small records opt into daemon buffering;
    /// larger records, archives and ordinary manifest writes keep streaming.
    pub(crate) fn write_shared_record(&self, destination: &str, bytes: &[u8]) -> Result<()> {
        // A reserved writer must never escape the fixed conditional route.
        if self.strict_create || self.tracks_writes() {
            return self.write_bytes(destination, bytes, 1);
        }
        crate::manifest::object_fence::guard(self.reader(), destination)?;
        self.ensure_destination(destination)?;
        let size = bytes.len() as u64;
        let shard = descriptor(destination, size, blake3::hash(bytes).to_hex().to_string());
        self.stage_and_write(bytes, &shard, 1, Some(bytes))
    }

    /// Both paths stage and verify the actual bytes before any backend write.
    /// A shared record already has an immutable slice; no extra input file is needed.
    fn stage_and_write(
        &self,
        mut input: impl Read,
        shard: &Shard,
        retries: u32,
        record: Option<&[u8]>,
    ) -> Result<()> {
        let spool = Scratch::new(self.reader())?;
        let staged = spool.path().join("logical-bytes");
        let mut output = File::create_new(&staged)?;
        let count = std::io::copy(&mut input, &mut output)?;
        drop(input);
        output.flush()?;
        drop(output);
        if count != shard.size
            || crate::utils::hash_file_range(&staged, 0, shard.size)? != shard.blake3
        {
            bail!("source content changed before upload");
        }
        let tracked = self.tracks_writes();
        anyhow::ensure!(
            record.is_none() || (!tracked && !self.strict_create),
            "invalid backup record route"
        );
        // Validate even when the destination presently exists: an inconsistent
        // dispatch marker must never be hidden by an otherwise successful stat.
        if let Some(saw_dispatch) = &self.saw_dispatch {
            if saw_dispatch(&shard.object, shard.size, &shard.blake3)? {
                return self
                    .reader
                    .verify(shard, true)
                    .context("backup object may already have been dispatched; no rewrite sent")
                    .map_err(|error| error.context(BackupWriteUnconfirmed));
            }
        }
        if tracked {
            // Treat loss after a successful stat as uncertain, not as permission
            // to replace a potentially conflicting object.
            match self.reader.stat(&shard.object) {
                Ok(_) => {
                    return self.reader.verify(shard, true).context(
                        "existing backup object differs or cannot be verified; no replacement sent",
                    )
                }
                Err(err)
                    if err
                        .downcast_ref::<StorageError>()
                        .is_some_and(|err| err.kind() == StorageErrorKind::NotFound) => {}
                Err(err) => {
                    return Err(err.context("cannot establish absence of the backup object"))
                }
            }
        }
        let (fresh, defer) = self.session_mode();
        // A first attempt at a fresh archive cannot find its own objects, so
        // the probe is skipped; resumed uploads still reuse verified ones,
        // proven by the provider's hash where it has one, else read back.
        if let Some(bytes) = record {
            // Recheck after fences and staging. Another contributor may have
            // won the race; a mismatch is never repairable by overwriting it.
            // Do not first fetch a ciphertext nonce for this tiny object.
            self.ensure_destination(&shard.object)?;
            if self.reader.shared_record_exists(&shard.object, bytes)? {
                return Ok(());
            }
        } else if !tracked
            && !fresh
            && (self.proven_by_provider_hash(&staged, 0, shard) || self.reusable(shard)?)
        {
            return Ok(());
        }
        let buffered_size = record
            .filter(|bytes| bytes.len() <= 256 * 1024)
            .map(|_| shard.size);
        // The object is about to be replaced: its new readback is always full.
        self.reader.forget_verified(&shard.object);
        let routed = match &self.native {
            Some(native) => native.route(self.reader.operation_context(), &shard.object)?,
            None => None,
        };
        let (backend, key) = match routed {
            Some(route) => route,
            None => self.reader.resolve(&shard.object)?,
        };
        anyhow::ensure!(
            !self.strict_create
                || backend.capabilities().conditional_create
                    == super::capabilities::Capability::Supported,
            "fixed backup route does not support atomic conditional creation",
        );
        let attempts = if tracked { 1 } else { retries.max(1) };
        for attempt in 1..=attempts {
            let mut input = File::open(&staged)?;
            if let Some(reserve) = self.reserve_write.as_ref().filter(|_| !self.strict_create) {
                if !reserve(&shard.object, shard.size, &shard.blake3)? {
                    return self.reader.verify(shard, true).context(
                        "backup object was already dispatched; outcome not confirmed; no rewrite sent",
                    ).map_err(|e| e.context(ReadbackFailed));
                }
            }
            let options = WriteOptions {
                overwrite: !self.strict_create,
                buffered_size: buffered_size.filter(|_| !tracked),
                defer_hash_check: !tracked
                    && defer
                    && self.native.is_some()
                    && !full_readback_forced(),
                ..WriteOptions::default()
            };
            let result = if self.strict_create {
                let reserve = self
                    .reserve_write
                    .as_ref()
                    .expect("durable run journal was checked");
                backend.write_prepared(
                    self.reader.operation_context(),
                    &key,
                    &mut input,
                    &options,
                    &mut || {
                        anyhow::ensure!(
                            reserve(&shard.object, shard.size, &shard.blake3)?,
                            "backup object already has a dispatch marker; no rewrite sent"
                        );
                        Ok(())
                    },
                )
            } else {
                backend.write(self.reader.operation_context(), &key, &mut input, &options)
            };
            match result {
                Ok(receipt) => {
                    if receipt.size != shard.size || input.stream_position()? != shard.size {
                        return Err(StorageError::unknown_outcome(
                            "write receipt/source consumption mismatch",
                        )
                        .into());
                    }
                    if let Some(expected) = receipt.stored_hash {
                        if !options.defer_hash_check {
                            return Err(StorageError::unknown_outcome(
                                "unexpected deferred verification receipt; no rewrite sent",
                            )
                            .into());
                        }
                        // Checked with the rest of the archive (one listing
                        // per account) when the session finishes.
                        self.defer_check(shard.clone(), expected);
                        return Ok(());
                    }
                    // Readback failure never restarts the mutation in this call.
                    if !tracked && receipt.hash_verified && !full_readback_forced() {
                        // The provider reported the hash of exactly the
                        // ciphertext sent: no need to download it again.
                        self.reader
                            .record_hash_verified(shard)
                            .map_err(|e| e.context(ReadbackFailed))?;
                    } else {
                        self.reader
                            .verify(shard, true)
                            .map_err(|e| e.context(ReadbackFailed))?;
                    }
                    super::rclone::traffic::credit_verified(&shard.object, shard.size);
                    return Ok(());
                }
                Err(error) if tracked => {
                    return Err(anyhow::Error::from(error).context(BackupWriteUnconfirmed))
                }
                Err(error) if error.is_retriable() && attempt < attempts => {}
                Err(error) => return Err(error.into()),
            }
        }
        unreachable!()
    }
    /// Uploads an in-memory metadata object (manifest replica) via [`Self::write_file`].
    pub(crate) fn write_bytes(&self, destination: &str, bytes: &[u8], retries: u32) -> Result<()> {
        let spool = Scratch::new(self.reader())?;
        let path = spool.path().join("metadata");
        File::create_new(&path)?.write_all(bytes)?;
        self.write_file(
            &path,
            0,
            &descriptor(
                destination,
                bytes.len() as u64,
                blake3::hash(bytes).to_hex().to_string(),
            ),
            retries,
        )
    }
    /// Portable logical-byte transfer, NOT server-side/native ciphertext copy.
    pub(crate) fn copy_verified(
        &self,
        source: &Shard,
        destination: &str,
        retries: u32,
    ) -> Result<()> {
        self.ensure_destination(destination)?;
        let spool = Scratch::new(self.reader())?;
        let path = spool.path().join("migration");
        self.reader.download(source, &path, retries, false)?;
        let mut target = source.clone();
        target.object = destination.to_owned();
        self.write_file(&path, 0, &target, retries)
    }
    /// Deletes the object `raw` and forgets any in-process proof for it.
    pub(crate) fn delete(&self, raw: &str) -> Result<()> {
        anyhow::ensure!(
            !crate::manifest::object_fence::is_marker(raw),
            "immutable shared-source marker cannot be deleted"
        );
        anyhow::ensure!(
            !self.strict_create && !self.tracks_writes(),
            "a resumable backup writer cannot delete remote data"
        );
        crate::manifest::object_fence::guard(self.reader(), raw)?;
        let (backend, key) = self.reader.resolve(raw)?;
        self.reader.forget_verified(raw);
        backend.delete(self.reader.operation_context(), &key)?;
        Ok(())
    }
}
/// A data-shard descriptor for a single object (index/offset 0, no remote), used for
/// metadata uploads and tests.
pub(super) fn descriptor(object: &str, size: u64, blake3: String) -> Shard {
    Shard {
        index: 0,
        offset: 0,
        size,
        remote: String::new(),
        object: object.to_owned(),
        blake3,
        kind: ShardKind::Data,
        group: 0,
        slot: 0,
    }
}
