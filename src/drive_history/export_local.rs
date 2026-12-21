//! Protected scratch and no-clobber publication on a verified local
//! filesystem. The user can choose the final folder, not archive staging.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use anyhow::bail;
use anyhow::{ensure, Result};
#[cfg(unix)]
use std::fs;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
pub(crate) fn user_temp_dir() -> Result<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath};
    let mut path = null_mut();
    // SAFETY: the API allocates a NUL-terminated string and writes its pointer.
    let status = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, null_mut(), &mut path) };
    ensure!(
        status >= 0 && !path.is_null(),
        "cannot find this user's local app data directory"
    );
    // SAFETY: path is valid up to the terminating NUL on success. Free it
    // with the allocator documented by SHGetKnownFolderPath after copying.
    let dir = unsafe {
        let len = (0..).find(|&i| *path.add(i) == 0).unwrap();
        let dir = PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(path, len)));
        CoTaskMemFree(path.cast());
        dir
    };
    Ok(dir.join("Temp"))
}

#[cfg(target_os = "macos")]
pub(crate) fn user_temp_dir() -> Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: confstr accepts null with length zero to return the required size.
    let len = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, std::ptr::null_mut(), 0) };
    ensure!(
        len > 1 && len <= 65536,
        "cannot find this user's system temporary directory"
    );
    let mut path = vec![0_u8; len];
    // SAFETY: path is writable for the supplied length.
    let actual = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            path.as_mut_ptr().cast(),
            len,
        )
    };
    ensure!(
        actual > 1 && actual <= len && path[actual - 1] == 0,
        "invalid system temporary directory"
    );
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(
        &path[..actual - 1],
    )))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn user_temp_dir() -> Result<PathBuf> {
    Ok(std::env::temp_dir())
}

pub(crate) struct LocalRoot {
    path: PathBuf,
    guard: File,
}

impl LocalRoot {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let guard = open_directory(&path)?;
        check_volume(&guard, &path)?;
        #[cfg(unix)]
        check_ancestors(&path)?;
        let local = Self { path, guard };
        local.check_path()?;
        Ok(local)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn check_path(&self) -> Result<()> {
        ensure!(
            identity(&self.guard)? == identity(&open_directory(&self.path)?)?,
            "local export directory changed"
        );
        Ok(())
    }

    /// The pinned directory handle; entries are resolved relative to it.
    pub(crate) fn directory(&self) -> &File {
        &self.guard
    }

    /// Creates and pins a new owner-only folder; an existing name of any
    /// kind (including a link) is an error and is never replaced or followed.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn create_child(&self, name: &str) -> Result<Self> {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::fs::MetadataExt;
        crate::mount::namespace::valid_path(name)?;
        ensure!(!name.contains('/'), "a folder name is one component");
        let leaf = CString::new(name)?;
        self.check_path()?;
        // SAFETY: the pinned fd and terminated name live for the call.
        if unsafe { libc::mkdirat(self.guard.as_raw_fd(), leaf.as_ptr(), 0o700) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::AlreadyExists {
                return Err(anyhow::Error::new(error).context(
                    "a file or folder with this name already exists; nothing was replaced",
                ));
            }
            return Err(error.into());
        }
        // SAFETY: as above; O_NOFOLLOW refuses a link swapped in after mkdirat.
        let fd = unsafe {
            libc::openat(
                self.guard.as_raw_fd(),
                leaf.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: a successful openat returns an owned fd.
        let guard = unsafe { File::from_raw_fd(fd) };
        let (seen, parent) = (guard.metadata()?, self.guard.metadata()?);
        // SAFETY: geteuid has no parameters and does not retain any memory.
        let user = unsafe { libc::geteuid() };
        ensure!(
            seen.is_dir()
                && seen.uid() == user
                && seen.mode() & 0o077 == 0
                && seen.dev() == parent.dev(),
            "the new folder was replaced before it could be used"
        );
        #[cfg(target_os = "macos")]
        remove_macos_acl(&guard)?;
        let child = Self {
            path: self.path.join(name),
            guard,
        };
        child.check_path()?;
        Ok(child)
    }

    /// Creates and pins a new owner-only folder; an existing name is never
    /// replaced. The pinned parent cannot be renamed while the child is made.
    #[cfg(windows)]
    pub(crate) fn create_child(&self, name: &str) -> Result<Self> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        crate::mount::namespace::valid_path(name)?;
        ensure!(!name.contains('/'), "a folder name is one component");
        self.check_path()?;
        let path = self.path.join(name);
        if let Err(error) = create_windows_private_dir_at(&path) {
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::AlreadyExists)
            {
                return Err(error.context(
                    "a file or folder with this name already exists; nothing was replaced",
                ));
            }
            return Err(error);
        }
        let guard = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        let seen = guard.metadata()?;
        ensure!(
            seen.is_dir()
                && seen.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && identity(&guard)?.0 == identity(&self.guard)?.0,
            "the new folder was replaced before it could be used"
        );
        let child = Self { path, guard };
        child.check_path()?;
        Ok(child)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    pub(crate) fn create_child(&self, _: &str) -> Result<Self> {
        bail!("local folders are unsupported on this platform")
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn install_new(
        &self,
        name: &str,
        write: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<()> {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd};
        let destination = CString::new(name)?;
        self.check_path()?;
        // Darwin extended ACLs can grant a read handle *at creation*, before
        // the app has time to remove inheritance. Never stage in the chosen
        // folder there. Linking from the private temp volume retains the ACL.
        #[cfg(target_os = "macos")]
        let (private_dir, private) = self.protected_staging()?;
        #[cfg(target_os = "macos")]
        let stage_parent = &private.guard;
        #[cfg(target_os = "linux")]
        let stage_parent = &self.guard;
        let temporary = CString::new(format!(
            ".rpool-copy-{}",
            crate::monitor::registry::new_id()
        ))?;
        let stage_fd = stage_parent.as_raw_fd();
        let destination_fd = self.guard.as_raw_fd();
        // SAFETY: stage_fd is pinned by its owner and the name is NUL terminated.
        let new_file = unsafe {
            libc::openat(
                stage_fd,
                temporary.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                0o600 as libc::c_int,
            )
        };
        if new_file < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let cleanup = UnlinkOnDrop {
            parent: stage_parent,
            name: temporary,
        };
        // SAFETY: successful openat returned a new descriptor owned here.
        let mut file = unsafe { File::from_raw_fd(new_file) };
        #[cfg(target_os = "macos")]
        remove_macos_acl(&file)?;
        write(&mut file)?;
        file.sync_all()?;
        self.check_path()?;
        // A hard link installs this verified inode only if the name is free.
        // Neither pathname is resolved against a possibly replaced directory.
        // SAFETY: the descriptors and both CString names live for the call.
        if unsafe {
            libc::linkat(
                stage_fd,
                cleanup.name.as_ptr(),
                destination_fd,
                destination.as_ptr(),
                0,
            )
        } != 0
        {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::AlreadyExists {
                return Err(anyhow::Error::new(error).context(
                    "a file or folder with this name already exists; nothing was replaced",
                ));
            }
            return Err(error.into());
        }
        #[cfg(target_os = "macos")]
        {
            drop(cleanup);
            drop(private);
            drop(private_dir);
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn install_new(
        &self,
        name: &str,
        write: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<()> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

        // A chosen shared folder is never asked to host an empty staging
        // directory that another account could swap before the pin is taken.
        let (private_dir, private) = self.protected_staging()?;
        let mut temp = create_windows_private_file(private.path())?;
        write(temp.as_file_mut())?;
        temp.as_file().sync_all()?;
        self.check_path()?;
        // This file was created with FILE_ATTRIBUTE_NORMAL, not TEMPORARY.
        // tempfile's persist resets the attributes and would unseal a read-only
        // file. Keep the protected handle open and move without copy or replace.
        let wide = |path: &Path| -> io::Result<Vec<u16>> {
            let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
            if units.contains(&0) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            units.push(0);
            Ok(units)
        };
        let from = wide(temp.path())?;
        let to = wide(&self.path.join(name))?;
        // SAFETY: both names are NUL-terminated under pinned same-volume roots.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        temp.disable_cleanup(true);
        drop(temp);
        drop(private);
        drop(private_dir);
        Ok(())
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn check_staging_volume(&self, user: &LocalRoot) -> Result<()> {
        ensure!(
            identity(&user.guard)?.0 == identity(&self.guard)?.0,
            "choose a local folder on the same volume as your private temporary folder"
        );
        Ok(())
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn protected_staging(&self) -> Result<(PrivateDir, LocalRoot)> {
        let user = LocalRoot::open(&user_temp_dir()?)?;
        self.check_staging_volume(&user)?;
        let folder = user.private_dir()?;
        let staging = LocalRoot::open(folder.path())?;
        Ok((folder, staging))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    pub(crate) fn install_new(
        &self,
        _: &str,
        _: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<()> {
        bail!("local export unsupported on this platform")
    }

    pub(crate) fn private_dir(&self) -> Result<PrivateDir> {
        self.check_path()?;
        #[cfg(windows)]
        let path = create_windows_private_dir(&self.path)?;
        #[cfg(not(windows))]
        let path = {
            let mut builder = tempfile::Builder::new();
            builder.prefix("rpool-version-").rand_bytes(20);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(std::fs::Permissions::from_mode(0o700));
            }
            builder.tempdir_in(&self.path)?.keep()
        };
        let guard = open_directory(&path)?;
        check_volume(&guard, &path)?;
        #[cfg(target_os = "macos")]
        remove_macos_acl(&guard)?;
        Ok(PrivateDir {
            path: Some(path),
            guard: Some(guard),
        })
    }
}

pub(crate) struct PrivateDir {
    path: Option<PathBuf>,
    guard: Option<File>,
}

impl PrivateDir {
    pub(crate) fn path(&self) -> &Path {
        self.path.as_deref().expect("owned output directory")
    }

    pub(crate) fn remove_generated(&self, name: &str) {
        let Some(guard) = &self.guard else { return };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Ok(name) = std::ffi::CString::new(name) {
            drop(UnlinkOnDrop {
                parent: guard,
                name,
            });
        }
        #[cfg(windows)]
        if identity(guard)
            .ok()
            .zip(open_directory(self.path()).and_then(|f| identity(&f)).ok())
            .is_some_and(|(expected, seen)| expected == seen)
        {
            let _ = std::fs::remove_file(self.path().join(name));
        }
    }

    #[cfg(test)]
    pub(crate) fn keep(mut self) -> PathBuf {
        self.path.take().expect("owned output directory")
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        if let (Some(path), Some(guard)) = (self.path.take(), self.guard.take()) {
            let same = identity(&guard)
                .ok()
                .zip(open_directory(&path).and_then(|f| identity(&f)).ok())
                .is_some_and(|(expected, seen)| expected == seen);
            drop(guard); // Windows disallows removing a pinned directory.
            if same {
                // Unknown entries are never recursively deleted.
                let _ = std::fs::remove_dir(path);
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct UnlinkOnDrop<'a> {
    parent: &'a File,
    name: std::ffi::CString,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for UnlinkOnDrop<'_> {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: the parent is still open. Flags zero forbids directory removal.
        unsafe { libc::unlinkat(self.parent.as_raw_fd(), self.name.as_ptr(), 0) };
    }
}

#[cfg(target_os = "macos")]
fn remove_macos_acl(file: &File) -> Result<()> {
    use std::ffi::c_void;
    use std::os::fd::AsRawFd;
    // Darwin sys/acl.h. A fresh empty ACL replaces inherited entries on
    // this *newly created* inode before we write any plaintext to it.
    unsafe extern "C" {
        fn acl_init(entries: libc::c_int) -> *mut c_void;
        fn acl_set_fd_np(fd: libc::c_int, acl: *mut c_void, kind: libc::c_int) -> libc::c_int;
        fn acl_free(acl: *mut c_void) -> libc::c_int;
    }
    const ACL_TYPE_EXTENDED: libc::c_int = 0x00000100;
    // SAFETY: acl_init allocates a new empty ACL with writable capacity.
    let acl = unsafe { acl_init(1) };
    if acl.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: file owns the fd, and acl was allocated by acl_init.
    let ret = unsafe { acl_set_fd_np(file.as_raw_fd(), acl, ACL_TYPE_EXTENDED) };
    let error = (ret != 0).then(io::Error::last_os_error);
    // SAFETY: release the allocation exactly once via the ACL API.
    unsafe { acl_free(acl) };
    if let Some(error) = error {
        return Err(error.into());
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_directory(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_ancestors(path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no parameters and does not retain any memory.
    let user = unsafe { libc::geteuid() };
    for ancestor in path.ancestors() {
        let m = fs::symlink_metadata(ancestor)?;
        // Sticky, system-owned temp directories are also safe: other users
        // cannot replace our newly created private directory under them.
        ensure!(
            m.is_dir()
                && (m.uid() == user || m.uid() == 0)
                && (m.mode() & 0o022 == 0 || m.mode() & 0o1000 != 0),
            "export needs a protected local temporary directory"
        );
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn check_volume(file: &File, _: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: fd is owned by file; stat points to storage for this exact OS struct.
    if unsafe { libc::fstatfs(file.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: successful fstatfs initialized stat.
    let stat = unsafe { stat.assume_init() };
    #[cfg(target_os = "linux")]
    let local = linux_local(stat.f_type as u64);
    #[cfg(target_os = "macos")]
    let local = {
        let name: Vec<_> = stat
            .f_fstypename
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| *c as u8)
            .collect();
        stat.f_flags & libc::MNT_LOCAL as u32 != 0
            && matches!(name.as_slice(), b"apfs" | b"hfs" | b"tmpfs" | b"ufs")
    };
    ensure!(
        local,
        "export needs a supported local filesystem, not a virtual or network mount"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_local(kind: u64) -> bool {
    // ext2/3/4, XFS, Btrfs, tmpfs, ramfs and F2FS; FUSE and network filesystems fail closed.
    matches!(
        kind,
        0xEF53 | 0x58465342 | 0x9123683E | 0x01021994 | 0x858458F6 | 0xF2F52010
    )
}

#[cfg(windows)]
fn open_directory(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    // Keeping a handle without FILE_SHARE_DELETE pins the directory name
    // during reconstruction and installation.
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

#[cfg(windows)]
pub(crate) fn process_user_sid() -> io::Result<[u32; 17]> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::null_mut;
    use windows_sys::Win32::Security::{
        CopySid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token = null_mut();
    // SAFETY: the pseudo handle is valid and token is a writable out pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful OpenProcessToken returned an owned handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token.cast()) };
    let mut user = [0_usize; 32]; // TOKEN_USER plus a maximum-length SID.
    let mut size = 0;
    // SAFETY: user is suitably aligned, writable, and sized as passed.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle().cast(),
            TokenUser,
            user.as_mut_ptr().cast(),
            std::mem::size_of_val(&user) as u32,
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut sid = [0_u32; 17]; // SECURITY_MAX_SID_SIZE, suitably aligned.
    // SAFETY: TOKEN_USER points into user. Copy before that buffer goes away.
    if unsafe {
        CopySid(
            std::mem::size_of_val(&sid) as u32,
            sid.as_mut_ptr().cast(),
            (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(sid)
}

#[cfg(windows)]
fn private_acl<T>(
    text: &str,
    create: impl FnOnce(&windows_sys::Win32::Security::SECURITY_ATTRIBUTES) -> io::Result<T>,
) -> io::Result<T> {
    use std::ffi::CStr;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidA, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    struct LocalAllocation(*mut std::ffi::c_void);
    impl Drop for LocalAllocation {
        fn drop(&mut self) {
            // SAFETY: both conversion APIs return allocations released by LocalFree.
            unsafe { LocalFree(self.0) };
        }
    }
    // OW grants rights to the owner but does not select one. The token's
    // default owner need not be TokenUser, so specify it at creation time.
    let mut user = process_user_sid()?;
    let mut owner = null_mut();
    // SAFETY: user contains a valid SID and owner is a writable out pointer.
    if unsafe { ConvertSidToStringSidA(user.as_mut_ptr().cast(), &mut owner) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let owner = LocalAllocation(owner.cast());
    // SAFETY: the returned SID string is NUL-terminated ASCII and still owned here.
    let sid = unsafe { CStr::from_ptr(owner.0.cast()) }
        .to_str()
        .map_err(io::Error::other)?;
    let acl: Vec<u16> = format!("O:{sid}{text}").encode_utf16().chain([0]).collect();
    let mut descriptor = null_mut();
    // SAFETY: ACL is NUL-terminated; descriptor is a writable out pointer.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let descriptor = LocalAllocation(descriptor);
    let security = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    create(&security)
}

#[cfg(windows)]
fn create_windows_private_dir(root: &Path) -> Result<PathBuf> {
    let path = root.join(format!(
        "rpool-version-{}",
        crate::monitor::registry::new_id()
    ));
    create_windows_private_dir_at(&path)?;
    Ok(path)
}

/// Creates exactly `path` (never an existing one) with an owner/SYSTEM-only,
/// inheritable ACL.
#[cfg(windows)]
fn create_windows_private_dir_at(path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    private_acl("D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)", |security| {
        // SAFETY: wide and security descriptor are valid for this entire call.
        if unsafe { CreateDirectoryW(wide.as_ptr(), security) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })?;
    Ok(())
}

#[cfg(windows)]
fn create_windows_private_file(root: &Path) -> Result<tempfile::NamedTempFile> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let path = root.join("payload.tmp");
    let file = create_windows_private_file_at(
        &path,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        FILE_ATTRIBUTE_NORMAL,
    )?;
    Ok(tempfile::NamedTempFile::from_parts(
        file,
        tempfile::TempPath::try_from_path(path)?,
    ))
}

#[cfg(windows)]
pub(crate) fn create_windows_private_file_at(
    path: &Path,
    share_mode: u32,
    flags: u32,
) -> io::Result<File> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, CREATE_NEW};
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    wide.push(0);
    // Protection belongs to the file itself and is not inherited; moving
    // the file to another directory on this volume preserves that protection.
    private_acl("D:P(A;;FA;;;OW)(A;;FA;;;SY)", |security| {
        // SAFETY: wide and security descriptor are valid for this call.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                share_mode,
                security,
                CREATE_NEW,
                flags,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful CreateFileW returns an owned file handle.
        Ok(unsafe { File::from_raw_handle(handle.cast()) })
    })
}

#[cfg(windows)]
pub(crate) fn identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file owns this handle and info is writable for the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

#[cfg(windows)]
pub(crate) fn check_volume(file: &File, path: &Path) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationByHandleW};
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        bail!("export needs a local disk")
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        bail!("export needs a local disk")
    };
    let root = [u16::from(letter), b':' as u16, 0x005C, 0]; // C:\ in UTF-16
                                                            // SAFETY: root is a terminated UTF-16 drive root without interior NUL.
    ensure!(
        unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED,
        "export needs a fixed local disk"
    );
    let mut filesystem = [0u16; 64];
    // SAFETY: file owns the handle, filesystem is sized as passed; all unused outputs are null.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle().cast(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            filesystem.as_mut_ptr(),
            filesystem.len() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let end = filesystem
        .iter()
        .position(|v| *v == 0)
        .unwrap_or(filesystem.len());
    let kind = String::from_utf16_lossy(&filesystem[..end]);
    ensure!(
        matches!(kind.to_ascii_uppercase().as_str(), "NTFS" | "REFS"),
        "export needs a supported local filesystem, not a virtual or network mount"
    );
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn open_directory(_: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "local export unsupported on this platform",
    ))
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn identity(_: &File) -> io::Result<(u64, u64)> {
    Err(io::ErrorKind::Unsupported.into())
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn check_volume(_: &File, _: &Path) -> Result<()> {
    bail!("local export unsupported on this platform")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use std::io::Write;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn directory_replaced_during_copy_receives_no_plaintext() {
        let temp = tempfile::tempdir().unwrap();
        let selected = temp.path().join("selected");
        let original = temp.path().join("original");
        fs::create_dir(&selected).unwrap();
        let root = LocalRoot::open(&selected).unwrap();
        let result = root.install_new("copy.txt", |file| {
            fs::rename(&selected, &original)?;
            fs::create_dir(&selected)?;
            file.write_all(b"private")?;
            Ok(())
        });
        assert!(result.is_err());
        for dir in [&selected, &original] {
            assert!(fs::read_dir(dir).unwrap().next().is_none());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn exported_files_do_not_keep_inherited_acl() {
        use std::process::Command;
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("inheriting");
        fs::create_dir(&directory).unwrap();
        let status = Command::new("/bin/chmod")
            .args(["+a", "everyone allow read,readattr,file_inherit"])
            .arg(&directory)
            .status()
            .unwrap();
        assert!(status.success());
        let probe = directory.join("probe");
        fs::write(&probe, b"fixture").unwrap();
        let list = |p: &Path| {
            let out = Command::new("/bin/ls")
                .env("LC_ALL", "C")
                .arg("-le")
                .arg(p)
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap()
        };
        assert!(list(&probe).contains("group:everyone inherited allow"));
        let local = LocalRoot::open(&directory).unwrap();
        local
            .install_new("private.txt", |file| {
                // The selected, ACL-inheriting folder contains only the probe
                // until publication; no other user can open a staging inode here.
                assert_eq!(fs::read_dir(&directory)?.count(), 1);
                file.write_all(b"sealed revision")?;
                Ok(())
            })
            .unwrap();
        assert!(!list(&directory.join("private.txt")).contains("group:everyone"));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn rejects_replaced_export_root_before_creating_any_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("local");
        fs::create_dir(&root).unwrap();
        let local = LocalRoot::open(&root).unwrap();
        fs::rename(&root, temp.path().join("old")).unwrap();
        fs::create_dir(&root).unwrap();
        assert!(local.private_dir().is_err());
        assert!(fs::read_dir(&root).unwrap().next().is_none());
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    #[ignore = "requires supported local user temporary storage"]
    fn native_user_temp_can_create_protected_export_directory() {
        let local = LocalRoot::open(&user_temp_dir().unwrap()).unwrap();
        let copy = local.private_dir().unwrap();
        assert!(copy.path().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(copy.path()).unwrap().permissions().mode() & 0o077,
                0
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn local_allowlist_rejects_fuse_nfs_and_unknown() {
        assert!(linux_local(0xEF53));
        assert!(!linux_local(0x65735546));
        assert!(!linux_local(0x6969));
        assert!(!linux_local(0));
    }
}
