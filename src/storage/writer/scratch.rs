//! Plaintext staging shared by fixed backup writes and restores.
use super::StorageReader;
use anyhow::Result;
use std::path::Path;

#[cfg(all(windows, feature = "strict-sftp-candidate"))]
use crate::drive_history::export_local::{user_temp_dir, LocalRoot, PrivateDir};

pub(crate) struct Scratch {
    // Field order matters: remove only our fresh subtree (including partial
    // parity groups) before releasing the pinned, non-recursive ACL parent.
    work: tempfile::TempDir,
    #[cfg(all(windows, feature = "strict-sftp-candidate"))]
    _parent: Option<PrivateDir>,
}

impl Scratch {
    pub(crate) fn new(_reader: &StorageReader) -> Result<Self> {
        #[cfg(all(windows, feature = "strict-sftp-candidate"))]
        if _reader.is_frozen() {
            return Self::private();
        }
        Ok(Self {
            work: tempfile::tempdir()?,
            #[cfg(all(windows, feature = "strict-sftp-candidate"))]
            _parent: None,
        })
    }

    #[cfg(all(windows, feature = "strict-sftp-candidate"))]
    fn private() -> Result<Self> {
        // The protected owner/SYSTEM ACL is inheritable from creation. Never
        // fall back to ambient TEMP if the known folder or ACL is unavailable.
        let parent = LocalRoot::open(&user_temp_dir()?)?.private_dir()?;
        let work = tempfile::tempdir_in(parent.path())?;
        Ok(Self {
            work,
            _parent: Some(parent),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        self.work.path()
    }
}

#[cfg(all(test, windows, feature = "strict-sftp-candidate"))]
#[test]
fn partial_parity_lives_until_last_owner_and_cleanup_spares_siblings() -> Result<()> {
    use std::{fs, sync::Arc};
    let owner = Arc::new(Scratch::private()?);
    let parent = owner.path().parent().unwrap().to_owned();
    let sibling = tempfile::NamedTempFile::new_in(&parent)?;
    let group = owner.path().join("g00000000");
    fs::create_dir(&group)?;
    let part = group.join("p000.bin");
    fs::write(&part, b"partial")?;
    let worker = owner.clone();
    drop(owner);
    assert!(part.is_file());
    drop(worker);
    assert!(!group.try_exists()?);
    assert!(sibling.path().is_file());
    sibling.close()?;
    fs::remove_dir(parent)?;
    Ok(())
}
