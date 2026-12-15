//! Candidate backup transport. Uses only the pinned SSH/SFTP path for I/O.
//! Do not advertise across arbitrary provider configurations: the caller must
//! qualify every destination and retain a protected root and private stage.
use super::capabilities::{BackendCapabilities, Capability};
use super::error::StorageError;
use super::native_crypt::CryptBackend;
use super::reference::{BackendId, ObjectKey};
use super::sftp_publish::{MissingFinal, PublishError, Session, StatvfsUnavailable};
use super::sftp_ssh::PinnedSsh;
use super::traits::{
    CopyReceipt, ListEntry, ListPage, ObjectMetadata, OperationContext, ReadRange, ReadReceipt,
    StorageBackend, WriteOptions, WriteReceipt,
};
use crate::crypt::cipher::Cipher;
use anyhow::{ensure, Result};
use std::io::{self, Read, Write};
use std::sync::Arc;

/// One immutable transport to a previously qualified, protected remote root.
pub(crate) struct AtomicSftp {
    /// Identity of this backend in the caller's route registry.
    id: BackendId,
    /// Config-free SSH arguments tied to one host, identity and trust file.
    ssh: PinnedSsh,
    /// Pinned canonical root. Each connection verifies it again.
    root: String,
}

/// Check a canonical absolute SFTP root without routing via OS path syntax.
fn checked_root(root: &str) -> Result<()> {
    ensure!(
        root.starts_with('/')
            && root.len() > 1
            && root.len() <= 4096
            && !root.chars().any(|c| c.is_control() || c == '\\')
            && !root[1..]
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == ".."),
        "SFTP root must be a canonical absolute path"
    );
    Ok(())
}

impl AtomicSftp {
    /// Wrap one explicit route with the existing native crypt format. Its
    /// callers supply a distinct backend identity and use logical keys only.
    pub(crate) fn encrypted(
        id: BackendId,
        ssh: PinnedSsh,
        root: String,
        cipher: Arc<Cipher>,
    ) -> Result<CryptBackend> {
        checked_root(&root)?;
        let id_raw = BackendId::new(format!("{}-sftp-base", id.as_str()))?;
        let backing = Self {
            id: id_raw,
            ssh,
            root,
        };
        backing.check_capability().map_err(anyhow::Error::from)?;
        Ok(CryptBackend::new(id, Arc::new(backing), cipher))
    }

    /// Read-only: authenticate the host and check extensions and protected paths.
    /// This alone is not proof of same-filesystem hard-link capability.
    fn check_capability(&self) -> Result<(), StorageError> {
        self.use_session(false, Session::check_stage)
    }

    /// Scope transport handles and failure classification to one operation.
    fn use_session<T>(
        &self,
        mutating: bool,
        task: impl FnOnce(
            &mut Session<std::process::ChildStdout, std::process::ChildStdin>,
        ) -> Result<T>,
    ) -> Result<T, StorageError> {
        let readonly = |_: anyhow::Error| StorageError::Other {
            detail: "fixed SFTP session unavailable or rejected".into(),
        };
        let mut channel = self.ssh.connect().map_err(readonly)?;
        let (input, output) = channel.take_io().map_err(readonly)?;
        let mut session = Session::open(input, output, &self.root).map_err(readonly)?;
        task(&mut session).map_err(|error| {
            if !mutating && error.is::<MissingFinal>() {
                return StorageError::not_found("fixed SFTP object");
            }
            if !mutating && error.is::<StatvfsUnavailable>() {
                return StorageError::unsupported("fixed SFTP statvfs version 2");
            }
            if mutating
                && error.downcast_ref::<PublishError>() == Some(&PublishError::NotDispatched)
            {
                StorageError::Other {
                    detail: "SFTP final link not dispatched; no mutation retry authorized".into(),
                }
            } else if mutating {
                StorageError::unknown_outcome("conditional SFTP publication not confirmed")
            } else {
                StorageError::Other {
                    detail: "fixed SFTP read not confirmed".into(),
                }
            }
        })
    }
}

/// Extract a bounded range while the remote reader streams the entire object.
struct Window<'a> {
    skip: u64,
    remain: u64,
    count: u64,
    sink: &'a mut dyn Write,
}

impl Write for Window<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let skip = self.skip.min(buf.len() as u64) as usize;
        self.skip -= skip as u64;
        let count = self.remain.min((buf.len() - skip) as u64) as usize;
        self.sink.write_all(&buf[skip..skip + count])?;
        self.count += count as u64;
        self.remain -= count as u64;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}

impl StorageBackend for AtomicSftp {
    fn id(&self) -> BackendId {
        self.id.clone()
    }

    fn capabilities(&self) -> BackendCapabilities {
        let mut c = BackendCapabilities::all_unknown();
        c.read = Capability::Supported;
        c.ranged_read = Capability::Supported;
        c.streaming_read = Capability::Supported;
        c.list = Capability::Supported; // Initial, unprefixed directory listing only.
        c.write = Capability::Supported;
        c.conditional_create = Capability::Supported;
        c.overwrite = Capability::Unsupported;
        c.delete = Capability::Unsupported;
        c
    }

    fn fixed_filesystem_quota(&self, ctx: &OperationContext) -> Result<(u64, u64), StorageError> {
        let check_context = || {
            if ctx.is_cancelled() {
                Err(StorageError::Cancelled {
                    detail: "fixed SFTP quota".into(),
                })
            } else if ctx.deadline_passed() {
                Err(StorageError::Timeout {
                    detail: "fixed SFTP quota".into(),
                })
            } else {
                Ok(())
            }
        };
        check_context()?;
        let result = self.use_session(false, Session::root_quota);
        check_context()?;
        result
    }

    fn stat(&self, _: &OperationContext, key: &ObjectKey) -> Result<ObjectMetadata, StorageError> {
        // Initially stream rather than map a generic remote error to absence.
        let size = self.use_session(false, |s| s.read_final(key.as_str(), &mut io::sink()))?;
        Ok(ObjectMetadata {
            size,
            is_dir: false,
            modified: None,
            version: None,
        })
    }

    fn read(
        &self,
        ctx: &OperationContext,
        key: &ObjectKey,
        range: &ReadRange,
        sink: &mut dyn Write,
    ) -> Result<ReadReceipt, StorageError> {
        if ctx.is_cancelled() {
            return Err(StorageError::Cancelled {
                detail: "fixed SFTP operation".into(),
            });
        }
        let mut window = Window {
            skip: range.offset(),
            remain: range.length(),
            count: 0,
            sink,
        };
        self.use_session(false, |s| s.read_final(key.as_str(), &mut window))?;
        Ok(ReadReceipt {
            bytes_read: window.count,
            version: None,
        })
    }

    fn read_all(
        &self,
        ctx: &OperationContext,
        key: &ObjectKey,
        limit: Option<usize>,
    ) -> Result<Vec<u8>, StorageError> {
        let Some(limit) = limit else {
            return Err(StorageError::unsupported("unbounded SFTP allocation"));
        };
        let mut bytes = Vec::new();
        let receipt = self.read(
            ctx,
            key,
            &ReadRange::new(0, limit.saturating_add(1) as u64)?,
            &mut bytes,
        )?;
        if receipt.bytes_read > limit as u64 {
            return Err(StorageError::invalid_input("SFTP metadata exceeded bounds"));
        }
        Ok(bytes)
    }

    fn delete(&self, _: &OperationContext, _: &ObjectKey) -> Result<(), StorageError> {
        Err(StorageError::unsupported(
            "strict publisher does not delete objects",
        ))
    }

    fn list(
        &self,
        ctx: &OperationContext,
        prefix: &str,
        page: Option<&str>,
    ) -> Result<ListPage, StorageError> {
        if !prefix.is_empty() || page.is_some() {
            return Err(StorageError::unsupported(
                "fixed SFTP lists only root directories",
            ));
        }
        if ctx.is_cancelled() {
            return Err(StorageError::Cancelled {
                detail: "fixed SFTP operation".into(),
            });
        }
        let entries = self
            .use_session(false, Session::list_root_dirs)?
            .into_iter()
            .map(|name| {
                Ok(ListEntry {
                    key: ObjectKey::stored(name)?,
                    size: 0,
                    is_dir: true,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        Ok(ListPage {
            entries,
            next_page: None,
        })
    }

    fn copy(
        &self,
        _: &OperationContext,
        _: &ObjectKey,
        _: &ObjectKey,
    ) -> Result<CopyReceipt, StorageError> {
        Err(StorageError::unsupported(
            "strict publisher does not copy objects",
        ))
    }

    fn rename(
        &self,
        _: &OperationContext,
        _: &ObjectKey,
        _: &ObjectKey,
    ) -> Result<(), StorageError> {
        Err(StorageError::unsupported(
            "strict publisher does not rename objects",
        ))
    }

    fn write(
        &self,
        ctx: &OperationContext,
        key: &ObjectKey,
        src: &mut dyn Read,
        opts: &WriteOptions,
    ) -> Result<WriteReceipt, StorageError> {
        #[cfg(test)]
        return self.write_prepared(ctx, key, src, opts, &mut || Ok(()));
        #[cfg(not(test))]
        {
            let _ = (ctx, key, src, opts);
            Err(StorageError::unsupported(
                "fixed SFTP writes require a prepared journal hook",
            ))
        }
    }

    fn write_prepared(
        &self,
        ctx: &OperationContext,
        key: &ObjectKey,
        src: &mut dyn Read,
        opts: &WriteOptions,
        before_publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<WriteReceipt, StorageError> {
        if opts.overwrite || opts.expected_version.is_some() || opts.defer_hash_check {
            return Err(StorageError::unsupported(
                "only verified conditional SFTP creation is supported",
            ));
        }
        if ctx.is_cancelled() {
            return Err(StorageError::Cancelled {
                detail: "fixed SFTP operation".into(),
            });
        }
        let size = self.use_session(true, |s| {
            s.publish_prepared(key.as_str(), src, before_publish)
        })?;
        Ok(WriteReceipt {
            size,
            version: None,
            hash_verified: false,
            stored_hash: None,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::crypt::options::CryptConfig;
    use crate::storage::{reader::StorageReader, writer::StorageWriter};
    use std::collections::{BTreeMap, BTreeSet};
    use std::os::unix::fs::DirBuilderExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Condvar, Mutex};

    #[test]
    #[ignore = "requires generated authenticated loopback fixture"]
    fn strict_sftp_writer_round_trip_and_conflict() {
        let env = |key| std::env::var(key).expect("missing synthetic SFTP fixture variable");
        let root = PathBuf::from(env("RPOOL_SFTP_TEST_ROOT"));
        let port: u16 = env("RPOOL_SFTP_TEST_PORT").parse().unwrap();
        let user = env("RPOOL_SFTP_TEST_USER");
        let auth = || {
            PinnedSsh::new(
                Path::new("/usr/bin/ssh"),
                "127.0.0.1",
                port,
                &user,
                &root.join("test_client"),
                &root.join("correct_test_pin"),
            )
            .unwrap()
        };
        let conf = CryptConfig::from_section(&BTreeMap::from([
            ("type".to_owned(), "crypt".to_owned()),
            ("remote".to_owned(), "test:".to_owned()),
            (
                "password".to_owned(),
                crate::crypt::obscure::obscure("synthetic-sftp-cipher-only").unwrap(),
            ),
        ]))
        .unwrap();
        let cipher = Arc::new(Cipher::new(&conf).unwrap());
        let suffix = "fixture-archive";
        let payload = b"synthetic backup data\x00\xff";
        for name in ["replica-a", "replica-b"] {
            let r = root.join(name);
            std::fs::create_dir(&r).unwrap();
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(r.join(".rpool-stage"))
                .unwrap();
        }
        let backend = |id: &str, dir: &str| -> Arc<dyn StorageBackend> {
            Arc::new(
                AtomicSftp::encrypted(
                    BackendId::new(id).unwrap(),
                    auth(),
                    root.join(dir).to_str().unwrap().into(),
                    cipher.clone(),
                )
                .unwrap(),
            )
        };
        let one = backend("first", "replica-a");
        let same = backend("same-under-different-alias", "replica-a");
        let gate = Arc::new((Mutex::new(0u8), Condvar::new()));
        let result = std::thread::scope(|scope| {
            let worker = |alias: &'static str, store, bytes: &'static [u8]| {
                let gate = gate.clone();
                scope.spawn(move || {
                    let reader =
                        StorageReader::with_fixed_routes([(alias.to_owned(), store)].into())
                            .unwrap();
                    let writer = StorageWriter::strict_backup(
                        reader,
                        Arc::new(move |_, _, _| {
                            let (counter, signal) = &*gate;
                            let mut count = counter.lock().unwrap();
                            *count += 1;
                            signal.notify_all();
                            let (count, _) = signal
                                .wait_timeout_while(
                                    count,
                                    std::time::Duration::from_secs(10),
                                    |c| *c < 2,
                                )
                                .unwrap();
                            ensure!(
                                *count == 2,
                                "two fixture publications did not reach the barrier"
                            );
                            Ok(true)
                        }),
                    )
                    .unwrap();
                    writer.write_bytes(&format!("{alias}:race.bin"), bytes, 1)
                })
            };
            let a = worker("a", one, b"winner A!");
            let b = worker("b", same, b"winner B!");
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_ne!(result.0.is_ok(), result.1.is_ok());
        let losing = if let Err(ref error) = result.0 {
            error
        } else {
            result.1.as_ref().unwrap_err()
        };
        assert!(
            format!("{losing:#}").contains("conditional SFTP publication not confirmed"),
            "the losing contender did not reach the final link: {losing:#}"
        );
        let one = backend("first-renewed", "replica-a");
        let second = backend("second", "replica-b");
        let fixed: BTreeMap<String, Arc<dyn StorageBackend>> =
            [("a".into(), one), ("b".into(), second)].into();
        let ctx = OperationContext::none();
        let unpublished = ObjectKey::new(format!("{suffix}/shards/00000000.bin")).unwrap();
        assert_eq!(
            fixed["a"].stat(&ctx, &unpublished).unwrap_err().kind(),
            super::super::error::StorageErrorKind::NotFound
        );
        assert!(fixed["a"].list(&ctx, "", None).unwrap().entries.is_empty());
        let reader = StorageReader::with_fixed_routes(fixed.clone()).unwrap();
        let winner = if result.0.is_ok() {
            b"winner A!"
        } else {
            b"winner B!"
        };
        assert_eq!(reader.read_metadata("a:race.bin").unwrap(), winner);
        let claims = Arc::new(Mutex::new(BTreeSet::new()));
        let reservations = Arc::clone(&claims);
        let strict = StorageWriter::strict_backup(
            reader,
            Arc::new(move |addr, _, _| Ok(reservations.lock().unwrap().insert(addr.to_owned()))),
        )
        .unwrap();
        let input = root.join("input.bin");
        std::fs::write(&input, payload).unwrap();
        crate::commands::put_sealed_with_storage(
            &strict,
            "no-rclone",
            &input,
            vec!["a:".into(), "b:".into()],
            1,
            1,
            crate::models::Placement::RoundRobin,
            1,
            1,
            0,
            Some(suffix.into()),
            None,
        )
        .unwrap();
        for store in fixed.values() {
            assert!(store.capabilities().list.is_supported());
            let page = store.list(&ctx, "", None).unwrap();
            assert_eq!(page.entries.len(), 1);
            assert!(page.entries[0].is_dir);
            assert_eq!(page.entries[0].key.as_str(), suffix);
            assert!(page.next_page.is_none());
            assert!(store.list(&ctx, "", Some("page")).is_err());
            assert!(store.list(&ctx, "fixture-archive/", None).is_err());
        }
        let key = format!("{suffix}/manifest.json");
        let first = strict.reader().read_metadata(&format!("a:{key}")).unwrap();
        assert_eq!(
            first,
            strict.reader().read_metadata(&format!("b:{key}")).unwrap()
        );
        let manifest: crate::models::Manifest = serde_json::from_slice(&first).unwrap();
        let output = root.join("restore.bin");
        crate::commands::get_manifest_with_storage(strict.reader(), &manifest, &output, 1, 1)
            .unwrap();
        assert_eq!(std::fs::read(output).unwrap(), payload);
        assert_eq!(claims.lock().unwrap().len(), 3);
        let wrong = PinnedSsh::new(
            Path::new("/usr/bin/ssh"),
            "127.0.0.1",
            port,
            &user,
            &root.join("test_client"),
            &root.join("wrong_test_pin"),
        )
        .unwrap();
        assert!(AtomicSftp::encrypted(
            BackendId::new("wrong-key").unwrap(),
            wrong,
            root.join("replica-a").to_str().unwrap().into(),
            cipher
        )
        .is_err());
        // This protected fixture config points only to the two local ciphertext
        // directories. Exercise the pre-existing rclone reader on the new objects.
        let local_config = root.join("compatibility-rclone-fixture.conf");
        let obscured = crate::crypt::obscure::obscure("synthetic-sftp-cipher-only").unwrap();
        std::fs::write(&local_config, format!("[a]\ntype = crypt\nremote = {}\npassword = {}\n\n[b]\ntype = crypt\nremote = {}\npassword = {}\n", root.join("replica-a").display(), obscured, root.join("replica-b").display(), obscured)).unwrap();
        let legacy =
            StorageReader::with_rclone_context(crate::storage::rclone::RcloneContext::new(
                std::path::PathBuf::from("/opt/homebrew/bin/rclone"),
                crate::storage::rclone::ConfigSelection::File(local_config),
            ));
        assert_eq!(legacy.read_metadata(&format!("a:{key}")).unwrap(), first);
        let output = root.join("legacy-restore.bin");
        crate::commands::get_manifest_with_storage(&legacy, &manifest, &output, 1, 1).unwrap();
        assert_eq!(std::fs::read(output).unwrap(), payload);

        let bound = auth();
        let path = root.join("correct_test_pin");
        let mut changed = std::fs::read(&path).unwrap();
        changed.extend_from_slice(b"# synthetic changed trust input\n");
        std::fs::write(&path, &changed).unwrap();
        assert!(
            bound.connect().is_err(),
            "changed pin should fail before spawning SSH"
        );
        println!("STRICT_SFTP_COMPAT: legacy_rclone_restore_exact=true changed_pin_refused=true");
        println!("STRICT_SFTP_BACKUP: alias_race_single_winner=true replicas_exact=2 restore_exact=true wrong_pin_refused=true");
    }
}
