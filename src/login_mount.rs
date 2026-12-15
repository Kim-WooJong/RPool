//! Machine-local, opt-in login mounts. The desktop trigger never contains pool inputs.
mod registration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Saved, explicitly approved target. GUI profiles remain the source of execution options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Consent {
    /// Absolute local workspace used before enabling.
    pub(crate) workspace: PathBuf,
    /// Target directory or a Windows drive letter.
    pub(crate) mountpoint: PathBuf,
    /// The selected pool's resolved cloud destinations, hashed to avoid duplicating addresses.
    destinations: String,
    /// Preserve read-only intent even if the GUI changes or native support disappears.
    pub(crate) read_only: bool,
    /// rclone executable resolved in the interactive user's environment.
    pub(crate) rclone: PathBuf,
}

/// One grant per named pool; an empty/missing store authorizes no mount.
pub(crate) type Choices = BTreeMap<String, Consent>;

/// Desktop overrides do not necessarily survive logon. Do not register them by accident.
fn check_environment() -> Result<()> {
    for name in ["RPOOL_CONFIG_DIR", "RCLONE_CONFIG"] {
        if std::env::var_os(name).is_some() {
            bail!("Login mounting requires the default configuration location ({name} is set)");
        }
    }
    Ok(())
}

/// Independent from the portable pool store and Windows roaming AppData.
fn local_dir() -> Result<PathBuf> {
    let path = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("rpool"))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|p| PathBuf::from(p).join("Library/Application Support/rpool"))
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .filter(|p| Path::new(p).is_absolute())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))
            .map(|p| p.join("rpool"))
    };
    path.filter(|p| p.is_absolute())
        .context("Cannot determine the local login settings directory")
}

/// Defaults to empty only when the file is absent; corrupt state never authorizes a launch.
fn read_at(dir: &Path) -> Result<Choices> {
    let bytes = match fs::read(dir.join("login-mounts.json")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Choices::new()),
        Err(e) => return Err(e).context("Read login mount settings"),
    };
    serde_json::from_slice(&bytes).context("Invalid login mount settings")
}

/// Atomic replacement; a failed write leaves the last approved choices intact.
fn save_at(dir: &Path, choices: &Choices) -> Result<()> {
    write_atomic(
        &dir.join("login-mounts.json"),
        &serde_json::to_vec_pretty(choices)?,
    )
}

/// Atomically write an application-owned file, in the same filesystem as its destination.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("Missing settings directory")?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

/// Serialize changes to the local choices and their single desktop trigger.
fn update_lock(dir: &Path) -> Result<File> {
    fs::create_dir_all(dir)?;
    let file = lock_file(&dir.join("login-mounts.lock"))?;
    file.try_lock()
        .context("Another RPool is changing login mount settings")?;
    Ok(file)
}

/// Open an advisory lock without truncating or deleting its inode.
fn lock_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?)
}

/// The GUI reads from disk on startup, not through portable or GUI settings.
pub(crate) fn choices() -> Result<Choices> {
    read_at(&local_dir()?)
}

/// An opt-in login GUI instance owns this lock until exit; desktop duplicate dispatch is ignored.
pub(crate) fn launch_lock() -> Result<Option<File>> {
    check_environment()?;
    let dir = local_dir()?;
    if read_at(&dir)?.is_empty() {
        return Ok(None);
    }
    let file = lock_file(&dir.join("login-launch.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Approve a previously initialized workspace and ensure that the next login can start the GUI.
pub(crate) fn enable(
    pool: &str,
    workspace: &Path,
    mountpoint: &Path,
    read_only: bool,
    rclone: &str,
) -> Result<()> {
    check_environment()?;
    let dir = local_dir()?;
    let consent = Consent {
        workspace: workspace.into(),
        mountpoint: mountpoint.into(),
        destinations: destinations(pool)?,
        read_only,
        rclone: find_rclone(rclone)?,
    };
    ensure_workspace(pool, workspace)?;
    ensure_target(mountpoint)?;
    let _guard = update_lock(&dir)?;
    let mut choices = read_at(&dir)?;
    registration::enable()?;
    choices.insert(pool.into(), consent);
    // If this fails with no earlier choices, any residual trigger exits without mounting.
    save_at(&dir, &choices)
}

/// Drop permission first. A leftover desktop trigger has no effect when there are no choices.
pub(crate) fn disable(pool: &str) -> Result<()> {
    check_environment()?;
    let dir = local_dir()?;
    let _guard = update_lock(&dir)?;
    let mut choices = read_at(&dir)?;
    choices.remove(pool);
    save_at(&dir, &choices)?;
    if choices.is_empty() {
        registration::disable()?;
    }
    Ok(())
}

/// Forget consent before removing a saved pool, even if the name is reused later.
pub(crate) fn before_pool_removal(pool: &str) -> Result<()> {
    if std::env::var_os("RPOOL_CONFIG_DIR").is_some() {
        return Ok(()); // Overrides are never registered for login.
    }
    let Ok(dir) = local_dir() else { return Ok(()) };
    if !dir.join("login-mounts.json").try_exists()? {
        return Ok(());
    }
    let _guard = update_lock(&dir)?;
    let mut choices = read_at(&dir)?;
    if choices.remove(pool).is_some() {
        save_at(&dir, &choices)?;
    }
    Ok(())
}

/// Find the executable at enable time so a minimal desktop PATH does not change it.
fn find_rclone(value: &str) -> Result<PathBuf> {
    let requested = Path::new(value);
    if requested.is_absolute() && executable(requested) {
        return Ok(requested.to_path_buf());
    }
    if requested.components().count() == 1 && !requested.as_os_str().is_empty() {
        if let Some(path) = std::env::var_os("PATH") {
            for directory in std::env::split_paths(&path).filter(|p| p.is_absolute()) {
                let item = directory.join(requested);
                if executable(&item) {
                    return Ok(item);
                }
                if cfg!(windows)
                    && item.extension().is_none()
                    && executable(&item.with_extension("exe"))
                {
                    return Ok(item.with_extension("exe"));
                }
            }
        }
    }
    bail!("rclone could not be found; select its absolute executable path in Settings")
}

/// Accept a regular executable file; never use a Windows shell wrapper for login mounts.
fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    }
    #[cfg(not(any(unix, windows)))]
    false
}

/// Consent is invalidated if the saved pool disappears or its resolved destinations change.
fn destinations(pool: &str) -> Result<String> {
    let store = crate::pool::load_pool_store()?;
    let definition = store
        .pools
        .get(pool)
        .ok_or_else(|| anyhow!("Saved pool no longer exists: {pool}"))?;
    let mut remotes = crate::remote_root::apply_remote_roots(definition.remotes.clone())?;
    remotes.sort();
    Ok(blake3::hash(&serde_json::to_vec(&remotes)?)
        .to_hex()
        .to_string())
}

/// The binding fields needed before cloud calls or any auto-creation of a workspace.
#[derive(Deserialize)]
struct Binding {
    /// Existing online drive format.
    version: u32,
    /// The workspace's bound name.
    pool: String,
}

/// Login startup must never create or reassign a workspace.
fn ensure_workspace(pool: &str, workspace: &Path) -> Result<()> {
    if !workspace.is_absolute() || !workspace.is_dir() {
        bail!("Login mount needs an existing absolute workspace; mount manually first");
    }
    let marker = workspace.join("virtual.json");
    if !fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file()) {
        bail!("Workspace has no regular RPool binding; mount manually first");
    }
    let binding: Binding =
        crate::utils::read_json(&marker).context("Read existing workspace binding")?;
    if binding.pool != pool || binding.version != crate::mount::virtual_drive::FORMAT_VERSION {
        bail!("Workspace is not bound to this RPool drive; mount manually first");
    }
    Ok(())
}

/// A target must not depend on the desktop process's working directory.
fn ensure_target(target: &Path) -> Result<()> {
    if cfg!(windows) {
        let Some(letters) = target.to_str().map(str::as_bytes) else {
            bail!("Invalid drive letter")
        };
        if !matches!(letters, [letter, b':'] if letter.is_ascii_alphabetic()) {
            bail!("Login mount needs a Windows drive letter such as R:");
        }
    } else if !target.is_absolute() {
        bail!("Login mount needs an absolute mount folder");
    }
    Ok(())
}

/// Enforce effective arguments again in the mount child, before opening the drive.
pub(crate) fn authorize(args: &crate::cli::MountArgs, rclone: &str) -> Result<()> {
    check_environment()?;
    let saved = choices()?;
    let consent = saved
        .get(&args.pool)
        .context("This pool is no longer approved for login mounting")?;
    let target = args
        .mountpoint
        .as_deref()
        .context("Login mount requires a target")?;
    if args.workspace != consent.workspace
        || target != consent.mountpoint
        || args.native_read_only != consent.read_only
        || Path::new(rclone) != consent.rclone
        || !executable(&consent.rclone)
        || destinations(&args.pool)? != consent.destinations
    {
        bail!("Login mount settings changed; approve the pool again in Drive");
    }
    ensure_workspace(&args.pool, &args.workspace)?;
    preflight_start(&args.workspace, target)
}

/// Check the lease first: stat on a disconnected NFS mount can hang on macOS.
pub(crate) fn preflight_start(workspace: &Path, target: &Path) -> Result<()> {
    crate::mount::adapter::preflight_login(workspace)?;
    ensure_free_target(target)
}

/// Test the target without stopping any existing mount. Also used just before attaching.
pub(crate) fn ensure_free_target(target: &Path) -> Result<()> {
    ensure_target(target)?;
    #[cfg(windows)]
    {
        crate::mount::adapter::validate_free_drive_letter(target)?;
    }
    #[cfg(unix)]
    {
        #[cfg(target_os = "macos")]
        if crate::mount::adapter::macos_mount_source(target)?.is_some() {
            bail!("Login target is already mounted; it will not be replaced");
        }
        let canonical = target
            .canonicalize()
            .context("Login mount folder no longer exists")?;
        #[cfg(target_os = "macos")]
        if canonical != target && crate::mount::adapter::macos_mount_source(&canonical)?.is_some() {
            bail!("Login target is already mounted; it will not be replaced");
        }
        #[cfg(target_os = "linux")]
        if linux_mountinfo_has(&fs::read("/proc/self/mountinfo")?, &canonical) {
            bail!("Login target is already mounted; it will not be replaced");
        }
        if fs::read_dir(&canonical)?.next().is_some() {
            bail!("Login mount folder must be empty");
        }
    }
    Ok(())
}

/// Linux mountinfo uses octal escapes for space, tab, newline and backslash in paths.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn linux_mountinfo_has(table: &[u8], target: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut encoded = Vec::new();
    for &byte in target.as_os_str().as_bytes() {
        match byte {
            b' ' => encoded.extend_from_slice(br"\040"),
            b'\t' => encoded.extend_from_slice(br"\011"),
            b'\n' => encoded.extend_from_slice(br"\012"),
            b'\\' => encoded.extend_from_slice(br"\134"),
            _ => encoded.push(byte),
        }
    }
    table
        .split(|&b| b == b'\n')
        .any(|row| row.split(|&b| b == b' ').nth(4) == Some(encoded.as_slice()))
}

/// Exclude login/manual races before cloud work, without excluding existing manual peers.
pub(crate) fn pool_gate(config: &Path, pool: &str, automatic: bool) -> Result<File> {
    let dir = config.join("mount-start-locks");
    fs::create_dir_all(&dir)?;
    let file = lock_file(&dir.join(blake3::hash(pool.as_bytes()).to_hex().to_string()))?;
    if automatic {
        file.try_lock()
    } else {
        file.try_lock_shared()
    }
    .context("A mount of this pool conflicts with a login mount")?;
    Ok(file)
}

/// Extra GUI mounts take this guard shared; physical cleanup and membership
/// transitions take it exclusively. The child owns it even if its GUI exits.
pub(crate) fn additional_mount_gate(config: &Path, pool: &str, offline: bool) -> Result<File> {
    let dir = config.join("additional-mount-locks");
    fs::create_dir_all(&dir)?;
    let file = lock_file(&dir.join(blake3::hash(pool.as_bytes()).to_hex().to_string()))?;
    if offline {
        file.try_lock().context(
            "An additional GUI mount is active; unmount it before cleanup or a pool transition",
        )?;
    } else {
        file.try_lock_shared().context("Pool cleanup or a pool transition is active; retry the additional mount after it finishes")?;
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_mount_guard_excludes_cleanup_in_both_orders() {
        let dir = tempfile::tempdir().unwrap();
        let extra = additional_mount_gate(dir.path(), "P", false).unwrap();
        let second = additional_mount_gate(dir.path(), "P", false).unwrap();
        assert!(additional_mount_gate(dir.path(), "P", true).is_err());
        assert!(additional_mount_gate(dir.path(), "Q", true).is_ok());
        drop((extra, second));
        let offline = additional_mount_gate(dir.path(), "P", true).unwrap();
        assert!(additional_mount_gate(dir.path(), "P", false).is_err());
        drop(offline);
        assert!(additional_mount_gate(dir.path(), "P", false).is_ok());
    }

    #[test]
    fn login_mount_gate_preserves_manual_peers_and_rejects_automatic_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let first = pool_gate(dir.path(), "P", false).unwrap();
        let second = pool_gate(dir.path(), "P", false).unwrap();
        assert!(pool_gate(dir.path(), "P", true).is_err());
        assert!(pool_gate(dir.path(), "Q", true).is_ok());
        drop((first, second));
        let login = pool_gate(dir.path(), "P", true).unwrap();
        assert!(pool_gate(dir.path(), "P", false).is_err());
        assert!(pool_gate(dir.path(), "P", true).is_err());
        drop(login);
        assert!(pool_gate(dir.path(), "P", false).is_ok());
    }

    #[test]
    fn login_mount_never_initializes_or_reassigns_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("existing");
        assert!(ensure_workspace("P", &workspace).is_err());
        assert!(!workspace.exists());
        fs::create_dir(&workspace).unwrap();
        assert!(ensure_workspace("P", &workspace).is_err());
        fs::write(
            workspace.join("virtual.json"),
            br#"{"version":6,"pool":"P"}"#,
        )
        .unwrap();
        assert!(ensure_workspace("P", &workspace).is_ok());
        assert!(ensure_workspace("Q", &workspace).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn login_mount_rejects_nonempty_and_already_attached_targets() {
        let target = tempfile::tempdir().unwrap();
        assert!(ensure_free_target(target.path()).is_ok());
        fs::write(target.path().join("keep"), b"existing data").unwrap();
        assert!(ensure_free_target(target.path()).is_err());
        assert_eq!(
            fs::read(target.path().join("keep")).unwrap(),
            b"existing data"
        );
        assert!(linux_mountinfo_has(
            r"12 11 0:52 / /mnt/한\040글\134disk rw - fuse drive".as_bytes(),
            Path::new("/mnt/한 글\\disk")
        ));
        assert!(!linux_mountinfo_has(
            br"12 11 0:52 / /mnt/rpool-copy rw - fuse drive",
            Path::new("/mnt/rpool")
        ));
        #[cfg(target_os = "macos")]
        assert!(ensure_free_target(Path::new("/"))
            .unwrap_err()
            .to_string()
            .contains("already mounted"));
    }

    #[test]
    fn login_mount_does_not_recover_any_unclean_lease() {
        let dir = tempfile::tempdir().unwrap();
        let metadata = dir.path().join(".rpool");
        fs::create_dir(&metadata).unwrap();
        let record = metadata.join("mount-process.json");
        for text in [
            format!(r#"{{"state":"running","pid":{}}}"#, std::process::id()),
            r#"{"state":"launching"}"#.to_owned(),
            r#"{"state":"shutdown-uncertain","pid":0}"#.to_owned(),
        ] {
            fs::write(&record, &text).unwrap();
            // The target is deliberately invalid; the prior lease must be checked first.
            let error =
                preflight_start(dir.path(), Path::new("invalid-relative-target")).unwrap_err();
            assert!(error.to_string().contains("previous mount lease"));
            assert_eq!(fs::read_to_string(&record).unwrap(), text);
        }
    }

    #[test]
    fn login_mount_choices_are_explicit_and_failed_reads_are_not_consent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_at(dir.path()).unwrap().is_empty());
        let grant = Consent {
            workspace: "work".into(),
            mountpoint: "target".into(),
            destinations: "digest".into(),
            read_only: true,
            rclone: "rclone".into(),
        };
        save_at(dir.path(), &Choices::from([("P".into(), grant.clone())])).unwrap();
        assert_eq!(read_at(dir.path()).unwrap().get("P"), Some(&grant));
        save_at(dir.path(), &Choices::new()).unwrap();
        assert!(read_at(dir.path()).unwrap().is_empty());
        fs::write(dir.path().join("login-mounts.json"), "{").unwrap();
        assert!(read_at(dir.path()).is_err());
    }
}
