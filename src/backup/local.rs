//! Local boundaries of a PC folder backup: a pinned source walk that never
//! follows links, other filesystems or RPool's own folders; change-detecting
//! capture into private scratch; and restore only into a newly created folder.
//!
//! Every source entry is opened relative to its already pinned parent and
//! checked against what was listed; anything unsupported fails the walk
//! instead of being skipped, so a snapshot never silently omits data.
use super::model::MAX_DEPTH;
use crate::drive_history::export_local::{identity, user_temp_dir, LocalRoot, PrivateDir};
use anyhow::{bail, ensure, Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Bounds memory for one directory listing.
const MAX_ENTRIES: usize = 1 << 20;
/// Error for a source file observed to change during capture.
const CHANGED: &str = "source file changed while it was being read; nothing was saved for it";
/// Darwin sys/stat.h: the file's data lives only in a cloud provider.
#[cfg(target_os = "macos")]
const SF_DATALESS: u32 = 0x4000_0000;

/// Opens an existing local folder to back up. The folder itself must not
/// be a link or junction; it must neither contain nor lie inside RPool's
/// configuration folder or the private temporary folder used for staging.
pub(super) fn source_root(path: &Path) -> Result<LocalRoot> {
    source_root_with(path, &reserved(true)?)
}

/// Lists the tree under `root` parent-first (sorted by name, the root itself
/// excluded) as `/`-separated relative paths: `None` for a folder, `Some`
/// for an opened regular file. Fails on links, junctions, special files,
/// nonportable or non-UTF-8 names, nested filesystems, RPool's own folders,
/// excessive depth and any folder observed to change during the walk.
pub(super) fn walk(
    root: &LocalRoot,
    mut visit: impl FnMut(&str, Option<File>) -> Result<()>,
) -> Result<()> {
    let reserved = reserved(true)?.into_iter().filter_map(|r| r.id).collect();
    walk_with(root, reserved, &mut visit)
}

/// Copies `file` from its start into the new file `dest` (never an
/// existing one; it should be inside [`scratch`]) and returns its length
/// and full BLAKE3 hex. A change of length, times or identity during the
/// read, or a cloud-only (dataless) file, is an error; `dest` is then removed.
pub(super) fn capture(mut file: File, dest: &Path) -> Result<(u64, String)> {
    let before = stamp(&file)?;
    check_regular(&file, &before)?;
    file.seek(SeekFrom::Start(0))?;
    let mut output = create_private(dest)?;
    let result = copy_hashed(&mut file, &mut output, &before, None);
    drop(output);
    if result.is_err() {
        let _ = fs::remove_file(dest);
    }
    result
}

/// Capture into an already protected, exclusively owned spool file.
pub(super) fn capture_into(
    file: File,
    output: &mut File,
    cancel: Option<&AtomicBool>,
) -> Result<(u64, String)> {
    let result = capture_chunks(file, cancel, |chunk| Ok(output.write_all(chunk)?))?;
    output.sync_all()?;
    Ok(result)
}

/// Stream a checked capture to a fallible consumer. The caller syncs its output.
pub(super) fn capture_chunks(
    mut file: File,
    cancel: Option<&AtomicBool>,
    consume: impl FnMut(&[u8]) -> Result<()>,
) -> Result<(u64, String)> {
    let before = stamp(&file)?;
    check_regular(&file, &before)?;
    file.seek(SeekFrom::Start(0))?;
    copy_hashed_chunks(&mut file, &before, cancel, consume)
}

/// Hash a stable source file without creating another plaintext copy.
pub(super) fn digest(file: File) -> Result<(u64, String)> {
    digest_with_cancel(file, None)
}

/// Allow a long local hash to stop between bounded reads.
pub(super) fn digest_with_cancel(
    mut file: File,
    cancel: Option<&AtomicBool>,
) -> Result<(u64, String)> {
    let before = stamp(&file)?;
    check_regular(&file, &before)?;
    file.seek(SeekFrom::Start(0))?;
    copy_hashed(&mut file, &mut io::sink(), &before, cancel)
}

/// Creates and pins exactly the new folder `path` under an existing,
/// protected local parent. Nothing existing (file, folder or link) is ever
/// replaced; RPool's configuration folder is refused.
pub(super) fn restore_root(path: &Path) -> Result<LocalRoot> {
    restore_root_with(path, &reserved(false)?)
}

/// A new owner-only folder in the user's protected temporary folder. Only
/// known generated names should be removed from it; it is removed on drop
/// only when empty.
pub(super) fn scratch() -> Result<PrivateDir> {
    LocalRoot::open(&user_temp_dir()?)?.private_dir()
}

/// A folder RPool writes while it runs.
struct Reserved {
    /// Canonical path (the missing tail kept as given).
    path: PathBuf,
    /// Volume and file identity, when the folder exists.
    id: Option<(u64, u64)>,
}

/// RPool's configuration folder and, with `stage`, the staging temp folder.
fn reserved(stage: bool) -> Result<Vec<Reserved>> {
    let mut dirs = vec![crate::config::app_config_dir()?];
    if stage {
        dirs.push(user_temp_dir()?);
    }
    dirs.into_iter()
        .map(|dir| {
            let path = resolve(&dir)?;
            let id = match dir_id(&path) {
                Ok(id) => Some(id),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            Ok(Reserved { path, id })
        })
        .collect()
}

/// Canonical form of the nearest existing ancestor plus the missing rest.
fn resolve(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "RPool folder path is not absolute");
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        match current.canonicalize() {
            Ok(base) => return Ok(missing.iter().rev().fold(base, |p, n| p.join(n))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(current.file_name().context("invalid RPool folder path")?);
                current = current.parent().context("invalid RPool folder path")?;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Neither inside nor containing a reserved folder, by path and by identity.
fn check_reserved(path: &Path, existing: &Path, reserved: &[Reserved]) -> Result<()> {
    let ancestors = existing
        .ancestors()
        .map(dir_id)
        .collect::<io::Result<Vec<_>>>()?;
    for dir in reserved {
        ensure!(
            !path.starts_with(&dir.path)
                && !dir.path.starts_with(path)
                && dir.id.is_none_or(|id| !ancestors.contains(&id)),
            "choose a folder that neither contains nor is inside RPool's configuration or temporary folder ({})",
            dir.path.display()
        );
    }
    Ok(())
}

/// Apply the profile boundary to a pinned external record or journal, or to a
/// selected transfer source or an unused child of an existing parent, against the
/// actual RPool configuration, including alias identities.
pub(crate) fn outside_config(path: &Path, existing_directory: &Path) -> Result<()> {
    check_reserved(path, existing_directory, &reserved(false)?)
}

/// Absolute, without `.` or `..` components.
fn plain_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|part| !matches!(part, Component::ParentDir | Component::CurDir))
}

/// Pin a selected directory and exclude links in the original path, not just the resolved target.
fn open_selection(path: &Path) -> Result<LocalRoot> {
    // A trailing slash would otherwise make symlink_metadata follow a directory link.
    let path: PathBuf = path.components().collect();
    let check = || -> Result<(u64, u64)> {
        for ancestor in path.ancestors() {
            let seen = fs::symlink_metadata(ancestor)?;
            ensure!(
                seen.is_dir() && !is_link(&seen),
                "backup paths must not contain links or junctions"
            );
        }
        Ok(dir_id(&path)?)
    };
    let expected = check()?;
    let root = LocalRoot::open(&path)?;
    ensure!(
        identity(root.directory())? == expected && check()? == expected,
        "backup folder was replaced while it was being opened"
    );
    Ok(root)
}

/// Inspect only identities of the parents of a previously validated, single-link
/// trust file. This catches alternate spellings without opening private key data.
#[cfg(all(windows,feature="windows-strict-backup"))]
pub(super) fn exclude_input(root: &LocalRoot, input: &Path) -> Result<()> {
    let source = identity(root.directory())?;
    ensure!(input.is_absolute(), "absolute trust input required");
    for parent in input.ancestors().skip(1) {
        ensure!(dir_id(parent)? != source, "backup source contains a protected input");
    }
    root.check_path()
}

/// [`source_root`] with an explicit reserved set (tests use none).
fn source_root_with(path: &Path, reserved: &[Reserved]) -> Result<LocalRoot> {
    ensure!(
        plain_absolute(path),
        "the backup source must be an absolute path without '.' or '..'"
    );
    let root = open_selection(path).context(
        "the backup source must be a real folder on a supported local disk, not a link or junction",
    )?;
    check_reserved(root.path(), root.path(), reserved)?;
    Ok(root)
}

/// [`restore_root`] with an explicit reserved set (tests use none).
fn restore_root_with(path: &Path, reserved: &[Reserved]) -> Result<LocalRoot> {
    ensure!(
        plain_absolute(path),
        "the restore folder must be an absolute path without '.' or '..'"
    );
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("the restore folder needs a valid Unicode name")?;
    let parent = path
        .parent()
        .context("the restore folder needs an existing parent folder")?;
    let parent = open_selection(parent).context(
        "the restore folder's parent must exist on a supported local disk, owned by you (or the system) and not writable by others",
    )?;
    check_reserved(&parent.path().join(name), parent.path(), reserved)?;
    // Installation stages in the private temporary folder and links or
    // moves from there; refuse a foreign volume before creating anything.
    #[cfg(any(windows, target_os = "macos"))]
    parent.check_staging_volume(&LocalRoot::open(&user_temp_dir()?)?)?;
    parent.create_child(name)
}

/// Callback receiving each relative path and, for files, the opened file.
type Visit<'a> = &'a mut dyn FnMut(&str, Option<File>) -> Result<()>;

/// A verified, opened source entry.
enum Child {
    /// A real folder on the source volume, with its path.
    Directory(File, PathBuf),
    /// A regular file.
    File(File),
}

/// State of one source walk.
struct Walker<'a> {
    /// Volume of the root; nested filesystems are not followed.
    device: u64,
    /// RPool's own folders, which must not be inside the source.
    reserved: Vec<(u64, u64)>,
    /// Receives the entries parent-first.
    visit: Visit<'a>,
}

/// [`walk`] with an explicit reserved identity set (tests use none).
fn walk_with(root: &LocalRoot, reserved: Vec<(u64, u64)>, visit: Visit<'_>) -> Result<()> {
    root.check_path()?;
    let mut walker = Walker {
        device: identity(root.directory())?.0,
        reserved,
        visit,
    };
    walker.directory(root.directory(), root.path(), "", 0)?;
    root.check_path()
        .context("the backup source folder was moved or replaced")
}

impl Walker<'_> {
    /// Reports and descends into the entries of one pinned folder, then
    /// confirms the folder's listing and times did not change.
    fn directory(&mut self, dir: &File, path: &Path, prefix: &str, depth: usize) -> Result<()> {
        let before = stamp(dir)?;
        let names = list(dir, path)?;
        for name in &names {
            let relative = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            crate::mount::namespace::valid_path(name)
                .with_context(|| format!("unsupported source name {relative:?}"))?;
            ensure!(
                depth < MAX_DEPTH,
                "source folder is nested too deeply at {relative:?}"
            );
            match self.open_child(dir, path, name, &relative)? {
                Child::Directory(child, child_path) => {
                    (self.visit)(&relative, None)?;
                    self.directory(&child, &child_path, &relative, depth + 1)?;
                }
                Child::File(file) => (self.visit)(&relative, Some(file))?,
            }
        }
        ensure!(
            stamp(dir)? == before && list(dir, path)? == names,
            "source folder {:?} changed during the backup; nothing was saved",
            if prefix.is_empty() { "." } else { prefix }
        );
        Ok(())
    }

    /// Refuses RPool's own folders inside the source.
    fn check_directory(&self, id: (u64, u64), relative: &str) -> Result<()> {
        ensure!(
            !self.reserved.contains(&id),
            "the backup source contains RPool's configuration or temporary folder at {relative:?}"
        );
        Ok(())
    }

    /// Refuses entries on another filesystem than the root.
    fn check_device(&self, device: u64, relative: &str) -> Result<()> {
        ensure!(
            device == self.device,
            "{relative:?} is on another disk or mounted filesystem; it is not followed"
        );
        Ok(())
    }
}

/// Observed identity, size and change times of an open file or folder.
#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    /// Volume and file identity.
    id: (u64, u64),
    /// Length in bytes.
    len: u64,
    /// Modification and status-change times (Unix: seconds and nanoseconds).
    times: [i64; 4],
    /// Darwin st_flags or Windows attributes.
    flags: u32,
}

/// Streams `file` into `output` and its hash; fails if it changed from `before`.
fn copy_hashed(
    file: &mut File,
    output: &mut impl Write,
    before: &Stamp,
    cancel: Option<&AtomicBool>,
) -> Result<(u64, String)> {
    copy_hashed_chunks(file, before, cancel, |chunk| Ok(output.write_all(chunk)?))
}

/// Keep consumer errors typed, including a freeze space probe failure.
fn copy_hashed_chunks(
    file: &mut File,
    before: &Stamp,
    cancel: Option<&AtomicBool>,
    mut consume: impl FnMut(&[u8]) -> Result<()>,
) -> Result<(u64, String)> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; 1024 * 1024];
    let mut total = 0_u64;
    loop {
        super::transfer::checkpoint(cancel)?;
        let n = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        total += n as u64;
        ensure!(total <= before.len, CHANGED);
        hasher.update(&buffer[..n]);
        consume(&buffer[..n])?;
    }
    ensure!(total == before.len && stamp(file)? == *before, CHANGED);
    Ok((total, hasher.finalize().to_hex().to_string()))
}

// ---- Linux and macOS ----

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// Whether the entry itself is a link (or, on Windows, any reparse point).
fn is_link(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// Volume and file identity of a folder, following links in `path`.
fn dir_id(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// Current [`Stamp`] of an open handle.
fn stamp(file: &File) -> Result<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    #[cfg(target_os = "macos")]
    let flags = std::os::macos::fs::MetadataExt::st_flags(&m);
    #[cfg(target_os = "linux")]
    let flags = 0;
    Ok(Stamp {
        id: (m.dev(), m.ino()),
        len: m.len(),
        times: [m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()],
        flags,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// Refuses non-regular and cloud-only files before reading.
fn check_regular(file: &File, _stamp: &Stamp) -> Result<()> {
    ensure!(
        file.metadata()?.is_file(),
        "only regular files can be captured"
    );
    #[cfg(target_os = "macos")]
    ensure!(
        _stamp.flags & SF_DATALESS == 0,
        "the file is stored only in the cloud (dataless); download it first"
    );
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// Creates a new owner-only file; never opens an existing name.
fn create_private(dest: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dest)
}

#[cfg(target_os = "macos")]
/// This thread's errno location.
fn errno() -> *mut libc::c_int {
    // SAFETY: returns this thread's errno location.
    unsafe { libc::__error() }
}

#[cfg(target_os = "linux")]
/// This thread's errno location.
fn errno() -> *mut libc::c_int {
    // SAFETY: returns this thread's errno location.
    unsafe { libc::__errno_location() }
}

/// Sorted entry names of the pinned directory, read through a fresh open
/// file description of "." so the pin's offset and identity are unaffected.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn list(dir: &File, _: &Path) -> Result<Vec<String>> {
    use std::ffi::CStr;
    use std::os::fd::AsRawFd;
    struct Stream(*mut libc::DIR);
    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: the stream came from fdopendir and is closed once.
            unsafe { libc::closedir(self.0) };
        }
    }
    // SAFETY: the pinned fd and the static terminated name live for the call.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c".".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: fd is a directory owned here; on success the stream owns it.
    let raw = unsafe { libc::fdopendir(fd) };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: fdopendir failed, so fd is still owned here.
        unsafe { libc::close(fd) };
        return Err(error.into());
    }
    let stream = Stream(raw);
    let mut names = Vec::new();
    loop {
        // SAFETY: errno is thread-local; reset to tell end from failure.
        unsafe { *errno() = 0 };
        // SAFETY: stream is open; the entry stays valid until the next call.
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            // SAFETY: as above.
            let code = unsafe { *errno() };
            if code != 0 {
                return Err(io::Error::from_raw_os_error(code).into());
            }
            break;
        }
        // SAFETY: d_name is NUL terminated within the entry.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        let name = std::str::from_utf8(name)
            .map_err(|_| anyhow::anyhow!("the backup source has a name that is not valid UTF-8"))?;
        names.push(name.to_owned());
        ensure!(
            names.len() <= MAX_ENTRIES,
            "a source folder has too many entries"
        );
    }
    drop(stream);
    names.sort();
    Ok(names)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Walker<'_> {
    /// Opens one listed entry relative to its pinned parent and verifies
    /// it is the same regular file or real folder on the source volume.
    fn open_child(&self, dir: &File, path: &Path, name: &str, relative: &str) -> Result<Child> {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd};
        let leaf = CString::new(name)?;
        let mut seen = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: the pinned fd, terminated name and stat storage live for the call.
        if unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                leaf.as_ptr(),
                seen.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("cannot inspect source {relative:?}"));
        }
        // SAFETY: successful fstatat initialized the struct.
        let seen = unsafe { seen.assume_init() };
        #[allow(clippy::unnecessary_cast)]
        let id = (seen.st_dev as u64, seen.st_ino as u64);
        let kind = seen.st_mode & libc::S_IFMT;
        let directory = match kind {
            libc::S_IFDIR => true,
            libc::S_IFREG => false,
            libc::S_IFLNK => {
                bail!("the backup source contains a link at {relative:?}; links are not backed up")
            }
            _ => bail!(
                "the backup source contains a special file at {relative:?}; only regular files and folders are backed up"
            ),
        };
        self.check_device(id.0, relative)?;
        #[cfg(target_os = "macos")]
        // Listing or reading a dataless entry would download it.
        ensure!(
            seen.st_flags & SF_DATALESS == 0,
            "{relative:?} is stored only in the cloud (dataless); download it first"
        );
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | if directory {
                libc::O_DIRECTORY
            } else {
                libc::O_NONBLOCK
            };
        // SAFETY: as above; O_NOFOLLOW refuses a link swapped in after fstatat.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), leaf.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("cannot open source {relative:?}"));
        }
        // SAFETY: a successful openat returns an owned fd.
        let file = unsafe { File::from_raw_fd(fd) };
        let opened = file.metadata()?;
        ensure!(
            identity(&file)? == id
                && opened.is_dir() == directory
                && (directory || opened.is_file()),
            "source {relative:?} changed while it was being opened"
        );
        if directory {
            self.check_directory(id, relative)?;
            Ok(Child::Directory(file, path.join(name)))
        } else {
            Ok(Child::File(file))
        }
    }
}

// ---- Windows ----

#[cfg(windows)]
const UNSUPPORTED_ATTRIBUTES: u32 = {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT,
    };
    FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
};

#[cfg(windows)]
/// Whether the entry itself is a link (or, on Windows, any reparse point).
fn is_link(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(windows)]
/// Volume and file identity of a folder, following links in `path`.
fn dir_id(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    let handle = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    identity(&handle)
}

#[cfg(windows)]
/// Current [`Stamp`] of an open handle.
fn stamp(file: &File) -> Result<Stamp> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO,
    };
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: the file owns the handle; info is writable for its exact size.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            FileBasicInfo,
            (&mut info as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(Stamp {
        id: identity(file)?,
        len: file.metadata()?.len(),
        times: [info.LastWriteTime, info.ChangeTime, 0, 0],
        flags: info.FileAttributes,
    })
}

#[cfg(windows)]
/// Refuses non-regular and cloud-only files before reading.
fn check_regular(file: &File, stamp: &Stamp) -> Result<()> {
    ensure!(
        file.metadata()?.is_file() && stamp.flags & UNSUPPORTED_ATTRIBUTES == 0,
        "only regular local files (not links or cloud placeholders) can be captured"
    );
    Ok(())
}

#[cfg(windows)]
/// Creates a new owner-only file; never opens an existing name.
fn create_private(dest: &Path) -> io::Result<File> {
    // The scratch folder's owner-only ACL is inherited by this new file.
    OpenOptions::new().write(true).create_new(true).open(dest)
}

/// Sorted entry names. The directory and all its ancestors up to the root
/// are pinned by handles without delete sharing, so the path cannot be
/// redirected while it is listed.
#[cfg(windows)]
fn list(_: &File, path: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(path)? {
        let name = entry?.file_name().into_string().map_err(|_| {
            anyhow::anyhow!("the backup source has a name that is not valid Unicode")
        })?;
        names.push(name);
        ensure!(
            names.len() <= MAX_ENTRIES,
            "a source folder has too many entries"
        );
    }
    names.sort();
    Ok(names)
}

#[cfg(windows)]
impl Walker<'_> {
    /// Opens one listed entry relative to its pinned parent and verifies
    /// it is the same regular file or real folder on the source volume.
    fn open_child(&self, _: &File, path: &Path, name: &str, relative: &str) -> Result<Child> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        let child = path.join(name);
        let seen = fs::symlink_metadata(&child)
            .with_context(|| format!("cannot inspect source {relative:?}"))?;
        ensure!(
            seen.file_attributes() & UNSUPPORTED_ATTRIBUTES == 0 && !seen.file_type().is_symlink(),
            "the backup source contains a link, junction or cloud placeholder at {relative:?}; it is not backed up"
        );
        let directory = seen.is_dir();
        ensure!(
            directory || seen.is_file(),
            "the backup source contains a special file at {relative:?}"
        );
        // Folders stay pinned (no delete sharing) while their subtree is
        // walked; files deny other writers until they are captured.
        let (share, flags) = if directory {
            (
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )
        } else {
            (FILE_SHARE_READ, FILE_FLAG_OPEN_REPARSE_POINT)
        };
        let file = OpenOptions::new()
            .read(true)
            .share_mode(share)
            .custom_flags(flags)
            .open(&child)
            .with_context(|| {
                format!("cannot open source {relative:?}; close programs that are writing it")
            })?;
        let opened = file.metadata()?;
        ensure!(
            opened.file_attributes() & UNSUPPORTED_ATTRIBUTES == 0
                && opened.is_dir() == directory
                && (directory || opened.is_file()),
            "source {relative:?} changed while it was being opened"
        );
        let id = identity(&file)?;
        self.check_device(id.0, relative)?;
        if directory {
            self.check_directory(id, relative)?;
            Ok(Child::Directory(file, child))
        } else {
            Ok(Child::File(file))
        }
    }
}

// ---- Other platforms ----

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
/// Whether the entry itself is a link (or, on Windows, any reparse point).
fn is_link(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
/// Volume and file identity of a folder, following links in `path`.
fn dir_id(_: &Path) -> io::Result<(u64, u64)> {
    Err(io::ErrorKind::Unsupported.into())
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
/// Current [`Stamp`] of an open handle.
fn stamp(_: &File) -> Result<Stamp> {
    bail!("local backup is unsupported on this platform")
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
/// Refuses non-regular and cloud-only files before reading.
fn check_regular(_: &File, _: &Stamp) -> Result<()> {
    bail!("local backup is unsupported on this platform")
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
/// Creates a new owner-only file; never opens an existing name.
fn create_private(_: &Path) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn list(_: &File, _: &Path) -> Result<Vec<String>> {
    bail!("local backup is unsupported on this platform")
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
impl Walker<'_> {
    /// Opens one listed entry relative to its pinned parent and verifies
    /// it is the same regular file or real folder on the source volume.
    fn open_child(&self, _: &File, _: &Path, _: &str, _: &str) -> Result<Child> {
        bail!("local backup is unsupported on this platform")
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn base() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        (dir, path)
    }

    fn collect(root: &LocalRoot) -> Result<Vec<(String, Option<Vec<u8>>)>> {
        let mut seen = Vec::new();
        walk_with(root, Vec::new(), &mut |relative, file| {
            let bytes = file
                .map(|mut file| -> Result<_> {
                    let mut bytes = Vec::new();
                    file.read_to_end(&mut bytes)?;
                    Ok(bytes)
                })
                .transpose()?;
            seen.push((relative.to_owned(), bytes));
            Ok(())
        })?;
        Ok(seen)
    }

    #[test]
    fn walk_is_parent_first_and_opens_regular_files() {
        let (_dir, base) = base();
        let source = base.join("source");
        fs::create_dir_all(source.join("b/empty")).unwrap();
        fs::write(source.join("b/inner.txt"), b"inner").unwrap();
        fs::write(source.join("a.txt"), b"top").unwrap();
        let root = source_root_with(&source, &[]).unwrap();
        let seen = collect(&root).unwrap();
        let expected: Vec<(String, Option<Vec<u8>>)> = vec![
            ("a.txt".into(), Some(b"top".to_vec())),
            ("b".into(), None),
            ("b/empty".into(), None),
            ("b/inner.txt".into(), Some(b"inner".to_vec())),
        ];
        assert_eq!(seen, expected);
    }

    #[test]
    fn walk_rejects_links_and_special_files_instead_of_skipping() {
        let (_dir, base) = base();
        let outside = base.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret"), b"x").unwrap();
        for (name, make) in [
            ("file-link", 0),
            ("dir-link", 1),
            ("dangling", 2),
            ("fifo", 3),
        ] {
            let source = base.join(format!("source-{name}"));
            fs::create_dir(&source).unwrap();
            fs::write(source.join("regular"), b"ok").unwrap();
            let entry = source.join(name);
            match make {
                0 => symlink(outside.join("secret"), &entry).unwrap(),
                1 => symlink(&outside, &entry).unwrap(),
                2 => symlink(base.join("missing"), &entry).unwrap(),
                _ => {
                    let c = std::ffi::CString::new(entry.as_os_str().as_encoded_bytes()).unwrap();
                    // SAFETY: c is a terminated path for this call.
                    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
                }
            }
            let root = source_root_with(&source, &[]).unwrap();
            let error = collect(&root).unwrap_err();
            let text = format!("{error:#}");
            assert!(text.contains(name), "{name}: {text}");
        }
    }

    #[test]
    fn source_root_rejects_links_files_and_reserved_overlap() {
        let (_dir, base) = base();
        let source = base.join("source");
        fs::create_dir_all(source.join("config")).unwrap();
        symlink(&source, base.join("link")).unwrap();
        fs::write(base.join("file"), b"x").unwrap();
        assert!(source_root_with(&base.join("link"), &[]).is_err());
        assert!(source_root_with(&base.join("link/"), &[]).is_err());
        assert!(source_root_with(&base.join("link/config"), &[]).is_err());
        assert!(restore_root_with(&base.join("link/restore"), &[]).is_err());
        assert!(source_root_with(&base.join("file"), &[]).is_err());
        assert!(source_root_with(Path::new("relative"), &[]).is_err());
        let config = |path: PathBuf| Reserved {
            id: Some(dir_id(&path).unwrap()),
            path,
        };
        // Contains the reserved folder / lies inside it.
        assert!(source_root_with(&source, &[config(source.join("config"))]).is_err());
        assert!(source_root_with(&source.join("config"), &[config(source.clone())]).is_err());
        // A walk also refuses a reserved folder found by identity.
        let root = source_root_with(&source, &[]).unwrap();
        let reserved = vec![dir_id(&source.join("config")).unwrap()];
        assert!(walk_with(&root, reserved, &mut |_, _| Ok(())).is_err());
    }

    #[test]
    fn walk_fails_when_a_listed_folder_changes() {
        let (_dir, base) = base();
        let source = base.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a"), b"1").unwrap();
        let root = source_root_with(&source, &[]).unwrap();
        let added = source.join("added-during-walk");
        let error = walk_with(&root, Vec::new(), &mut |_, _| {
            fs::write(&added, b"new")?;
            Ok(())
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("changed"));
    }

    #[test]
    fn walk_bounds_depth() {
        let (_dir, base) = base();
        let source = base.join("source");
        let mut deep = source.clone();
        for _ in 0..=MAX_DEPTH {
            deep.push("d");
        }
        fs::create_dir_all(&deep).unwrap();
        let root = source_root_with(&source, &[]).unwrap();
        let error = walk_with(&root, Vec::new(), &mut |_, _| Ok(())).unwrap_err();
        assert!(format!("{error:#}").contains("too deeply"));
    }

    #[test]
    fn capture_hashes_and_never_overwrites() {
        let (_dir, base) = base();
        let source = base.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("data"), b"payload").unwrap();
        let stage = base.join("stage");
        let file = File::open(source.join("data")).unwrap();
        let (len, hash) = capture(file, &stage).unwrap();
        assert_eq!(len, 7);
        assert_eq!(hash, blake3::hash(b"payload").to_hex().to_string());
        assert_eq!(fs::read(&stage).unwrap(), b"payload");
        // An existing destination is neither replaced nor removed.
        let file = File::open(source.join("data")).unwrap();
        assert!(capture(file, &stage).is_err());
        assert_eq!(fs::read(&stage).unwrap(), b"payload");
    }

    #[test]
    fn capture_detects_a_change_after_its_first_observation() {
        let (_dir, base) = base();
        let path = base.join("data");
        fs::write(&path, b"before").unwrap();
        let mut file = File::open(&path).unwrap();
        let before = stamp(&file).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b" and after")
            .unwrap();
        let mut output = create_private(&base.join("stage")).unwrap();
        assert!(copy_hashed(&mut file, &mut output, &before, None).is_err());
    }

    #[test]
    fn restore_root_only_creates_a_new_folder() {
        let (_dir, base) = base();
        let target = base.join("restored");
        let root = restore_root_with(&target, &[]).unwrap();
        root.install_new("file.txt", |out| Ok(out.write_all(b"new")?))
            .unwrap();
        let child = root.create_child("sub").unwrap();
        child
            .install_new("inner.txt", |out| Ok(out.write_all(b"inner")?))
            .unwrap();
        assert_eq!(fs::read(target.join("sub/inner.txt")).unwrap(), b"inner");
        // Existing names are never replaced, whatever they are.
        assert!(restore_root_with(&target, &[]).is_err());
        assert!(root.create_child("sub").is_err());
        assert!(root.create_child("file.txt").is_err());
        assert!(root
            .install_new("file.txt", |out| Ok(out.write_all(b"replaced")?))
            .is_err());
        assert_eq!(fs::read(target.join("file.txt")).unwrap(), b"new");
        assert!(root.create_child("../escape").is_err());
        // A link at the leaf is refused and not followed.
        let elsewhere = base.join("elsewhere");
        symlink(&elsewhere, base.join("link")).unwrap();
        assert!(restore_root_with(&base.join("link"), &[]).is_err());
        assert!(!elsewhere.exists());
        symlink(&elsewhere, target.join("dangling")).unwrap();
        assert!(root.create_child("dangling").is_err());
        assert!(!elsewhere.exists());
        // Not inside RPool's configuration folder.
        let config = base.join("config");
        fs::create_dir(&config).unwrap();
        let reserved = [Reserved {
            id: Some(dir_id(&config).unwrap()),
            path: config.clone(),
        }];
        assert!(restore_root_with(&config.join("restored"), &reserved).is_err());
        assert!(!config.join("restored").exists());
    }
}
