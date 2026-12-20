//! Single-level, name-only directory observations relative to a pinned handle.
//!
//! Fixed child names are opened with `openat(O_DIRECTORY | O_NOFOLLOW)` on the
//! repository descriptor, so no path is re-resolved and no link is followed.
//! Entries are only named and `fstatat`ed without following links; no lock or
//! snapshot file is ever opened, and names never leave this module.
use super::{LockState, ENTRIES};
use crate::drive_history::export_local::identity;
use anyhow::{ensure, Context, Result};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};

/// Restic object names: exactly 64 lowercase hexadecimal ASCII characters.
pub(super) fn object_name(name: &[u8]) -> bool {
    name.len() == 64 && name.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Open one fixed child directory on the same volume. `Ok(None)` only for
/// true absence; a link, file or other error is never reported as absent.
fn child(root: &File, name: &CStr) -> Result<Option<File>> {
    // SAFETY: live pinned parent descriptor, one terminated component, no creation.
    let fd = unsafe {
        libc::openat(
            root.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(error.into());
    }
    // SAFETY: the successful openat returned an owned descriptor.
    let dir = unsafe { File::from_raw_fd(fd) };
    ensure!(
        identity(&dir)?.0 == identity(root)?.0,
        "nested volume refused"
    );
    Ok(Some(dir))
}

fn clear_errno() {
    // SAFETY: the thread-local errno slot is always valid for the calling thread.
    #[cfg(target_os = "linux")]
    unsafe {
        *libc::__errno_location() = 0;
    }
    // SAFETY: as above, via the platform accessor.
    #[cfg(target_os = "macos")]
    unsafe {
        *libc::__error() = 0;
    }
}

/// A private duplicate of a directory descriptor, read from its start.
struct Listing(*mut libc::DIR);

impl Drop for Listing {
    fn drop(&mut self) {
        // SAFETY: owned stream from fdopendir; closes the duplicate exactly once.
        unsafe { libc::closedir(self.0) };
    }
}

impl Listing {
    fn open(dir: &File) -> Result<Self> {
        // SAFETY: duplicate a live descriptor; the copy is owned below.
        let fd = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: fd is an owned directory descriptor; on success the stream owns it.
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            // SAFETY: fdopendir failed, so fd is still ours to close.
            unsafe { libc::close(fd) };
            return Err(error.into());
        }
        // SAFETY: valid stream; a duplicate shares the offset, so start over.
        unsafe { libc::rewinddir(stream) };
        Ok(Self(stream))
    }

    /// Next name other than `.` and `..`; `Ok(None)` only at a clean end.
    fn entry(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            clear_errno();
            // SAFETY: valid stream owned by self.
            let entry = unsafe { libc::readdir(self.0) };
            if entry.is_null() {
                let error = io::Error::last_os_error();
                ensure!(error.raw_os_error() == Some(0), "directory listing failed");
                return Ok(None);
            }
            // SAFETY: readdir returned a live entry with a terminated name.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if name != b"." && name != b".." {
                return Ok(Some(name.to_vec()));
            }
        }
    }
}

/// One probe. Any well-formed entry is a lock; anything else is unknown.
fn lock_state(root: &File) -> Result<LockState> {
    let Some(dir) = child(root, c"locks")? else {
        return Ok(LockState::NoneObserved);
    };
    let mut list = Listing::open(&dir)?;
    let mut unexpected = false;
    for _ in 0..=ENTRIES {
        match list.entry()? {
            None if unexpected => return Ok(LockState::Unknown),
            None => return Ok(LockState::NoneObserved),
            Some(name) if object_name(&name) => {
                regular(&dir, &name, identity(&dir)?.0)?;
                return Ok(LockState::Present);
            }
            Some(_) => unexpected = true,
        }
    }
    Ok(LockState::Unknown)
}

/// Presence of lock entries only; any failure is `Unknown`, never "none".
pub(super) fn locks(root: &File) -> LockState {
    lock_state(root).unwrap_or(LockState::Unknown)
}

/// A single-link regular file (no following) on the observed directory's volume.
#[allow(clippy::unnecessary_cast)]
fn regular(dir: &File, name: &[u8], device: u64) -> Result<()> {
    let name = CString::new(name)?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: live directory descriptor, terminated single name, writable stat.
    let rc = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: successful fstatat initialized stat.
    let stat = unsafe { stat.assume_init() };
    ensure!(
        (stat.st_mode & libc::S_IFMT) == libc::S_IFREG
            && stat.st_dev as u64 == device
            && stat.st_nlink == 1,
        "unexpected repository entry"
    );
    Ok(())
}

/// Directory identity and sorted names; every entry must be a strictly named
/// regular file and there may be at most `ENTRIES` of them.
fn snapshot_names(root: &File) -> Result<((u64, u64), Vec<Vec<u8>>)> {
    let dir = child(root, c"snapshots")?.context("snapshots")?;
    let id = identity(&dir)?;
    let mut list = Listing::open(&dir)?;
    let mut names = Vec::new();
    while let Some(name) = list.entry()? {
        ensure!(
            names.len() < ENTRIES && object_name(&name),
            "unexpected snapshot entry"
        );
        regular(&dir, &name, id.0)?;
        names.push(name);
    }
    names.sort_unstable();
    Ok((id, names))
}

/// Count only when two complete listings of the same directory agree.
pub(super) fn snapshots(root: &File) -> Option<u32> {
    let first = snapshot_names(root).ok()?;
    let second = snapshot_names(root).ok()?;
    if first != second {
        return None;
    }
    u32::try_from(first.1.len()).ok()
}

#[cfg(test)]
#[test]
fn a_second_name_cannot_supply_a_snapshot_or_a_trusted_lock() {
    let parent = tempfile::tempdir().unwrap();
    let root = File::open(parent.path()).unwrap();
    let original = parent.path().join("other");
    std::fs::write(&original, b"synthetic").unwrap();
    for folder in ["snapshots", "locks"] {
        let dir = parent.path().join(folder);
        std::fs::create_dir(&dir).unwrap();
        std::fs::hard_link(&original, dir.join("a".repeat(64))).unwrap();
    }
    assert_eq!(snapshots(&root), None);
    assert_eq!(locks(&root), LockState::Unknown);
}
