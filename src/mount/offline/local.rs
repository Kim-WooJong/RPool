//! Only generated ASCII leaf names cross the store boundary. The drive's
//! own cache is always opened as an ordinary, read-only source, never as a
//! ShardCache (even its constructor can remove interrupted downloads).
use super::{private, Result};
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::shard_cache::disk;
use anyhow::{bail, ensure, Context};
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

/// Fixed store marker, also the kernel writer-lock inode.
const MARKER: &str = "rpool-offline-v1";
/// Marker contents distinguish this format from arbitrary existing folders.
const MAGIC: &[u8] = b"RPool offline plaintext store v1\n";

/// Only true absence is optional; links and cloud placeholders are errors.
pub(crate) fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            ensure!(
                m.is_dir() || m.is_file(),
                "links and special files are not allowed"
            );
            #[cfg(target_os = "macos")]
            {
                use std::os::macos::fs::MetadataExt;
                ensure!(m.st_flags() & 0x4000_0000 == 0, "cloud placeholder refused");
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                // REPARSE_POINT, OFFLINE, RECALL_ON_OPEN, RECALL_ON_DATA_ACCESS.
                ensure!(
                    m.file_attributes() & 0x0044_1400 == 0,
                    "reparse point or cloud placeholder refused"
                );
            }
            Ok(Some(m))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Reject ambiguous input before canonicalization can hide its spelling.
pub(crate) fn plain(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && path.file_name().is_some(),
        "use an absolute local path below a real parent"
    );
    let text = path.to_str().context("non-UTF-8 local path")?;
    ensure!(
        !text.starts_with("//")
            && !text.starts_with("\\\\")
            && !text.split(['/', '\\']).any(|s| matches!(s, "." | ".."))
            && !text.chars().any(char::is_control),
        "unsafe local path"
    );
    #[cfg(windows)]
    {
        use std::path::Prefix;
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            bail!("local drive required")
        };
        let Prefix::Disk(letter) = prefix.kind() else {
            bail!("UNC and device paths refused")
        };
        let root = [letter as u16, 58, 92, 0];
        // SAFETY: root is a NUL-terminated drive letter and colon/backslash.
        ensure!(
            unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED,
            "fixed local drive required"
        );
    }
    for c in path.components() {
        if let Component::Normal(s) = c {
            let s = s.to_str().context("invalid component")?;
            ensure!(
                !s.contains([':', '\\']) && !s.ends_with([' ', '.']),
                "unsafe local component"
            );
            let lower = s.to_lowercase();
            ensure!(
                !matches!(
                    lower.as_str(),
                    ".ssh"
                        | ".gnupg"
                        | ".aws"
                        | ".kube"
                        | ".config"
                        | ".rpool"
                        | ".openclaw"
                        | "cloudstorage"
                        | "mobile documents"
                        | "icloud drive"
                        | "dropbox"
                        | "google drive"
                        | "googledrive"
                        | "network"
                        | "net"
                        | "proc"
                        | "sys"
                        | "dev"
                ) && !lower.starts_with("onedrive"),
                "reserved, synchronized or system directory refused"
            );
        }
    }
    Ok(())
}

/// Stop at the first nonlocal ancestor, before looking up a descendant.
pub(crate) fn directory(path: &Path) -> Result<LocalRoot> {
    let mut walk = PathBuf::new();
    for part in path.components() {
        walk.push(part);
        if matches!(part, Component::Prefix(_)) {
            continue;
        }
        ensure!(
            metadata(&walk)?.is_some_and(|m| m.is_dir()),
            "missing or unsafe local directory"
        );
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let f = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(&walk)?;
            crate::drive_history::export_local::check_volume(&f, &walk)?;
        }
    }
    let root = LocalRoot::open(&walk)?;
    root.check_path()?;
    Ok(root)
}

/// Open an existing source root without initializing any state.
pub(super) fn workspace(path: &Path) -> Result<LocalRoot> {
    plain(path)?;
    let dir = directory(path)?;
    ensure!(
        metadata(&dir.path().join(MARKER))?.is_none(),
        "an offline store cannot be a workspace"
    );
    Ok(dir)
}

/// Check a known child is a real directory on the parent's volume.
pub(crate) fn child(dir: &LocalRoot, leaf: &str) -> Result<LocalRoot> {
    let path = dir.path().join(leaf);
    ensure!(
        metadata(&path)?.is_some_and(|m| m.is_dir()),
        "missing or unsafe child directory"
    );
    let child = LocalRoot::open(&path)?;
    ensure!(
        identity(dir.directory())?.0 == identity(child.directory())?.0,
        "nested volume refused"
    );
    Ok(child)
}

/// Open one ordinary leaf read-only without following the final link.
pub(crate) fn file(dir: &LocalRoot, leaf: &str) -> Result<Option<File>> {
    ensure!(
        !leaf.is_empty() && !leaf.contains(['/', '\\', ':']) && !matches!(leaf, "." | ".."),
        "invalid leaf"
    );
    dir.check_path()?;
    let path = dir.path().join(leaf);
    let Some(before) = metadata(&path)? else {
        return Ok(None);
    };
    ensure!(before.is_file(), "regular file required");
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let opened = {
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::fs::MetadataExt;
        let name = std::ffi::CString::new(leaf)?;
        // SAFETY: live pinned parent, single terminated component, no creation.
        let fd = unsafe {
            libc::openat(
                dir.directory().as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: the successful openat returned an owned descriptor.
        let opened = unsafe { File::from_raw_fd(fd) };
        ensure!(
            identity(&opened)? == (before.dev(), before.ino()) && before.nlink() == 1,
            "linked or replaced file"
        );
        opened
    };
    #[cfg(windows)]
    let opened = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    let opened = File::open(path)?;
    ensure!(
        opened.metadata()?.is_file() && identity(&opened)?.0 == identity(dir.directory())?.0,
        "not a local file on this volume"
    );
    dir.check_path()?;
    Ok(Some(opened))
}

/// Bounded metadata read, including growth after the initial stat.
pub(super) fn read(file: File, limit: u64) -> Result<Vec<u8>> {
    ensure!(file.metadata()?.len() <= limit, "metadata too large");
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "metadata too large");
    Ok(bytes)
}

/// A checked parent and destination, not created by status.
pub(super) struct Target {
    /// Protected pre-existing parent.
    parent: LocalRoot,
    /// One validated component for exclusive creation.
    leaf: String,
    /// Initialized and private, or absent (not merely empty).
    pub store: Option<Store>,
}

/// Conservative comparison only; never passed to the filesystem.
fn normalized(path: &Path) -> String {
    path.to_string_lossy()
        .trim_start_matches("\\\\?\\")
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

impl Target {
    /// No mkdir, lock creation, or config lookup during inspection.
    pub fn inspect(path: &Path, source: Option<&Path>) -> Result<Self> {
        plain(path)?;
        let leaf = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("missing store name")?
            .to_owned();
        crate::mount::namespace::valid_path(&leaf)?;
        let parent = directory(path.parent().context("missing store parent")?)?;
        let path = parent.path().join(&leaf);
        let actual = normalized(&path);
        let system = [
            "/etc",
            "/private/etc",
            "/usr",
            "/bin",
            "/sbin",
            "/system",
            "/library",
            "/applications",
            "/boot",
            "/root/.local",
        ];
        ensure!(
            !system
                .iter()
                .any(|p| actual == *p || actual.starts_with(&format!("{p}/")))
                && !actual.contains(":/windows/")
                && !actual.contains(":/program files/")
                && !actual.contains(":/programdata/"),
            "system store directory refused"
        );
        for forbidden in source.map(Path::to_owned).into_iter().chain(
            [
                "RPOOL_CONFIG_DIR",
                "RCLONE_CONFIG",
                "XDG_CONFIG_HOME",
                "APPDATA",
            ]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from),
        ) {
            let key = normalized(&forbidden);
            ensure!(
                key.is_empty()
                    || (actual != key
                        && !actual.starts_with(&format!("{key}/"))
                        && !key.starts_with(&format!("{actual}/"))),
                "store overlaps protected data"
            );
        }
        ensure!(
            !actual.contains("/library/application support/")
                && !actual.contains("/appdata/roaming/")
                && !actual.contains("/appdata/local/rpool/")
                && !actual.contains("/library/caches/"),
            "reserved application directory"
        );
        for ancestor in parent.path().ancestors() {
            for marker in [
                MARKER,
                "virtual.json",
                "namespace.json",
                ".rpool",
                "pools.json",
                "rclone.conf",
            ] {
                ensure!(
                    metadata(&ancestor.join(marker))?.is_none(),
                    "store cannot be inside a workspace, store or configuration folder"
                );
            }
        }
        let store = match metadata(&path)? {
            None => None,
            Some(m) if m.is_dir() => Some(Store::existing(child(&parent, &leaf)?)?),
            _ => bail!("the store path is already occupied"),
        };
        Ok(Self {
            parent,
            leaf,
            store,
        })
    }

    /// Available user bytes on the destination filesystem.
    pub fn free(&self) -> Result<u64> {
        self.parent.check_path()?;
        disk::available(self.parent.path()).context("free disk space unknown")
    }

    /// Called only after consent and space checks, never from inspection.
    pub fn create(self) -> Result<Store> {
        #[cfg(any(windows, target_os = "macos"))]
        self.parent.check_staging_volume(&LocalRoot::open(
            &crate::drive_history::export_local::user_temp_dir()?,
        )?)?;
        if let Some(store) = self.store {
            return Ok(store);
        }
        let store = Store(self.parent.create_child(&self.leaf)?);
        private::check(store.0.directory(), true)?;
        store.install(MARKER, |f| Ok(f.write_all(MAGIC)?))?;
        #[cfg(unix)]
        self.parent.directory().sync_all()?;
        Store::existing(store.0)
    }
}

/// A pinned owner-only local directory with a valid format marker.
pub(super) struct Store(LocalRoot);

impl Store {
    /// Require an existing store, without staging or creating anything.
    pub fn open(path: &Path) -> Result<Self> {
        Target::inspect(path, None)?
            .store
            .context("offline store does not exist")
    }

    /// Revalidate privacy and format on each command.
    fn existing(root: LocalRoot) -> Result<Self> {
        private::check(root.directory(), true)?;
        let store = Self(root);
        let marker = store
            .get(MARKER)?
            .context("not an offline store; choose an unused path")?;
        ensure!(read(marker, 128)? == MAGIC, "unrecognized offline store");
        for name in [
            "virtual.json",
            "namespace.json",
            ".rpool",
            "pools.json",
            "rclone.conf",
        ] {
            ensure!(
                metadata(&store.0.path().join(name))?.is_none(),
                "store contains reserved files"
            );
        }
        Ok(store)
    }

    /// Serialize preparation; no extra mutable lock file.
    pub fn lock_writer(&self) -> Result<File> {
        let f = self.get(MARKER)?.context("offline store marker missing")?;
        f.try_lock()
            .context("another offline preparation is active")?;
        Ok(f)
    }

    /// Nonrecursive enumeration; only validated receipt names are read.
    pub fn entries(&self) -> Result<fs::ReadDir> {
        self.0.check_path()?;
        Ok(fs::read_dir(self.0.path())?)
    }

    /// Read-only, owner-checked handle or absence.
    pub fn get(&self, name: &str) -> Result<Option<File>> {
        let opened = file(&self.0, name)?;
        if let Some(f) = &opened {
            private::check(f, false)?;
        }
        Ok(opened)
    }

    /// Fail closed on unknown capacity or insufficient safety margin.
    pub fn space(&self, additional: u64) -> Result<()> {
        let free = disk::available(self.0.path()).context("unknown free disk space")?;
        ensure!(
            free.checked_sub(additional)
                .is_some_and(|n| n >= disk::DISK_FLOOR),
            "insufficient free space; preserving the disk floor"
        );
        Ok(())
    }

    /// Protect the completed inode and install it without replacing a name.
    pub fn install(&self, name: &str, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
        private::check(self.0.directory(), true)?;
        self.0.install_new(name, |f| {
            write(f)?;
            let mut mode = f.metadata()?.permissions();
            mode.set_readonly(true);
            f.set_permissions(mode)?;
            private::check(f, false)
        })?;
        #[cfg(unix)]
        self.0.directory().sync_all()?;
        Ok(())
    }
}
