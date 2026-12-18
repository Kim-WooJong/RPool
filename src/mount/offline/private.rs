//! Owner/ACL checks adapted from the private disk module of backup/run.rs.
//! Keep these in sync until the disk primitives are shared by the two callers.
use anyhow::{ensure, Result};
use std::fs::File;

/// Unix mode, owner, link count and Darwin extended ACL checks.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod platform {
    use super::*;
    #[cfg(target_os = "macos")]
    use anyhow::Context;
    use std::os::unix::fs::MetadataExt;
    #[cfg(target_os = "macos")]
    use std::{io, os::fd::AsRawFd};

    /// Reject permissive modes and shared file inodes.
    pub(super) fn verify_private(file: &File, directory: bool) -> Result<()> {
        let md = file.metadata()?;
        let kind = if directory {
            md.is_dir()
        } else {
            md.is_file() && md.nlink() == 1
        };
        // SAFETY: geteuid has no arguments.
        let user = unsafe { libc::geteuid() };
        ensure!(
            kind && md.uid() == user && md.mode() & 0o077 == 0,
            "offline entry is not owner-only"
        );
        #[cfg(target_os = "macos")]
        verify_no_acl(file)?;
        Ok(())
    }

    /// Darwin ACL grants are independent of Unix group/other mode bits.
    #[cfg(target_os = "macos")]
    fn verify_no_acl(file: &File) -> Result<()> {
        use std::ffi::c_void;
        use std::ptr::null_mut;
        unsafe extern "C" {
            fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> *mut c_void;
            fn acl_get_entry(
                acl: *mut c_void,
                entry: libc::c_int,
                out: *mut *mut c_void,
            ) -> libc::c_int;
            fn acl_free(acl: *mut c_void) -> libc::c_int;
        }
        const EXTENDED: libc::c_int = 0x100;
        const FIRST: libc::c_int = 0;
        // SAFETY: the fd is pinned and the constant is Darwin ACL_TYPE_EXTENDED.
        let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), EXTENDED) };
        if acl.is_null() {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(libc::ENOENT | libc::ENOATTR) => Ok(()), // No extended ACL.
                _ => Err(error).context("read offline entry ACL"),
            };
        }
        let mut entry = null_mut();
        // SAFETY: acl is owned here and entry is a writable out pointer.
        let result = unsafe { acl_get_entry(acl, FIRST, &mut entry) };
        let error = io::Error::last_os_error();
        // SAFETY: release the single owned ACL allocation.
        unsafe { acl_free(acl) };
        // The kernel supplied the ACL; an invalid FIRST index means zero entries.
        ensure!(
            result == -1 && error.raw_os_error() == Some(libc::EINVAL),
            "offline entry has an extended ACL"
        );
        Ok(())
    }
}

/// Windows security descriptor, owner SID and private inheritance checks.
#[cfg(windows)]
mod platform {
    use super::*;
    use anyhow::Context;
    use std::ptr::{addr_of_mut, null_mut};
    use std::{
        fs::Metadata,
        io,
        os::windows::{fs::MetadataExt, io::AsRawHandle},
    };
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::{
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        *,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    /// Refuse all reparse points, not just symlink-tagged ones.
    fn is_link(metadata: &Metadata) -> bool {
        metadata.file_type().is_symlink()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    /// Verify entry type and hard-link count before examining the ACL.
    pub(super) fn verify_private(file: &File, directory: bool) -> Result<()> {
        let md = file.metadata()?;
        let kind = if directory { md.is_dir() } else { md.is_file() };
        ensure!(
            kind && !is_link(&md),
            "offline entry is a link, junction or wrong type"
        );
        if !directory {
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: file owns the handle and info is a writable output.
            if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) } == 0 {
                return Err(io::Error::last_os_error().into());
            }
            ensure!(info.nNumberOfLinks == 1, "offline file has hard links");
        }
        verify_acl(file, directory)
    }

    /// Owns the buffer returned by GetSecurityInfo.
    struct Descriptor(PSECURITY_DESCRIPTOR);
    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: released exactly once with the required allocator.
            unsafe { LocalFree(self.0.cast()) };
        }
    }

    /// Owned process token used for the current user's SID.
    struct Token(HANDLE);
    impl Drop for Token {
        fn drop(&mut self) {
            // SAFETY: successful OpenProcessToken returned an owned handle.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Construct an aligned, bounded SID for comparison.
    fn known_sid(kind: WELL_KNOWN_SID_TYPE) -> Result<[u32; 17]> {
        let mut sid = [0_u32; 17]; // SECURITY_MAX_SID_SIZE, suitably aligned.
        let mut size = std::mem::size_of_val(&sid) as u32;
        // SAFETY: sid points to size writable bytes and the SID is not domain-relative.
        if unsafe { CreateWellKnownSid(kind, null_mut(), sid.as_mut_ptr().cast(), &mut size) } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(sid)
    }

    /// Permit only this owner, owner rights and the SYSTEM account.
    fn verify_acl(file: &File, directory: bool) -> Result<()> {
        let (mut owner, mut dacl, mut descriptor) = (null_mut(), null_mut(), null_mut());
        // SAFETY: outputs borrow the descriptor allocation, owned here on success.
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle().cast(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32)).context("read offline ACL");
        }
        let descriptor = Descriptor(descriptor);
        ensure!(
            !owner.is_null() && !dacl.is_null(),
            "offline entry lacks an owner-only ACL"
        );
        if directory {
            let (mut control, mut revision) = (0, 0);
            // SAFETY: the descriptor and both outputs are valid.
            if unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) }
                == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            ensure!(
                control & SE_DACL_PROTECTED != 0,
                "offline directory inherits an untrusted ACL"
            );
        }
        let mut token = null_mut();
        // SAFETY: the pseudo handle is valid and token is a writable out pointer.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let token = Token(token);
        let mut user = [0_usize; 32]; // TOKEN_USER plus a maximum-length SID.
        let mut size = 0;
        // SAFETY: user is suitably aligned, writable, and sized as passed.
        if unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                user.as_mut_ptr().cast(),
                std::mem::size_of_val(&user) as u32,
                &mut size,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: success initialized TOKEN_USER with a SID in the buffer.
        let current = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        // SAFETY: owner and current are valid SIDs for their owning buffers' lifetimes.
        ensure!(
            unsafe { EqualSid(owner, current) } != 0,
            "offline entry belongs to another user"
        );
        let mut system = known_sid(WinLocalSystemSid)?;
        let mut owner_rights = known_sid(WinCreatorOwnerRightsSid)?;
        let mut info = ACL_SIZE_INFORMATION::default();
        // SAFETY: dacl is inside the live descriptor and info is a sized output.
        if unsafe {
            GetAclInformation(
                dacl,
                addr_of_mut!(info).cast(),
                std::mem::size_of_val(&info) as u32,
                AclSizeInformation,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        for i in 0..info.AceCount {
            let mut ace = null_mut();
            // SAFETY: the ACL is live and ace is a writable out pointer.
            if unsafe { GetAce(dacl, i, &mut ace) } == 0 {
                return Err(io::Error::last_os_error().into());
            }
            // SAFETY: GetAce returned a pointer into the system descriptor.
            let header = unsafe { &*ace.cast::<ACE_HEADER>() };
            let sid_offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
            ensure!(
                header.AceType == 0 && usize::from(header.AceSize) >= sid_offset + 8,
                "offline entry has an unexpected ACL entry"
            ); // ACCESS_ALLOWED_ACE_TYPE
            if directory {
                let inherited = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
                ensure!(
                    u32::from(header.AceFlags) & inherited == inherited,
                    "offline directory lacks private child inheritance"
                );
            }
            // SAFETY: the access-allowed layout and SID header fit within AceSize.
            let sid = unsafe { ace.cast::<u8>().add(sid_offset) };
            let subauthorities = unsafe { *sid.add(1) };
            ensure!(
                usize::from(header.AceSize) >= sid_offset + 8 + 4 * usize::from(subauthorities),
                "offline entry has a malformed ACL SID"
            );
            // SAFETY: the SIDs and their backing buffers are live and bounded.
            let private = unsafe {
                IsValidSid(sid.cast()) != 0
                    && (EqualSid(sid.cast(), owner) != 0
                        || EqualSid(sid.cast(), owner_rights.as_mut_ptr().cast()) != 0
                        || EqualSid(sid.cast(), system.as_mut_ptr().cast()) != 0)
            };
            ensure!(private, "offline entry grants access to another user");
        }
        Ok(())
    }
}

/// Verify ownership and access without requiring a read-only mode (e.g. a password file).
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) fn owner_only(file: &File, directory: bool) -> Result<()> {
    platform::verify_private(file, directory)
}

/// Refuse credential handling on platforms without an owner/ACL implementation.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn owner_only(_: &File, _: bool) -> Result<()> {
    anyhow::bail!("no private file checks on this platform")
}

/// Require owner privacy on both directories and files, plus read-only files.
pub(super) fn check(file: &File, directory: bool) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    owner_only(file, directory)?;
    ensure!(
        directory || file.metadata()?.permissions().readonly(),
        "offline file is not read-only"
    );
    Ok(())
}
