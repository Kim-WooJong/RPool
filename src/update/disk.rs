//! Fixed installation paths and checked, bounded local I/O. Shared with the
//! launcher; no application profile, environment-selected executable or shell.
use anyhow::{ensure, Context, Result};
#[cfg(windows)]
use anyhow::bail;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

pub(crate) const ENGINE: &str = if cfg!(windows) { "rpool.exe" } else { "rpool" };
pub(crate) const LAUNCHER: &str = if cfg!(windows) { "rpool-gui.exe" } else { "rpool-gui" };
pub(crate) const GATE: &str = "rpool-update.lock";
const AREA: &str = ".rpool-updates-v1";
const MAX: u64 = 268_435_456;

/// Reject links, placeholders and special files even for the final component.
fn clean(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x0044_1400 != 0 { return false; }
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        if m.st_flags() & 0x4000_0000 != 0 { return false; }
    }
    !m.is_symlink() && (m.is_file() || m.is_dir())
}

/// Opened-file identity also detects replacement between the stage and launch.
#[cfg(unix)]
fn identity(file: &File) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok((m.dev(), m.ino()))
}

#[cfg(windows)]
fn identity(file: &File) -> Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` owns the handle and `info` is writable for this call.
    ensure!(unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) } != 0, "file identity");
    ensure!(info.nNumberOfLinks == 1, "multiple file names");
    Ok((info.dwVolumeSerialNumber.into(), (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)))
}

/// No network volumes, privileged updater or shared writer directory.
#[cfg(unix)]
fn protected(path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    use std::os::fd::AsRawFd;
    // SAFETY: no pointers or retained state.
    let uid = unsafe { libc::geteuid() };
    ensure!(uid != 0, "user installation required");
    for item in path.ancestors() {
        let m = fs::symlink_metadata(item)?;
        ensure!(clean(&m) && m.is_dir() && (m.uid() == uid || (item != path && m.uid() == 0))
            && m.mode() & 0o022 == 0, "untrusted install directory");
    }
    let dir = File::open(path)?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: live directory descriptor and correctly sized output buffer.
    ensure!(unsafe { libc::fstatfs(dir.as_raw_fd(), stat.as_mut_ptr()) } == 0, "volume unavailable");
    // SAFETY: fstatfs succeeded.
    let stat = unsafe { stat.assume_init() };
    #[cfg(target_os = "linux")]
    ensure!(matches!(stat.f_type as u64, 0xEF53 | 0x58465342 | 0x9123683E | 0xF2F52010), "non-local install");
    #[cfg(target_os = "macos")]
    {
        let name: Vec<_> = stat.f_fstypename.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
        ensure!(stat.f_flags & libc::MNT_LOCAL as u32 != 0 && matches!(name.as_slice(), b"apfs" | b"hfs"), "non-local install");
    }
    Ok(())
}

#[cfg(windows)]
fn protected(path: &Path) -> Result<()> {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::{Storage::FileSystem::GetDriveTypeW, System::WindowsProgramming::DRIVE_FIXED, UI::Shell::IsUserAnAdmin};
    // SAFETY: shell API takes no parameters.
    ensure!(unsafe { IsUserAnAdmin() } == 0, "no elevated updates");
    let Some(Component::Prefix(prefix)) = path.components().next() else { bail!("local disk required") };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else { bail!("device path refused") };
    let disk = [u16::from(drive), 58, 92, 0];
    // SAFETY: NUL-terminated local drive root.
    ensure!(unsafe { GetDriveTypeW(disk.as_ptr()) } == DRIVE_FIXED, "fixed disk required");
    let home = PathBuf::from(std::env::var_os("USERPROFILE").context("no user profile")?).canonicalize()?;
    ensure!(path.starts_with(&home) && path != home, "per-user installation required");
    for part in path.ancestors() {
        let m = fs::symlink_metadata(part)?;
        ensure!(clean(&m) && m.is_dir(), "unsafe path");
        if part == home { break; }
    }
    Ok(())
}

/// A permanent user-owned install, not a temp directory or package manager.
pub(crate) struct Install {
    pub(crate) dir: PathBuf,
    pub(crate) area: PathBuf,
    pub(crate) binding: String,
}

impl Install {
    pub(crate) fn locate(expected: &str) -> Result<Self> {
        let me = std::env::current_exe()?;
        ensure!(me.file_name().is_some_and(|n| n == expected), "nonstandard executable name");
        let dir = me.parent().context("no parent")?.canonicalize()?;
        ensure!(dir.is_absolute() && !dir.starts_with(std::env::temp_dir()) && !std::env::temp_dir().canonicalize().is_ok_and(|p| dir.starts_with(p)), "temporary installation");
        for name in dir.components().map(|p| p.as_os_str().to_string_lossy().to_lowercase()) {
            ensure!(!matches!(name.as_str(), "apptranslocation" | "cellar" | "homebrew" | "scoop" | "nix" | "windowsapps" | "winget" | "cloudstorage" | "dropbox" | "mobile documents") && !name.starts_with("onedrive"), "managed installation");
        }
        protected(&dir)?;
        let launcher = required(&dir.join(LAUNCHER))?;
        let (volume, inode) = identity(&launcher)?;
        let mut digest = Sha256::new();
        digest.update(b"rpool-update-installation-v1\0");
        digest.update(volume.to_le_bytes());
        digest.update(inode.to_le_bytes());
        digest.update(dir.as_os_str().as_encoded_bytes());
        let area = dir.join(AREA);
        let binding = data_encoding::HEXLOWER.encode(&digest.finalize());
        Ok(Self { dir, area, binding })
    }

    pub(crate) fn ensure_area(&self, create: bool) -> Result<()> {
        if create && !self.area.try_exists()? {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(false);
            #[cfg(unix)]
            { use std::os::unix::fs::DirBuilderExt; builder.mode(0o700); }
            builder.create(&self.area)?;
        }
        protected(&self.area)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = fs::symlink_metadata(&self.area)?;
            ensure!(m.mode() & 0o077 == 0 && m.dev() == fs::metadata(&self.dir)?.dev(), "private same-volume folder required");
        }
        Ok(())
    }

    /// Only explicit preference changes can create the updater state directory.
    pub(crate) fn transaction(&self, create: bool) -> Result<File> {
        self.ensure_area(create)?;
        let path = self.area.join("transaction.lock");
        if create && !path.try_exists()? {
            let mut options = OpenOptions::new();
            #[cfg(unix)]
            { use std::os::unix::fs::OpenOptionsExt; options.mode(0o600); }
            options.write(true).create_new(true).open(&path)?.sync_all()?;
        }
        let guard = required(&path)?;
        guard.try_lock().context("another updater owns the transaction")?;
        Ok(guard)
    }
}

pub(crate) fn file(path: &Path) -> Result<Option<File>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(clean(&meta) && meta.is_file(), "ordinary file required");
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        // SAFETY: no parameters.
        ensure!(meta.uid() == unsafe { libc::geteuid() } && meta.nlink() == 1 && meta.mode() & 0o022 == 0, "file not private");
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let opened = options.open(path)?;
    let actual = opened.metadata()?;
    ensure!(clean(&actual) && actual.is_file(), "file changed");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(identity(&opened)? == (meta.dev(), meta.ino()), "file replaced");
    }
    #[cfg(windows)]
    identity(&opened)?;
    Ok(Some(opened))
}

pub(crate) fn required(path: &Path) -> Result<File> {
    file(path)?.context("missing update input")
}

/// Stream a bounded digest, optionally copying into a fresh private file.
pub(crate) fn digest(source: File, mut copy: Option<&mut File>) -> Result<(u64, String)> {
    let length = source.metadata()?.len();
    ensure!((1..=MAX).contains(&length), "unexpected engine length");
    let mut source = source.take(length + 1);
    let mut hash = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut count = 0;
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 { break; }
        if let Some(ref mut file) = copy { file.write_all(&buf[..n])?; }
        hash.update(&buf[..n]);
        count += n as u64;
    }
    ensure!(count == length, "engine changed");
    Ok((length, data_encoding::HEXLOWER.encode(&hash.finalize())))
}

/// One atomic name replacement. Never unlink an executable as a fallback.
pub(crate) fn commit(tmp: NamedTempFile, dst: &Path) -> Result<()> {
    if let Some(existing) = file(dst)? { drop(existing); }
    tmp.as_file().sync_all()?;
    tmp.persist(dst).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(dst.parent().context("missing parent")?)?.sync_all()?;
    Ok(())
}

pub(crate) fn clock() -> Result<u64> {
    Ok(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs())
}
