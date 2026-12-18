//! Linux and macOS dispatch. Everything is resolved against the pinned folder
//! descriptor; the opener is an absolute system binary that receives one
//! absolute path argument and a minimal environment.
use super::format;
use crate::drive_history::export_local::LocalRoot;
use anyhow::{ensure, Context, Result};
use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
// Test builds compile the real opener out: nothing below can spawn a process.
#[cfg(not(test))]
use std::os::unix::process::CommandExt;
use std::path::Path;
#[cfg(not(test))]
use std::process::{Child, Command, Stdio};
#[cfg(not(test))]
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

/// Variables a desktop opener legitimately needs. Everything
/// else (tokens, rclone/pool settings, proxies, ...) is not passed on.
#[cfg(not(test))]
const KEEP_ENV: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "XDG_DATA_DIRS",
    "XDG_DATA_HOME",
    "XDG_CONFIG_DIRS",
    "XDG_CONFIG_HOME",
    "DESKTOP_SESSION",
    "DBUS_SESSION_BUS_ADDRESS",
    "KDE_FULL_SESSION",
    "KDE_SESSION_VERSION",
    "GNOME_DESKTOP_SESSION_ID",
];

#[derive(PartialEq, Eq)]
struct Sealed {
    dev: u64,
    ino: u64,
    size: u64,
    mode: u32,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

fn sealed(meta: &std::fs::Metadata) -> Sealed {
    Sealed {
        dev: meta.dev(),
        ino: meta.ino(),
        size: meta.len(),
        mode: meta.mode() & 0o7777,
        mtime: (meta.mtime(), meta.mtime_nsec()),
        ctime: (meta.ctime(), meta.ctime_nsec()),
    }
}

pub(super) fn run(
    root: &LocalRoot,
    name: &str,
    hash: &str,
    size: u64,
    approved: (u64, u64),
    dispatched: &mut bool,
) -> Result<()> {
    // SAFETY: geteuid has no parameters and retains nothing.
    let user = unsafe { libc::geteuid() };
    let folder = root.directory().metadata()?;
    ensure!(
        folder.is_dir() && folder.uid() == user && folder.mode() & 0o077 == 0,
        "the snapshot folder is not private to this user"
    );
    let mut file = open_at(root, name)
        .context("cannot open the private snapshot (it must be one regular file, not a link)")?;
    super::check_approval(&file, approved)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.uid() == user
            && meta.nlink() == 1
            && meta.dev() == folder.dev()
            && meta.len() == size,
        "the snapshot is not the exact single regular file that was approved"
    );
    clear_nonblock(&file)?;
    let before = sealed(&meta);
    let head = format::verify_stream(&mut file, size, hash)?;
    format::check_document(name, &head)?;
    recheck(root, name, &file, &before)?;
    #[cfg(target_os = "macos")]
    ensure_quarantine(&file, root, name)?;
    #[cfg(target_os = "linux")]
    {
        ensure!(user != 0, "do not open snapshots as root");
        reject_file_capabilities(&file)?;
    }
    let mode: libc::mode_t = 0o400;
    // SAFETY: the descriptor is owned by file. This is the private copy only.
    if unsafe { libc::fchmod(file.as_raw_fd(), mode) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let seal = sealed(&file.metadata()?);
    ensure!(
        seal.mode == 0o400 && seal.size == size && seal.mtime == before.mtime,
        "the snapshot changed while it was checked"
    );
    recheck(root, name, &file, &seal)?;
    dispatch(&root.path().join(name), dispatched)
}

fn open_at(root: &LocalRoot, name: &str) -> Result<File> {
    let leaf = CString::new(name)?;
    // SAFETY: the pinned folder fd and NUL-terminated leaf live for the call.
    // O_NOFOLLOW refuses a link; O_NONBLOCK keeps a swapped-in FIFO from hanging.
    let fd = unsafe {
        libc::openat(
            root.directory().as_raw_fd(),
            leaf.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: a successful openat returns a new descriptor owned here.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn clear_nonblock(file: &File) -> Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: plain flag query/update on an owned descriptor.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(())
}

/// The name must still be the very same, unchanged inode in the same pinned
/// folder immediately before the opener resolves it by path.
fn recheck(root: &LocalRoot, name: &str, file: &File, seal: &Sealed) -> Result<()> {
    root.check_path()?;
    let leaf = CString::new(name)?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fd and name are valid for the call; stat has room for the struct.
    if unsafe {
        libc::fstatat(
            root.directory().as_raw_fd(),
            leaf.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: successful fstatat initialized stat.
    let stat = unsafe { stat.assume_init() };
    ensure!(
        stat.st_dev as u64 == seal.dev
            && stat.st_ino as u64 == seal.ino
            && stat.st_mode as u32 & libc::S_IFMT as u32 == libc::S_IFREG as u32,
        "the snapshot name was replaced; nothing was opened"
    );
    ensure!(
        sealed(&file.metadata()?) == *seal,
        "the snapshot changed just before opening; nothing was opened"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn reject_file_capabilities(file: &File) -> Result<()> {
    // SAFETY: probing the attribute size with a null buffer is allowed.
    let n = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            b"security.capability\0".as_ptr().cast(),
            std::ptr::null_mut(),
            0,
        )
    };
    if n >= 0 {
        anyhow::bail!("the file carries elevated file capabilities");
    }
    let error = io::Error::last_os_error();
    ensure!(
        matches!(error.raw_os_error(), Some(libc::ENODATA | libc::ENOTSUP)),
        "cannot check file capabilities: {error}"
    );
    Ok(())
}

/// "Downloaded" marker, so Gatekeeper/LaunchServices and quarantine-aware
/// apps treat the copy as coming from outside. An existing marker is kept
/// unless it already carries the user-approved bit, which is cleared.
#[cfg(target_os = "macos")]
fn ensure_quarantine(file: &File, root: &LocalRoot, name: &str) -> Result<()> {
    const NAME: &[u8] = b"com.apple.quarantine\0";
    let mut old = [0_u8; 512];
    // SAFETY: the buffer is writable for the stated size; NAME is NUL terminated.
    let got = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            NAME.as_ptr().cast(),
            old.as_mut_ptr().cast(),
            old.len(),
            0,
            0,
        )
    };
    if got > 0 {
        let flags = std::str::from_utf8(&old[..got as usize])
            .ok()
            .and_then(|t| t.split(';').next())
            .and_then(|f| u32::from_str_radix(f, 16).ok());
        if flags.is_some_and(|f| f & 0x0040 == 0) {
            return Ok(());
        }
    }
    let mut id = [0_u8; 16];
    getrandom::fill(&mut id).map_err(|e| anyhow::anyhow!("no random source: {e}"))?;
    let uuid = format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        id[0], id[1], id[2], id[3], id[4], id[5], id[6] & 0x0F | 0x40, id[7], id[8] & 0x3F | 0x80,
        id[9], id[10], id[11], id[12], id[13], id[14], id[15]
    );
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let value = format!("0081;{secs:x};RPool;{uuid}");
    // SAFETY: value and NAME outlive the call.
    let set = unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            NAME.as_ptr().cast(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if set == 0 {
        return Ok(());
    }
    // Some kernels refuse it through a read-only descriptor; fall back to the
    // exact path (not following links). recheck() pins identity afterwards.
    let path = CString::new(root.path().join(name).into_os_string().into_encoded_bytes())?;
    // SAFETY: path, NAME and value are valid for the call.
    let set = unsafe {
        libc::setxattr(
            path.as_ptr(),
            NAME.as_ptr().cast(),
            value.as_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    ensure!(
        set == 0,
        "cannot mark the snapshot as downloaded (quarantine): {}",
        io::Error::last_os_error()
    );
    Ok(())
}

#[cfg(not(test))]
fn system_opener() -> Result<&'static str> {
    let tool = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "/usr/bin/xdg-open"
    };
    let meta = std::fs::metadata(tool).with_context(|| format!("{tool} is not available"))?;
    ensure!(
        meta.is_file() && meta.uid() == 0 && meta.mode() & 0o022 == 0,
        "{tool} is not a trusted system file"
    );
    Ok(tool)
}

#[cfg(not(test))]
fn confine(command: &mut Command) {
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    for key in KEEP_ENV {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
}

/// Hand only the absolute document path to the trusted system opener.
#[cfg(not(test))]
fn dispatch(path: &Path, dispatched: &mut bool) -> Result<()> {
    ensure!(path.is_absolute(), "internal error: relative path");
    let tool = system_opener()?;
    let mut command = Command::new(tool);
    command
        .arg(path)
        .current_dir(path.parent().context("invalid snapshot path")?);
    confine(&mut command);
    let child = command
        .spawn()
        .with_context(|| format!("cannot start {tool}"))?;
    *dispatched = true;
    finish(child)
}

#[cfg(test)]
fn dispatch(path: &Path, dispatched: &mut bool) -> Result<()> {
    *dispatched = true;
    tests::record(path)
}

#[cfg(not(test))]
fn finish(mut child: Child) -> Result<()> {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success(),
                "the system could not open the file ({status})"
            );
            return Ok(());
        }
        if Instant::now() >= end {
            // Some handlers stay in the foreground; do not leave a zombie.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
