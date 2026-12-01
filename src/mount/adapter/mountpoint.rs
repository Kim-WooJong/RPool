//! Mountpoint validation and virtual-drive preflight checks.

use super::*;

/// Checks anchor, cache and target paths before mounting: absolute, non-overlapping, target
/// outside the workspace, empty and not already a mountpoint (Windows: unused drive letter).
/// Called by `MountProcess::start` before and after building the command.
pub(crate) fn validate_mountpoint(config: &MountConfig) -> Result<()> {
    if !config.anchor_dir.is_absolute() || !config.cache_dir.is_absolute() {
        bail!("mount source and cache must be absolute paths");
    }
    let source = config
        .anchor_dir
        .canonicalize()
        .context("mount source directory does not exist")?;
    if !source.is_dir() {
        bail!("mount source must be a directory");
    }
    let cache = normalized_existing_or_parent(&config.cache_dir)?;
    if source.starts_with(&cache) || cache.starts_with(&source) {
        bail!("mount source and VFS cache must not overlap");
    }
    #[cfg(windows)]
    validate_free_drive_letter(&config.target)?;
    #[cfg(not(windows))]
    {
        if !config.target.is_absolute() {
            bail!("mount target must be an absolute directory");
        }
        let metadata =
            std::fs::symlink_metadata(&config.target).context("mount target must already exist")?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            bail!("mount target must be a real directory, not a symlink");
        }
        let target = config.target.canonicalize()?;
        let workspace = source
            .parent()
            .context("mount source needs a workspace parent")?;
        if target.starts_with(workspace) || workspace.starts_with(&target) {
            bail!("mount target must be outside the entire workspace, including metadata");
        }
        if target != config.target {
            bail!("mount target must use its canonical path without symlink components");
        }
        if target.starts_with(&source)
            || source.starts_with(&target)
            || target.starts_with(&cache)
            || cache.starts_with(&target)
        {
            bail!("mount target must not overlap source or cache");
        }
        if std::fs::read_dir(&target)?.next().is_some() {
            bail!("mount target directory must be empty");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let Some(parent) = target.parent() {
                if metadata.dev() != std::fs::metadata(parent)?.dev() {
                    bail!("mount target is already a filesystem mountpoint");
                }
            }
        }
    }
    Ok(())
}

/// Check drive-letter occupancy without opening a drive or its filesystem.
#[cfg(windows)]
pub(crate) fn validate_free_drive_letter(target: &Path) -> Result<()> {
    let value = target.to_string_lossy();
    let [letter, b':'] = value.as_bytes() else {
        bail!("Windows mount target must be an unused drive letter, such as R:");
    };
    if !letter.is_ascii_alphabetic() {
        bail!("Windows mount target must be an unused drive letter, such as R:");
    }
    // Unlike Path::exists, GetLogicalDrives also sees inaccessible/removable drives.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLogicalDrives() -> u32;
    }
    // SAFETY: no arguments or pointers, just a snapshot of the drive-letter mask.
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        bail!("cannot determine occupied Windows drive letters");
    }
    let index = letter.to_ascii_uppercase() - b'A';
    if mask & (1u32 << index) != 0 {
        bail!("mount drive letter is already in use");
    }
    Ok(())
}

/// Canonical path, or canonical parent plus file name when `path` does not exist yet.
pub(super) fn normalized_existing_or_parent(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return Ok(path.canonicalize()?);
    }
    let parent = path
        .parent()
        .context("cache needs a parent directory")?
        .canonicalize()?;
    let name = path.file_name().context("cache needs a directory name")?;
    Ok(parent.join(name))
}

/// What a live recorded rclone `pid` of the mount recorded in
/// `root/.rpool/mount-identity.json` turned out to be.
#[cfg(unix)]
enum RecordedPid {
    /// It now runs something else: the PID was reused after rclone ended.
    Reused,
    /// It was this workspace's orphan and has been stopped and unmounted.
    Stopped,
    /// This workspace's rclone still runs with a live owner (or no record).
    Active,
}

/// Classifies a live recorded `pid`, stopping it when it is this workspace's
/// orphaned rclone (see `orphan`). A reused PID is never signalled.
#[cfg(unix)]
fn stop_orphan_of(root: &Path, pid: u32) -> Result<RecordedPid> {
    let Some(identity) = super::lease::read_identity(&root.join(".rpool"))? else {
        return Ok(RecordedPid::Active);
    };
    if !super::orphan::runs_workspace_mount(pid, &identity.cache) {
        return Ok(RecordedPid::Reused);
    }
    Ok(
        if super::orphan::stop_orphan(pid, &identity.cache, &identity.target)? {
            RecordedPid::Stopped
        } else {
            RecordedPid::Active
        },
    )
}

/// Called before reconnecting an existing DAV endpoint to an orphaned rclone.
/// A recorded rclone that still runs is stopped when it is this workspace's
/// orphan, else refused; an unknown launch is refused while any rclone of
/// this workspace runs. Everything else is decided by `MountLease::prepare_for_mount`.
pub(crate) fn preflight_virtual(root: &Path) -> Result<()> {
    let path = root.join(".rpool/mount-process.json");
    reject_link(&path)?;
    if path.exists() {
        let lease: LeaseState = serde_json::from_slice(&std::fs::read(&path)?)?;
        match lease {
            LeaseState::Running { pid } | LeaseState::ShutdownUncertain { pid }
                if process_alive(pid)? =>
            {
                // The rclone of a mount whose RPool was killed: stop it cleanly
                // (only when provably this workspace's orphan, see `orphan`).
                // A reused PID leaves the lease to `MountLease::prepare_for_mount`.
                #[cfg(unix)]
                match stop_orphan_of(root, pid)? {
                    RecordedPid::Reused => return Ok(()),
                    RecordedPid::Stopped => {
                        std::fs::remove_file(&path)?;
                        sync_metadata_directory(path.parent().context("lease parent missing")?)?;
                        return Ok(());
                    }
                    RecordedPid::Active => {}
                }
                bail!("previous mount PID {pid} is still active")
            }
            LeaseState::Launching => {
                #[cfg(unix)]
                if let Some(identity) = super::lease::read_identity(&root.join(".rpool"))? {
                    if !super::release::no_workspace_rclone(&identity.cache)? {
                        bail!("an rclone mount of this workspace from an interrupted launch is still running; stop it before mounting again (cache retained)");
                    }
                }
                #[cfg(not(unix))]
                bail!("uncertain previous mount launch; preserve cache and inspect process")
            }
            _ => {}
        }
    }
    Ok(())
}

/// Login leaves any previous lease untouched, including after an unclean exit.
pub(crate) fn preflight_login(root: &Path) -> Result<()> {
    let path = root.join(".rpool/mount-process.json");
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("Cannot check previous mount lease"),
        Ok(_) => bail!("Login mount found a previous mount lease; mount manually to review it"),
    }
}

/// Retain the same startup policy throughout cache recovery and WebDAV setup.
pub(crate) fn preflight_mount(root: &Path, login_mount: bool) -> Result<()> {
    if login_mount {
        preflight_login(root)
    } else {
        preflight_virtual(root)
    }
}
