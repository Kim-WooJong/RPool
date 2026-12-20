//! Content-addressed shared events. No mutable remote catalog is published.
//!
//! [`SharedTransport`] reads, lists and writes immutable `<id>.json` metadata
//! objects (pool-sync events and checkpoints) in one remote directory via
//! rclone. Used by `pool_sync` (as an `EventStore`) and `metadata_pool` (as an
//! `ObjectDir`).
use crate::storage::{
    error::{StorageError, StorageErrorKind},
    native_crypt::route::RecordCipher,
    rclone::RcloneContext,
    reader::StorageReader,
    traits::OperationContext,
    writer::StorageWriter,
};
use crate::utils::remote_join;
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Time limit of one metadata listing or read. An account that does not
/// answer (e.g. a broken route) fails the sync round with its name instead of
/// holding the mount or a sync round forever. Writes are never cut off: a
/// write stopped mid-flight would have an unknown outcome.
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

use super::metadata_limits::{
    LEGACY_BOOTSTRAP_BYTES as TOTAL_LIMIT, LEGACY_BOOTSTRAP_RECORDS as EVENT_COUNT_LIMIT,
    RECORD_BYTES_MAX as EVENT_LIMIT,
};

/// One remote metadata object directory (`<root>/<dir>/<id>.json`).
#[derive(Clone)]
pub(crate) struct SharedTransport {
    /// rclone binary.
    rclone: String,
    /// `remote:path` root (no trailing `/`).
    root: String,
    /// Pool destinations with `native_crypt`: RPool encrypts metadata itself.
    native_crypt: bool,
    /// Set only on a per-chunk copy used for file or folder publication.
    record_cipher: Option<Arc<RecordCipher>>,
    /// Object directory below `root` (`events` for every record family).
    dir: &'static str,
    /// Time limit of each listing or read ([`READ_TIMEOUT`]; shorter in tests).
    read_timeout: std::time::Duration,
}

/// One `rclone lsjson` entry of the object directory.
#[derive(Deserialize)]
struct Listed {
    /// Object name (`<id>.json`).
    #[serde(rename = "Path")]
    path: String,
    /// Listed size in bytes (negative is rejected).
    #[serde(rename = "Size")]
    size: i64,
    /// Directory entries are skipped.
    #[serde(rename = "IsDir")]
    is_dir: bool,
}

/// Whether `id` is 64 lowercase hex digits.
fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
/// Checks an object's id, size bound (`RECORD_BYTES_MAX`) and BLAKE3 hash.
fn validate_event(id: &str, bytes: &[u8]) -> Result<()> {
    if !valid_id(id) || bytes.len() > EVENT_LIMIT || blake3::hash(bytes).to_hex().as_str() != id {
        bail!("invalid shared event identity, hash, or size");
    }
    Ok(())
}
/// Whether the error is a storage "not found".
fn missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<StorageError>()
        .is_some_and(|e| e.kind() == StorageErrorKind::NotFound)
}

impl SharedTransport {
    // Syntax only: runtime operations separately enforce the encrypted remote policy.
    /// Transport for `root` (`remote:path`, syntax-checked only) writing to
    /// the `events` directory, without native crypt.
    pub(crate) fn new(rclone: &str, root: &str) -> Result<Self> {
        let Some((remote, path)) = root.split_once(':') else {
            bail!("shared root must be remote:path");
        };
        if remote.is_empty()
            || remote.starts_with('-')
            || (remote.len() == 1
                && remote.as_bytes()[0].is_ascii_alphabetic()
                && path.starts_with('/'))
            || !remote
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-. ".contains(&b))
            || path.contains(':')
            || root.chars().any(char::is_control)
            || path.contains('\\')
            || path.split('/').any(|p| p == "." || p == "..")
        {
            bail!("invalid shared root");
        }
        Ok(Self {
            rclone: rclone.into(),
            root: root.trim_end_matches('/').into(),
            native_crypt: false,
            record_cipher: None,
            dir: "events",
            read_timeout: READ_TIMEOUT,
        })
    }
    /// The same transport with another listing/read time limit (unix tests).
    #[cfg(all(test, unix))]
    pub(crate) fn with_read_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.read_timeout = timeout;
        self
    }
    /// Objects in `<root>/<dir>/` instead of `<root>/events/` (checkpoints).
    pub(crate) fn in_dir(mut self, dir: &'static str) -> Self {
        self.dir = dir;
        self
    }
    /// Metadata written into a native-crypt pool is encrypted by RPool.
    pub(crate) fn with_native_crypt(mut self, native_crypt: bool) -> Self {
        self.native_crypt = native_crypt;
        self
    }

    /// A new key slot for this replica, dropped after at most one wave chunk.
    pub(super) fn publication_chunk(&self) -> Self {
        Self {
            record_cipher: self.native_crypt.then(Arc::default),
            ..self.clone()
        }
    }

    /// Lists and reads every unseen object within the legacy bootstrap budget
    /// (10,000 objects / 64 MiB); a larger unseen set is an error.
    pub(crate) fn list_missing(
        &self,
        known: &std::collections::BTreeSet<String>,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut result = BTreeMap::new();
        let (mut count, mut total) = (0usize, 0usize);
        for (id, size) in self.entries(known, Some((&mut count, &mut total)))? {
            let bytes = self.read_verified(&id, size)?;
            if result.insert(id, bytes).is_some() {
                bail!("duplicate shared event listing");
            }
        }
        Ok(result)
    }

    /// Listing only: unseen `(id, size)`. `budget` (count, bytes) enforces
    /// the legacy bootstrap bound while listing, before any read.
    pub(crate) fn entries(
        &self,
        known: &std::collections::BTreeSet<String>,
        budget: Option<(&mut usize, &mut usize)>,
    ) -> Result<Vec<(String, u64)>> {
        self.entries_inner(known, budget).map_err(|error| {
            let error = self.explain_timeout(error);
            let replica = self.root.split_once(':').map_or("<unresolved>", |(name, _)| name);
            // Retain the typed cause and its classified, already-sanitized
            // display text for callers that show only the outer error.
            let detail = error.to_string();
            error.context(format!("metadata replica {replica}: listing failed: {detail}"))
        })
    }

    /// Deadline context of one listing or read call.
    fn read_context(&self) -> OperationContext {
        OperationContext::with_deadline(std::time::Instant::now() + self.read_timeout)
    }

    /// Names the account when a bounded call ran out of time.
    fn explain_timeout(&self, error: anyhow::Error) -> anyhow::Error {
        let timed_out = error
            .downcast_ref::<StorageError>()
            .is_some_and(|e| e.kind() == StorageErrorKind::Timeout);
        if !timed_out {
            return error;
        }
        let account = self
            .root
            .split_once(':')
            .map_or(self.root.as_str(), |(r, _)| r);
        error.context(format!(
            "{account}: drive metadata did not answer within {} s (slow or unreachable account)",
            self.read_timeout.as_secs()
        ))
    }

    /// Body of [`Self::entries`]; every listing call gets its own deadline.
    fn entries_inner(
        &self,
        known: &std::collections::BTreeSet<String>,
        mut budget: Option<(&mut usize, &mut usize)>,
    ) -> Result<Vec<(String, u64)>> {
        let context = RcloneContext::inherited(&self.rclone);
        context.ensure_crypt(&self.read_context(), &self.root)?;
        let events = remote_join(&self.root, self.dir);
        let mut result = Vec::new();
        let (mut unbounded_count, mut unbounded_total) = (0usize, 0usize);
        // Most roots have a small event directory: one bounded listing avoids
        // 16 remote round trips. If it exceeds the existing 8 MiB output cap,
        // retain the original hash-prefix pages rather than relaxing that cap.
        let mut complete = match context.capture(
            &self.read_context(),
            &["lsjson", "--files-only", "--", &events],
        ) {
            Ok(bytes) => Some(group_listing(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == StorageErrorKind::NotFound => {
                Some(std::array::from_fn(|_| Vec::new()))
            }
            Err(StorageError::OutputBoundsViolated) => None,
            Err(error) => return Err(error.into()),
        };
        for (index, prefix) in b"0123456789abcdef".iter().copied().enumerate() {
            let entries = if let Some(buckets) = complete.as_mut() {
                std::mem::take(&mut buckets[index])
            } else {
                let filter = format!("{}*.json", prefix as char);
                let listing = match context.capture(
                    &self.read_context(),
                    &[
                        "lsjson",
                        "--files-only",
                        "--include",
                        &filter,
                        "--",
                        &events,
                    ],
                ) {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == StorageErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                };
                serde_json::from_slice(&listing)?
            };
            let found = match budget.as_mut() {
                Some((count, total)) => missing_entries(entries, known, prefix, count, total)?,
                None => unbounded_entries(
                    entries,
                    known,
                    prefix,
                    &mut unbounded_count,
                    &mut unbounded_total,
                )?,
            };
            result.extend(found.into_iter().map(|(id, e)| (id, e.size as u64)));
        }
        Ok(result)
    }

    /// One listed object, verified against its listed size and id hash.
    pub(crate) fn read_verified(&self, id: &str, size: u64) -> Result<Vec<u8>> {
        if !valid_id(id) {
            bail!("invalid shared event identity");
        }
        let address = remote_join(&self.root, &format!("{}/{id}.json", self.dir));
        // Enforce the record bound before allocation as well as after the
        // read; concurrent metadata readers must not each allocate 64 MiB
        // for an object already limited to EVENT_LIMIT (8 MiB).
        let bytes = StorageReader::rclone(&self.rclone)
            .with_deadline(std::time::Instant::now() + self.read_timeout)
            .read_metadata_bounded(&address, EVENT_LIMIT)
            .map_err(|error| self.explain_timeout(error))?;
        if bytes.len() as u64 != size {
            bail!("shared event changed during listing");
        }
        validate_event(id, &bytes)?;
        Ok(bytes)
    }

    /// Removes one object; already absent is success.
    pub(crate) fn remove(&self, id: &str) -> Result<()> {
        if !valid_id(id) {
            bail!("invalid shared event identity");
        }
        let storage = StorageWriter::for_pool(&self.rclone, self.native_crypt);
        storage.ensure_destination(&self.root)?;
        let address = remote_join(&self.root, &format!("{}/{id}.json", self.dir));
        match storage.delete(&address) {
            Err(error) if missing(&error) => Ok(()),
            result => result,
        }
    }

    /// Writes `bytes` as `<id>.json` after validating them; an existing object
    /// with identical bytes is a no-op, different bytes are refused.
    pub(crate) fn publish(&self, id: &str, bytes: &[u8]) -> Result<()> {
        validate_event(id, bytes)?;
        let storage = match &self.record_cipher {
            Some(cipher) => StorageWriter::native_record(&self.rclone, cipher.clone()),
            None => StorageWriter::for_pool(&self.rclone, self.native_crypt),
        };
        storage.ensure_destination(&self.root)?;
        self.publish_verified(&storage, id, bytes)?;
        if self.record_cipher.is_some() {
            // An observed binding change cannot count as an acknowledgement,
            // even when an identical record already existed at the destination.
            storage.ensure_destination(&self.root)?;
        }
        Ok(())
    }

    fn publish_verified(&self, storage: &StorageWriter, id: &str, bytes: &[u8]) -> Result<()> {
        let address = remote_join(&self.root, &format!("{}/{id}.json", self.dir));
        if storage.reader().shared_record_exists(&address, bytes)? {
            return Ok(());
        }
        // Cooperating concurrent writers can only publish identical bytes at this ID.
        // rclone offers no atomic create-if-absent; this is not protection against hostile writers.
        // Both paths verify the upload by provider proof or full readback.
        // Keep non-event metadata (including checkpoint pages) unchanged.
        if self.dir == "events" {
            storage.write_shared_record(&address, bytes)
        } else {
            storage.write_bytes(&address, bytes, 1)
        }
    }
}

/// Match the old `<hex>*.json` filters before applying their validation rules.
/// Other names were not returned by those filtered listings.
fn group_listing(entries: Vec<Listed>) -> [Vec<Listed>; 16] {
    let mut buckets = std::array::from_fn(|_| Vec::new());
    for entry in entries {
        if entry.path.ends_with(".json") {
            if let Some(index) = b"0123456789abcdef"
                .iter()
                .position(|prefix| entry.path.as_bytes().first() == Some(prefix))
            {
                buckets[index].push(entry);
            }
        }
    }
    buckets
}

/// [`missing_entries_with`] under the legacy bootstrap budget.
fn missing_entries(
    entries: Vec<Listed>,
    known: &std::collections::BTreeSet<String>,
    prefix: u8,
    count: &mut usize,
    total: &mut usize,
) -> Result<Vec<(String, Listed)>> {
    missing_entries_with(
        entries,
        known,
        prefix,
        count,
        total,
        EVENT_COUNT_LIMIT,
        TOTAL_LIMIT,
    )
}

/// Validates one hash-prefix bucket of a listing (ids, prefix, sizes,
/// duplicates) and returns the entries not in `known`, adding them to
/// `count`/`total` and failing above the limits.
fn missing_entries_with(
    entries: Vec<Listed>,
    known: &std::collections::BTreeSet<String>,
    prefix: u8,
    count: &mut usize,
    total: &mut usize,
    count_limit: usize,
    total_limit: usize,
) -> Result<Vec<(String, Listed)>> {
    let mut seen = std::collections::BTreeSet::new();
    let mut missing = vec![];
    for entry in entries {
        if entry.is_dir {
            continue;
        }
        let id = entry
            .path
            .strip_suffix(".json")
            .context("unexpected shared event name")?;
        if !valid_id(id)
            || id.as_bytes()[0] != prefix
            || entry.size < 0
            || entry.size as u64 > EVENT_LIMIT as u64
            || !seen.insert(id.to_owned())
        {
            bail!("invalid, duplicate or cross-prefix shared event listing entry");
        }
        if known.contains(id) {
            continue;
        }
        *count = count
            .checked_add(1)
            .context("shared event count overflow")?;
        *total = total
            .checked_add(entry.size as usize)
            .context("shared event size overflow")?;
        if *count > count_limit || *total > total_limit {
            bail!("unseen shared history exceeds bounded bootstrap budget (10,000 events / 64 MiB). Existing known history is not charged; preserve workspace and use a coordinated new-root checkpoint before further growth");
        }
        missing.push((id.to_owned(), entry));
    }
    Ok(missing)
}

/// Same validation as [`missing_entries`] without the legacy budget; the
/// caller pages reads and applies the streaming ceiling.
fn unbounded_entries(
    entries: Vec<Listed>,
    known: &std::collections::BTreeSet<String>,
    prefix: u8,
    count: &mut usize,
    total: &mut usize,
) -> Result<Vec<(String, Listed)>> {
    let (mut c, mut t) = (0usize, 0usize);
    let found = missing_entries_with(
        entries,
        known,
        prefix,
        &mut c,
        &mut t,
        usize::MAX,
        usize::MAX,
    )?;
    *count = count
        .checked_add(c)
        .context("shared event count overflow")?;
    *total = total.checked_add(t).context("shared event size overflow")?;
    Ok(found)
}

impl super::metadata_dir::ObjectDir for SharedTransport {
    fn list(&self) -> Result<Vec<(String, u64)>> {
        self.entries(&Default::default(), None)
    }
    fn read(&self, id: &str, size: u64) -> Result<Vec<u8>> {
        self.read_verified(id, size)
    }
    fn publish(&self, id: &str, bytes: &[u8]) -> Result<()> {
        SharedTransport::publish(self, id, bytes)
    }
    fn remove(&self, id: &str) -> Result<()> {
        SharedTransport::remove(self, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn list_missing_uses_bounded_fast_path_and_only_overflow_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("fixture.rs");
        std::fs::write(&source, include_str!("shared_transport_fixture.rs.txt")).unwrap();
        let executable = dir.path().join(if cfg!(windows) {
            "fake rclone.exe"
        } else {
            "fake rclone"
        });
        let output =
            std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
                .arg("--edition=2021")
                .arg(&source)
                .arg("-o")
                .arg(&executable)
                .output()
                .unwrap();
        assert!(
            output.status.success(),
            "fixture compilation: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let scan = |root| {
            SharedTransport::new(executable.to_str().unwrap(), &format!("crypt:{root}"))
                .unwrap()
                .list_missing(&Default::default())
        };
        assert!(scan("small").unwrap().is_empty());
        assert!(scan("overflow").unwrap().is_empty());
        assert!(scan("auth")
            .unwrap_err()
            .to_string()
            .contains("authentication"));
        let calls = std::fs::read_to_string(executable.with_extension("calls")).unwrap();
        let calls: Vec<_> = calls.lines().collect();
        assert_eq!(calls.len(), 19);
        assert_eq!(&calls[..2], &["full", "full"]);
        assert!(calls[2..18].iter().all(|call| *call == "page"));
        assert_eq!(calls[18], "full");
    }
    #[test]
    fn complete_listing_preserves_prefix_filter_and_validation() {
        let make = |path: String| Listed {
            path,
            size: 1,
            is_dir: false,
        };
        let a = format!("{}.json", "a".repeat(64));
        let f = format!("{}.json", "f".repeat(64));
        let mut buckets = group_listing(vec![
            make(a.clone()),
            make(f.clone()),
            make("z.json".into()),
            make("a.txt".into()),
        ]);
        assert_eq!(buckets.iter().map(Vec::len).sum::<usize>(), 2);
        let known = ["a".repeat(64)].into_iter().collect();
        assert!(missing_entries(
            std::mem::take(&mut buckets[10]),
            &known,
            b'a',
            &mut 0,
            &mut 0
        )
        .unwrap()
        .is_empty());
        assert_eq!(
            missing_entries(
                std::mem::take(&mut buckets[15]),
                &known,
                b'f',
                &mut 0,
                &mut 0
            )
            .unwrap()
            .len(),
            1
        );
        let mut duplicate = group_listing(vec![make(a.clone()), make(a)]);
        assert!(missing_entries(
            std::mem::take(&mut duplicate[10]),
            &Default::default(),
            b'a',
            &mut 0,
            &mut 0
        )
        .is_err());
        let mut invalid = group_listing(vec![make("a-not-an-id.json".into())]);
        assert!(missing_entries(
            std::mem::take(&mut invalid[10]),
            &Default::default(),
            b'a',
            &mut 0,
            &mut 0
        )
        .is_err());
    }
    #[test]
    fn known_history_does_not_consume_download_budget_but_entries_are_validated() {
        let known: std::collections::BTreeSet<_> =
            (0..10001).map(|i| format!("a{i:063x}")).collect();
        let entries = known
            .iter()
            .map(|id| Listed {
                path: format!("{id}.json"),
                size: 8192,
                is_dir: false,
            })
            .collect();
        let mut count = 0;
        let mut total = 0;
        assert!(
            missing_entries(entries, &known, b'a', &mut count, &mut total)
                .unwrap()
                .is_empty()
        );
        assert_eq!((count, total), (0, 0));
        let invalid = vec![Listed {
            path: format!("{}.json", "b".repeat(64)),
            size: 1,
            is_dir: false,
        }];
        assert!(missing_entries(invalid, &known, b'a', &mut count, &mut total).is_err());
    }
    #[test]
    fn unseen_bootstrap_remains_bounded_and_duplicates_rejected() {
        let entries = (0..10001)
            .map(|i| Listed {
                path: format!("a{i:063x}.json"),
                size: 1,
                is_dir: false,
            })
            .collect();
        assert!(missing_entries(entries, &Default::default(), b'a', &mut 0, &mut 0).is_err());
        let duplicate = (0..2)
            .map(|_| Listed {
                path: format!("{}.json", "a".repeat(64)),
                size: 1,
                is_dir: false,
            })
            .collect();
        assert!(missing_entries(duplicate, &Default::default(), b'a', &mut 0, &mut 0).is_err());
    }
    #[test]
    #[cfg(unix)]
    fn unanswered_listing_and_read_fail_with_the_account_name() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let rclone = dir.path().join("rclone");
        // Local config queries answer at once; every network call hangs.
        std::fs::write(
            &rclone,
            r#"#!/bin/sh
case " $* " in
  *" config file "*) printf 'Configuration file is stored at:\n/nonexistent/rclone.conf\n' ;;
  *" config dump "*) printf '{"slow_crypt":{"type":"crypt"}}' ;;
  *) exec sleep 30 ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&rclone, std::fs::Permissions::from_mode(0o755)).unwrap();
        let transport = SharedTransport::new(rclone.to_str().unwrap(), "slow_crypt:sync/v6")
            .unwrap()
            .with_read_timeout(std::time::Duration::from_secs(1));
        let started = std::time::Instant::now();
        let listed = transport.entries(&Default::default(), None);
        let read = transport.read_verified(&"a".repeat(64), 10);
        assert!(started.elapsed() < std::time::Duration::from_secs(8));
        for error in [listed.unwrap_err(), read.unwrap_err()] {
            let text = format!("{error:#}");
            assert!(
                text.contains("slow_crypt: drive metadata did not answer within 1 s"),
                "{text}"
            );
        }
    }

    #[test]
    fn root_validation_is_offline() {
        assert!(SharedTransport::new("nonexistent-rclone", "crypt:shared").is_ok());
        for root in [
            "/tmp/local",
            ":path",
            "C:/local",
            "remote:../bad",
            "remote:a/./b",
            "remote:a\\b",
            "remote:a\nb",
        ] {
            assert!(SharedTransport::new("unused", root).is_err(), "{root:?}");
        }
    }
    #[test]
    fn event_identity_requires_exact_content() {
        let bytes = b"event";
        let id = blake3::hash(bytes).to_hex().to_string();
        assert!(validate_event(&id, bytes).is_ok());
        assert!(validate_event(&id, b"different").is_err());
        assert!(validate_event("../event", bytes).is_err());
        assert!(validate_event(&id.to_uppercase(), bytes).is_err());
    }
}
