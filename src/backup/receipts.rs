//! Write-ahead claims for a single resumable backup run. A claim says nothing
//! about whether the remote mutation was attempted or succeeded.

use super::run;
use crate::drive_history::export_local::{identity, LocalRoot};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    path::Path,
    sync::Arc,
};

const VERSION: u8 = 1;
const CLAIM_LIMIT: u64 = 4096;

#[derive(Clone)]
pub(super) struct Receipts {
    dir: Arc<LocalRoot>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    version: u8,
    address_id: String,
    size: u64,
    hash: String,
}

impl Receipts {
    /// The caller owns the lifecycle and durable creation of this existing
    /// private directory. Do not replace or remove it while a handle is live.
    pub(super) fn open(dir: &Path) -> Result<Self> {
        let dir = run::receipt_directory(dir).context("open backup receipt directory")?;
        Ok(Self {
            dir: Arc::new(dir),
        })
    }

    /// `true` authorizes the first attempt. `false` requires remote
    /// verification, never replay. An error authorizes no mutation and may
    /// leave a claim (e.g. if the directory flush failed after publication).
    pub(super) fn claim(&self, address: &str, size: u64, hash: &str) -> Result<bool> {
        let address_id = blake3::hash(address.as_bytes()).to_hex().to_string();
        let name = format!("{address_id}.json");
        let check = |prior: Claim| -> Result<()> {
            ensure!(prior.version == VERSION, "unknown backup receipt version");
            ensure!(prior.address_id == address_id, "misplaced backup receipt");
            ensure!(
                prior.size == size && prior.hash == hash,
                "conflicting bytes for an existing backup receipt"
            );
            // Another claimant, or an earlier failed call, may have published
            // the record without yet successfully flushing the directory.
            self.sync_publication()
        };
        if let Some(prior) = self.read_claim(&name, None)? {
            check(prior)?;
            return Ok(false);
        }

        let bytes = serde_json::to_vec(&Claim {
            version: VERSION,
            address_id: address_id.clone(),
            size,
            hash: hash.into(),
        })?;
        // Match the mount durable-JSON staging/sync order, but never use its
        // replacing rename: a concurrent claimant must not lose its record.
        ensure!(bytes.len() as u64 <= CLAIM_LIMIT, "backup receipt too large");
        let mut temp = run::receipt_temp(&self.dir).context("stage backup receipt")?;
        let original = identity(temp.as_file())?;
        temp.write_all(&bytes).context("write backup receipt")?;
        temp.as_file().sync_all().context("flush backup receipt")?;
        self.dir.check_path()?;
        let published = match publish_new(temp, &self.dir.path().join(&name)) {
            Ok(()) => Some(original),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
            Err(error) => return Err(error).context("publish backup receipt"),
        };
        // Even the winner must see its own protected, complete marker before
        // authorizing dispatch. Never recreate a missing or ambiguous winner.
        let prior = self
            .read_claim(&name, published)?
            .context("published backup receipt disappeared")?;
        check(prior)?;
        Ok(published.is_some())
    }

    /// Find an existing possibly-dispatched link without creating a marker.
    pub(super) fn has_dispatch(&self, address: &str, size: u64, hash: &str) -> Result<bool> {
        let address_id = blake3::hash(address.as_bytes()).to_hex().to_string();
        let name = format!("{address_id}.json");
        let Some(prior) = self.read_claim(&name, None)? else {
            return Ok(false);
        };
        ensure!(
            prior.version == VERSION && prior.address_id == address_id,
            "invalid backup dispatch marker"
        );
        ensure!(
            prior.size == size && prior.hash == hash,
            "conflicting bytes for an existing backup dispatch marker"
        );
        Ok(true)
    }

    fn sync_publication(&self) -> Result<()> {
        #[cfg(unix)]
        self.dir
            .directory()
            .sync_all()
            .context("flush backup receipt directory")?;
        self.dir.check_path()
    }

    fn read_claim(&self, name: &str, expected: Option<(u64, u64)>) -> Result<Option<Claim>> {
        let Some(file) = run::receipt_file(&self.dir, name).context("open backup receipt")? else {
            return Ok(None);
        };
        if let Some(expected) = expected {
            ensure!(
                identity(&file)? == expected,
                "published backup receipt changed"
            );
        }
        let mut bytes = Vec::new();
        file.take(CLAIM_LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= CLAIM_LIMIT, "backup receipt too large");
        let claim = serde_json::from_slice(&bytes).context("decode backup receipt")?;
        Ok(Some(claim))
    }
}

#[cfg(not(windows))]
fn publish_new(temp: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    temp.persist_noclobber(path)
        .map(drop)
        .map_err(|error| error.error)
}

#[cfg(windows)]
fn publish_new(temp: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<u16>>()
    };
    // CREATE_NEW gave us a protected, non-temporary file without delete
    // sharing. Close it for rename, retaining cleanup on publication failure.
    let temp = temp.into_temp_path();
    let from = wide(&temp);
    let to = wide(path);
    // SAFETY: terminated names under one pinned directory. No replace or copy.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::Barrier, thread};

    fn fixture() -> (tempfile::TempDir, LocalRoot) {
        let temp = tempfile::tempdir().unwrap();
        let root = LocalRoot::open(temp.path()).unwrap();
        (temp, root.create_child("receipts").unwrap())
    }

    #[test]
    fn claims_survive_reopen_and_reject_conflicting_bytes() {
        let (_temp, dir) = fixture();
        let address = "remote:opaque/object";
        let receipts = Receipts::open(dir.path()).unwrap();
        assert!(receipts.claim(address, 42, "hash").unwrap());
        drop(receipts);

        let receipts = Receipts::open(dir.path()).unwrap();
        assert!(!receipts.claim(address, 42, "hash").unwrap());
        assert!(receipts.claim(address, 43, "hash").is_err());
        assert!(receipts.claim(address, 42, "different").is_err());
        assert!(!receipts.claim(address, 42, "hash").unwrap());
        let entries = fs::read_dir(dir.path())
            .unwrap()
            .collect::<io::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert!(!fs::read_to_string(entries[0].path())
            .unwrap()
            .contains(address));
        assert!(receipts.claim("another object", 42, "hash").unwrap());
    }

    #[test]
    fn concurrent_handles_have_exactly_one_winner() {
        let (_temp, dir) = fixture();
        let start = Barrier::new(8);
        let handles: Vec<_> = (0..8)
            .map(|_| Receipts::open(dir.path()).unwrap())
            .collect();
        thread::scope(|scope| {
            let threads: Vec<_> = handles
                .into_iter()
                .map(|receipts| {
                    let start = &start;
                    scope.spawn(move || {
                        start.wait();
                        receipts.claim("same", 12, "hash").unwrap()
                    })
                })
                .collect();
            let winners = threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .filter(|&won| won)
                .count();
            assert_eq!(winners, 1);
        });
    }

    #[test]
    fn corrupt_receipt_fails_closed_without_replacement() {
        let (_temp, dir) = fixture();
        let receipts = Receipts::open(dir.path()).unwrap();
        let id = blake3::hash(b"object").to_hex();
        let path = dir.path().join(format!("{id}.json"));
        assert!(receipts.claim("object", 42, "hash").unwrap());
        fs::write(&path, b"{").unwrap();
        assert!(receipts.claim("object", 42, "hash").is_err());
        assert_eq!(fs::read(path).unwrap(), b"{");
    }

    #[test]
    fn refuses_extra_links_and_oversized_but_parseable_claims() {
        let (_temp, dir) = fixture();
        let receipts = Receipts::open(dir.path()).unwrap();
        let id = blake3::hash(b"object").to_hex();
        let path = dir.path().join(format!("{id}.json"));
        let extra = dir.path().join("extra");
        assert!(!receipts.has_dispatch("object", 42, "hash").unwrap());
        assert!(receipts.claim("object", 42, "hash").unwrap());
        let mut bytes = fs::read(&path).unwrap();
        fs::hard_link(&path, &extra).unwrap();
        assert!(receipts.has_dispatch("object", 42, "hash").is_err());
        assert!(receipts.claim("object", 42, "hash").is_err());
        fs::remove_file(extra).unwrap();
        bytes.resize(CLAIM_LIMIT as usize + 1, b' ');
        fs::write(&path, &bytes).unwrap();
        assert!(receipts.has_dispatch("object", 42, "hash").is_err());
        assert!(receipts.claim("object", 42, "hash").is_err());
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_public_mode_links_and_a_replaced_generation() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let (_temp, dir) = fixture();
        let receipts = Receipts::open(dir.path()).unwrap();
        let id = blake3::hash(b"object").to_hex();
        let path = dir.path().join(format!("{id}.json"));
        let original = dir.path().join("original");
        assert!(receipts.claim("object", 42, "hash").unwrap());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(receipts.claim("object", 42, "hash").is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(&path, &original).unwrap();
        symlink(&original, &path).unwrap();
        assert!(receipts.has_dispatch("object", 42, "hash").is_err());
        assert!(receipts.claim("object", 42, "hash").is_err());
        fs::remove_file(original).unwrap();
        assert!(receipts.claim("object", 42, "hash").is_err());
        fs::rename(dir.path(), dir.path().with_file_name("moved")).unwrap();
        fs::create_dir(dir.path()).unwrap();
        assert!(receipts.has_dispatch("object", 42, "hash").is_err());
        assert!(receipts.claim("object", 42, "hash").is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
