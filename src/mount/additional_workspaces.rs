//! Durable coverage of additional GUI workspaces for destructive local operations.
//! The pool's additional-mount gate must be held by the caller throughout.
use super::namespace::{durable_json, Namespace};
use super::pool_transition::{lock_workspace_transition, TransitionLock};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
struct Record {
    workspace: PathBuf,
    /// Proved clean with both workspace locks held; reopen resets this first.
    settled: bool,
}

fn directory(config: &Path, pool: &str) -> PathBuf {
    config
        .join("additional-mount-workspaces")
        .join(blake3::hash(pool.as_bytes()).to_hex().to_string())
}

fn canonical_target(workspace: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(workspace)?;
    let parent = path
        .parent()
        .context("additional workspace has no parent")?;
    let leaf = path
        .file_name()
        .context("additional workspace has no name")?;
    let expected = parent.canonicalize()?.join(leaf);
    match expected.symlink_metadata() {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(expected.canonicalize()?),
        Ok(_) => bail!("additional workspace must be a real directory"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(expected),
        Err(e) => Err(e.into()),
    }
}

fn name(workspace: &Path) -> Result<String> {
    let path = workspace
        .to_str()
        .context("additional workspace path is not UTF-8")?;
    Ok(format!("{}.json", blake3::hash(path.as_bytes()).to_hex()))
}

pub(crate) fn is_tracked(config: &Path, pool: &str, workspace: &Path) -> Result<bool> {
    let dir = directory(config, pool);
    match dir.symlink_metadata() {
        Ok(m) => ensure!(
            m.is_dir() && !m.file_type().is_symlink(),
            "unexpected additional workspace registry"
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    // Ordinary existing aliases resolve as they did before this feature.
    let resolved = match workspace.canonicalize() {
        Ok(resolved) => resolved,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => canonical_target(workspace)?,
        Err(e) => return Err(e.into()),
    };
    if resolved.to_str().is_none() {
        return Ok(false); // only UTF-8 workspaces can have a recorded connection
    }
    let path = dir.join(name(&resolved)?);
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && !m.file_type().is_symlink() => Ok(true),
        Ok(_) => bail!("unexpected additional workspace record"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Called after the workspace is initialized and locked, before serving I/O.
pub(crate) fn remember(config: &Path, pool: &str, workspace: &Path) -> Result<()> {
    let workspace = canonical_target(workspace)?;
    let dir = directory(config, pool);
    fs::create_dir_all(&dir)?;
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "additional workspace registry is not a real directory"
    );
    durable_json(
        &dir.join(name(&workspace)?),
        &Record {
            workspace,
            settled: false,
        },
    )?;
    #[cfg(unix)]
    {
        File::open(
            dir.parent()
                .context("additional workspace registry has no parent")?,
        )?
        .sync_all()?;
        File::open(config)?.sync_all()?;
    }
    Ok(())
}

fn require_empty(path: &Path, must_exist: bool) -> Result<()> {
    match path.symlink_metadata() {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {
            ensure!(
                fs::read_dir(path)?.next().is_none(),
                "additional workspace still has local spool or recovered cache data"
            );
        }
        Err(e) if !must_exist && e.kind() == std::io::ErrorKind::NotFound => (),
        Ok(_) => bail!("additional workspace has an unexpected storage path"),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn virtual_lock(workspace: &Path) -> Result<File> {
    let path = workspace.join("virtual.lock");
    ensure!(
        path.symlink_metadata()?.is_file(),
        "additional workspace lock is not a regular file"
    );
    let lock = OpenOptions::new().read(true).write(true).open(path)?;
    lock.try_lock().context("an additional workspace is open")?;
    Ok(lock)
}

fn require_quiescent(workspace: &Path) -> Result<()> {
    let state = Namespace::load_existing(workspace)?;
    ensure!(
        state.pending.is_empty()
            && state.move_outbox.is_empty()
            && state
                .committed_intents
                .values()
                .all(|id| state.published.contains(id))
            && state
                .events
                .iter()
                .all(|(id, event)| event.device != state.device || state.published.contains(id))
            && state
                .folder_records
                .iter()
                .all(|(id, folder)| folder.device != state.device
                    || state.folders_published.contains(id)),
        "additional workspace has unpublished changes; sync it from the same workspace first"
    );
    super::spool::only_verified_published_images(&workspace.join("spool"), &state)?;
    super::cache_recovery::ensure_vfs_cache_clean(&workspace.join("vfs-cache"))?;
    require_empty(&workspace.join("recovered-native-cache"), false)
}

/// After a successful tracked run. Caller still owns the transition lock and
/// the pool shared gate. The virtual drive has dropped its own lock.
pub(crate) fn settle(config: &Path, pool: &str, workspace: &Path) -> Result<()> {
    let workspace = canonical_target(workspace)?;
    let record = directory(config, pool).join(name(&workspace)?);
    let saved: Record = crate::utils::read_json(&record)?;
    ensure!(
        saved.workspace == workspace,
        "additional workspace record identity changed"
    );
    let _workspace_lock = virtual_lock(&workspace)?;
    require_quiescent(&workspace)?;
    durable_json(
        &record,
        &Record {
            workspace,
            settled: true,
        },
    )
}

/// Hold other uncertain workspaces offline throughout the destructive operation.
pub(crate) fn protect_inactive(
    config: &Path,
    pool: &str,
    current: Option<&Path>,
) -> Result<Vec<(TransitionLock, File)>> {
    let dir = directory(config, pool);
    match dir.symlink_metadata() {
        Ok(m) => ensure!(
            m.is_dir() && !m.file_type().is_symlink(),
            "unexpected additional workspace registry"
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    }
    let current = current.map(canonical_target).transpose()?;
    let mut held = Vec::new();
    for file in fs::read_dir(&dir)? {
        let file = file?;
        let path = file.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let m = path.symlink_metadata()?;
        ensure!(
            m.is_file() && !m.file_type().is_symlink() && m.len() <= 32768,
            "invalid additional workspace record"
        );
        let Record { workspace, settled } = crate::utils::read_json(&path)?;
        ensure!(
            file.file_name() == name(&workspace)?.as_str(),
            "additional workspace record identity mismatch"
        );
        if current.as_ref() == Some(&workspace) {
            continue;
        }
        // An existing path is still inspected: an offline writer need not have used mount.
        if settled
            && workspace
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            continue;
        }
        let original = || {
            format!("unsettled additional workspace {}; restore it at its original location and sync it", workspace.display())
        };
        ensure!(
            workspace.is_absolute()
                && workspace.canonicalize().with_context(original)? == workspace
                && workspace.symlink_metadata()?.is_dir(),
            "{}",
            original()
        );
        let transition = lock_workspace_transition(&workspace)?;
        let lock = virtual_lock(&workspace)?;
        require_quiescent(&workspace).with_context(|| {
            format!(
                "additional workspace {} cannot be cleared",
                workspace.display()
            )
        })?;
        held.push((transition, lock));
    }
    Ok(held)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_spool_bytes_may_remain_without_discarding_or_rehashing_unknown_data() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap().join("extra");
        let config = temp.path().join("config");
        let drive = super::super::virtual_drive::fixture(&workspace);
        let bytes = b"published test image";
        let intent = drive.begin("file").unwrap();
        let image = drive.spool_path(&intent);
        fs::write(&image, bytes).unwrap();
        drive.seal(intent).unwrap();
        let sealed = drive.state.lock().unwrap().pending[0].clone();
        drive
            .commit_uploaded(&sealed, Some(super::super::virtual_tests::content(bytes)))
            .unwrap();
        {
            let mut state = drive.state.lock().unwrap();
            let id = state.committed_intents[&sealed.id].clone();
            state.published.insert(id);
            state.save(&workspace).unwrap();
        }
        drop(drive);
        remember(&config, "P", &workspace).unwrap();
        settle(&config, "P", &workspace).unwrap();
        assert_eq!(fs::read(&image).unwrap(), bytes);
        fs::write(&image, vec![b'!'; bytes.len()]).unwrap();
        assert!(protect_inactive(&config, "P", None).is_err());
    }

    #[test]
    fn downloaded_event_does_not_block_but_local_unpublished_folder_does() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap().join("extra");
        let config = temp.path().join("config");
        let drive = super::super::virtual_drive::fixture(&workspace);
        {
            let mut state = drive.state.lock().unwrap();
            state.version = 6;
            let peer = super::super::shared_model::Event {
                version: 1,
                path: "from-peer".into(),
                worker: "peer".into(),
                device: "cd".repeat(32),
                parents: vec![],
                moved: None,
                content: Some(super::super::virtual_tests::content(b"peer image")),
            };
            state.events.insert(peer.id().unwrap(), peer);
            state.save(&workspace).unwrap();
        }
        drop(drive);
        remember(&config, "P", &workspace).unwrap();
        settle(&config, "P", &workspace).unwrap();
        let mut state = Namespace::load_existing(&workspace).unwrap();
        state.add_folder("new-folder").unwrap();
        state.save(&workspace).unwrap();
        assert!(settle(&config, "P", &workspace).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn ordinary_workspace_alias_finds_the_same_registry_entry() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let workspace = temp.path().join("workspace");
        let alias = temp.path().join("alias");
        fs::create_dir(&workspace).unwrap();
        std::os::unix::fs::symlink(&workspace, &alias).unwrap();
        assert!(!is_tracked(&config, "P", &alias).unwrap());
        remember(&config, "P", &workspace).unwrap();
        assert!(is_tracked(&config, "P", &alias).unwrap());
    }

    #[test]
    fn inactive_extra_workspace_is_locked_and_unverified_spool_blocks_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let work = root.path().canonicalize().unwrap().join("extra");
        fs::create_dir(&work).unwrap();
        drop(super::super::virtual_drive::fixture(&work));
        remember(&config, "Main", &work).unwrap();
        let locks = protect_inactive(&config, "Main", None).unwrap();
        assert_eq!(locks.len(), 1);
        assert!(lock_workspace_transition(&work).is_err());
        drop(locks);
        fs::write(work.join("spool").join("unassessed"), b"synthetic").unwrap();
        assert!(protect_inactive(&config, "Main", None).is_err());
        assert!(protect_inactive(&config, "other", None).unwrap().is_empty());
    }

    #[test]
    fn clean_vfs_can_settle_but_reopening_or_dirty_vfs_remains_protected() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let work = root.path().canonicalize().unwrap().join("extra");
        drop(super::super::virtual_drive::fixture(&work));
        let meta = work.join("vfs-cache/vfsMeta/webdav");
        fs::create_dir_all(&meta).unwrap();
        fs::create_dir_all(work.join("vfs-cache/vfs/webdav")).unwrap();
        fs::write(
            meta.join("synthetic"),
            br#"{"Size":3,"Rs":null,"Dirty":false}"#,
        )
        .unwrap();
        remember(&config, "P", &work).unwrap();
        settle(&config, "P", &work).unwrap();
        let parked = root.path().join("parked");
        fs::rename(&work, &parked).unwrap();
        assert!(protect_inactive(&config, "P", None).unwrap().is_empty());
        fs::rename(&parked, &work).unwrap();
        fs::write(
            meta.join("synthetic"),
            br#"{"Size":3,"Rs":null,"Dirty":true}"#,
        )
        .unwrap();
        assert!(protect_inactive(&config, "P", None).is_err());
        remember(&config, "P", &work).unwrap();
        assert!(settle(&config, "P", &work).is_err());
        assert!(protect_inactive(&config, "P", None).is_err());
        fs::rename(&work, &parked).unwrap();
        assert!(protect_inactive(&config, "P", None).is_err());
    }
}
