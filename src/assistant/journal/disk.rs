//! Private, local, no-replace storage. No directory enumeration, stale-lock
//! cleanup, truncation, repair or fallback to a different profile.
use crate::drive_history::export_local::LocalRoot;
use crate::mount::offline::inspection as safe;
use anyhow::{ensure, Context, Result};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

/// Changing this namespace would reset the fence for every previously used ID.
pub(super) const SCOPE: &str = "assistant-attempts-v1";
/// At most 32 + 4 * 64 bytes of fields plus five delimiters.
const LIMIT: u64 = 293;

/// Inspect the original override: app_config_dir canonicalizes it, which would
/// hide symlink ancestors and could access a UNC path before validation.
pub(super) fn profile() -> Result<PathBuf> {
    match std::env::var_os("RPOOL_CONFIG_DIR") {
        Some(raw) => Ok(raw.into()),
        None => crate::config::app_config_dir(),
    }
}

/// Unlike offline store destinations, the profile may live under `.config`.
/// Check the spelling and drive before inspecting any directory component.
fn config(path: &Path) -> Result<LocalRoot> {
    let text = path.to_str().context("invalid assistant profile path")?;
    ensure!(
        path.is_absolute()
            && path.file_name().is_some()
            && !text.starts_with("//")
            && !text.chars().any(char::is_control)
            && !text.split(['/', '\\']).any(|s| matches!(s, "." | "..")),
        "unsafe assistant profile path"
    );
    #[cfg(windows)]
    {
        use std::path::Prefix;
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            anyhow::bail!("local assistant profile required")
        };
        let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
            anyhow::bail!("UNC and device profiles refused")
        };
        let root = [u16::from(letter), 58, 92, 0];
        // SAFETY: root is a terminated drive letter, colon and backslash.
        ensure!(
            unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED,
            "fixed local assistant profile required"
        );
    }
    for part in path.components() {
        if let Component::Normal(name) = part {
            let name = name
                .to_str()
                .context("invalid assistant profile component")?;
            ensure!(
                !name.contains([':', '\\']) && !name.ends_with([' ', '.']),
                "unsafe assistant profile component"
            );
        }
    }
    safe::directory(path)
}

/// Only true absence of a child of a checked parent counts as not found.
fn child(parent: &LocalRoot, name: &str) -> Result<Option<LocalRoot>> {
    parent.check_path()?;
    if safe::metadata(&parent.path().join(name))?.is_none() {
        return Ok(None);
    }
    let dir = safe::child(parent, name)?;
    safe::owner_only(dir.directory(), true)?;
    Ok(Some(dir))
}

/// Do not create even the journal root during inspection.
pub(super) fn lookup(profile: &Path, id: &str) -> Result<Option<LocalRoot>> {
    let config = config(profile)?;
    let Some(scope) = child(&config, SCOPE)? else {
        return Ok(None);
    };
    child(&scope, id)
}

/// Race only on initializing the common namespace. For the job itself mkdir
/// must win outright; an existing entry of *any* kind consumes the ID.
pub(super) fn claim(profile: &Path, id: &str) -> Result<LocalRoot> {
    exclusive(profile, SCOPE, id)
}

/// A fresh attempt ID cannot spend a prior review twice. Only the digest of
/// the review identifies its claim, in a separate local namespace.
pub(super) fn reserve_preview(profile: &Path, token: &str) -> Result<()> {
    let key = blake3::derive_key(
        "RPool assistant consumed backup preview v1",
        token.as_bytes(),
    );
    let name = blake3::Hash::from(key).to_hex();
    let dir = exclusive(profile, "assistant-previews-v1", name.as_str())?;
    publish(&dir, "claimed", b"consumed\n")
}

fn exclusive(profile: &Path, namespace: &str, id: &str) -> Result<LocalRoot> {
    let config = config(profile)?;
    let scope = match child(&config, namespace)? {
        Some(scope) => scope,
        None => match config.create_child(namespace) {
            Ok(scope) => scope,
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::AlreadyExists) =>
            {
                child(&config, namespace)?.context("assistant journal disappeared")?
            }
            Err(e) => return Err(e),
        },
    };
    safe::owner_only(scope.directory(), true)?;
    // Also sync when another process just created the common namespace.
    #[cfg(unix)]
    config.directory().sync_all()?;
    let dir = scope
        .create_child(id)
        .context("cannot claim assistant job ID")?;
    safe::owner_only(dir.directory(), true)?;
    #[cfg(unix)]
    scope.directory().sync_all()?;
    Ok(dir)
}

/// Reject writable, linked, non-private and wrong-volume entries on every open.
pub(super) fn file(dir: &LocalRoot, name: &str) -> Result<Option<File>> {
    safe::owner_only(dir.directory(), true)?;
    let opened = safe::file(dir, name)?;
    if let Some(f) = &opened {
        safe::owner_only(f, false)?;
        ensure!(
            f.metadata()?.permissions().readonly(),
            "writable assistant record"
        );
    }
    Ok(opened)
}

/// Bound the actual read as well as the initial length.
pub(super) fn read(dir: &LocalRoot, name: &str) -> Result<Option<String>> {
    let Some(f) = file(dir, name)? else {
        return Ok(None);
    };
    let length = f.metadata()?.len();
    ensure!(
        (1..=LIMIT).contains(&length),
        "invalid assistant receipt size"
    );
    let mut body = String::new();
    f.take(LIMIT + 1).read_to_string(&mut body)?;
    ensure!(body.len() as u64 == length, "assistant receipt changed");
    Ok(Some(body))
}

/// Seal the private inode before its name becomes visible to readers.
fn seal(file: &mut File, bytes: &[u8]) -> Result<()> {
    safe::owner_only(file, false)?;
    file.write_all(bytes)?;
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(true);
    file.set_permissions(permissions)?;
    Ok(())
}

/// LocalRoot flushes the staged inode and installs it only under a free name.
#[cfg(not(windows))]
pub(super) fn publish(dir: &LocalRoot, name: &str, bytes: &[u8]) -> Result<()> {
    safe::owner_only(dir.directory(), true)?;
    dir.install_new(name, |f| seal(f, bytes))?;
    dir.directory().sync_all()?;
    dir.check_path()
}

/// Windows has no ordinary directory fsync. Keep staging inside the exclusive
/// claim and use a write-through move without copy or replacement flags.
#[cfg(windows)]
pub(super) fn publish(dir: &LocalRoot, name: &str, bytes: &[u8]) -> Result<()> {
    use crate::drive_history::export_local::create_windows_private_file_at;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, FILE_ATTRIBUTE_NORMAL, MOVEFILE_WRITE_THROUGH,
    };
    dir.check_path()?;
    safe::owner_only(dir.directory(), true)?;
    let pending = dir.path().join(format!("{name}.pending"));
    let mut f = create_windows_private_file_at(&pending, 0, FILE_ATTRIBUTE_NORMAL)?;
    seal(&mut f, bytes)?;
    f.sync_all()?;
    drop(f);
    dir.check_path()?;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (from, to) = (wide(&pending), wide(&dir.path().join(name)));
    // SAFETY: both paths are terminated and relative to the same pinned directory.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    dir.check_path()
}
