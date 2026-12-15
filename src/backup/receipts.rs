//! Write-ahead claims for a single resumable backup run. A claim says nothing
//! about whether the remote mutation was attempted or succeeded.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
};

const VERSION: u8 = 1;

#[derive(Clone)]
pub(super) struct Receipts {
    dir: PathBuf,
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
        ensure!(
            fs::symlink_metadata(dir)
                .context("inspect backup receipt directory")?
                .is_dir(),
            "backup receipt directory must be a real directory"
        );
        let dir = dir
            .canonicalize()
            .context("resolve backup receipt directory")?;
        Ok(Self { dir })
    }

    /// `true` authorizes the first attempt. `false` requires remote
    /// verification, never replay. An error authorizes no mutation and may
    /// leave a claim (e.g. if the directory flush failed after publication).
    pub(super) fn claim(&self, address: &str, size: u64, hash: &str) -> Result<bool> {
        let address_id = blake3::hash(address.as_bytes()).to_hex().to_string();
        let path = self.dir.join(format!("{address_id}.json"));
        let check = |prior: Claim| -> Result<bool> {
            ensure!(prior.version == VERSION, "unknown backup receipt version");
            ensure!(prior.address_id == address_id, "misplaced backup receipt");
            ensure!(
                prior.size == size && prior.hash == hash,
                "conflicting bytes for an existing backup receipt"
            );
            // Another claimant, or an earlier failed call, may have published
            // the record without yet successfully flushing the directory.
            self.sync_publication()?;
            Ok(false)
        };
        if let Some(prior) = read_claim(&path)? {
            return check(prior);
        }

        let bytes = serde_json::to_vec(&Claim {
            version: VERSION,
            address_id: address_id.clone(),
            size,
            hash: hash.into(),
        })?;
        // Match the mount durable-JSON staging/sync order, but never use its
        // replacing rename: a concurrent claimant must not lose its record.
        let mut temp =
            tempfile::NamedTempFile::new_in(&self.dir).context("stage backup receipt")?;
        temp.write_all(&bytes).context("write backup receipt")?;
        temp.as_file().sync_all().context("flush backup receipt")?;
        match publish_new(temp, &path) {
            Ok(()) => {
                self.sync_publication()?;
                Ok(true)
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                check(read_claim(&path)?.context("concurrent backup receipt disappeared")?)
            }
            Err(error) => Err(error).context("publish backup receipt"),
        }
    }

    /// Find an existing possibly-dispatched link without creating a marker.
    pub(super) fn has_dispatch(&self, address: &str, size: u64, hash: &str) -> Result<bool> {
        let address_id = blake3::hash(address.as_bytes()).to_hex().to_string();
        let path = self.dir.join(format!("{address_id}.json"));
        let Some(prior) = read_claim(&path)? else {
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
        File::open(&self.dir)
            .and_then(|dir| dir.sync_all())
            .context("flush backup receipt directory")?;
        Ok(())
    }
}

fn read_claim(path: &Path) -> Result<Option<Claim>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(metadata.is_file(), "backup receipt must be a regular file"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspect backup receipt"),
    }
    let file = File::open(path).context("open backup receipt")?;
    let claim = serde_json::from_reader(BufReader::new(file)).context("decode backup receipt")?;
    Ok(Some(claim))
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
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, SetFileAttributesW, FILE_ATTRIBUTE_NORMAL, MOVEFILE_WRITE_THROUGH,
    };

    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<u16>>()
    };
    let from = wide(temp.path());
    let to = wide(path);
    // SAFETY: both paths are live, NUL-terminated wide strings. Clear the
    // temporary attribute as tempfile's persist does. Same-directory move,
    // with no replace/copy flag; write-through requests durable publication.
    unsafe {
        if SetFileAttributesW(from.as_ptr(), FILE_ATTRIBUTE_NORMAL) == 0
            || MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Barrier, thread};

    #[test]
    fn claims_survive_reopen_and_reject_conflicting_bytes() {
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
        let receipts = Receipts::open(dir.path()).unwrap();
        let id = blake3::hash(b"object").to_hex();
        let path = dir.path().join(format!("{id}.json"));
        fs::write(&path, b"{").unwrap();
        assert!(receipts.claim("object", 42, "hash").is_err());
        assert_eq!(fs::read(path).unwrap(), b"{");
    }
}
