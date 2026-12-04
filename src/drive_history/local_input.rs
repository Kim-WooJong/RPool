//! Opens only a regular local file; the selected path is never reopened after validation.
use anyhow::{ensure, Result};
use std::{fs::File, path::Path};

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn open_regular(path: &Path) -> Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
    use std::path::Component;
    use std::{fs::OpenOptions, io};
    let mut parts = path.components().peekable();
    ensure!(
        parts.next() == Some(Component::RootDir),
        "copy requires an absolute local path"
    );
    let mut parent = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open("/")?;
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            anyhow::bail!("invalid local path")
        };
        let name = CString::new(name.as_bytes())?;
        let last = parts.peek().is_none();
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | libc::O_NONBLOCK
            | if last { 0 } else { libc::O_DIRECTORY };
        // SAFETY: the directory fd and terminated name live for the call.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: a successful openat returns an owned fd.
        parent = unsafe { File::from_raw_fd(fd) };
        if last {
            ensure!(
                parent.metadata()?.is_file(),
                "copy requires a regular local file"
            );
            super::export_local::check_volume(&parent, path)?;
            return Ok(parent);
        }
    }
    anyhow::bail!("copy requires a file")
}

#[cfg(windows)]
pub(super) fn open_regular(path: &Path) -> Result<File> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    ensure!(
        path.is_absolute()
            && matches!(path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            && path
                .components()
                .all(|part| !matches!(part, Component::ParentDir)),
        "copy requires an absolute local drive path"
    );
    let mut directories: Vec<_> = path.ancestors().skip(1).collect();
    directories.reverse();
    let mut pinned = Vec::new();
    for parent in directories {
        let handle = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(parent)?;
        let metadata = handle.metadata()?;
        ensure!(
            metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "copy does not follow junctions or links"
        );
        pinned.push(handle);
    }
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "copy requires a regular local file, not a link"
    );
    super::export_local::check_volume(&file, path)?;
    Ok(file)
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(super) fn open_regular(_: &Path) -> Result<File> {
    anyhow::bail!("copy from a local file is not supported on this platform")
}

#[cfg(all(test, unix))]
#[test]
fn local_input_rejects_links_in_the_leaf_and_ancestors() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let actual = root.join("actual");
    std::fs::create_dir(&actual).unwrap();
    std::fs::write(actual.join("regular"), b"test").unwrap();
    std::os::unix::fs::symlink(&actual, root.join("parent-link")).unwrap();
    std::os::unix::fs::symlink(actual.join("regular"), root.join("file-link")).unwrap();
    assert!(open_regular(&actual.join("regular")).is_ok());
    assert!(open_regular(&root.join("parent-link/regular")).is_err());
    assert!(open_regular(&root.join("file-link")).is_err());
    assert!(open_regular(&actual).is_err());
}
