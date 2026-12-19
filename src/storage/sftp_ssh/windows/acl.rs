//! Conservative DACL policy. Never try to subtract denies from grants or
//! expand groups. Only ordinary allow/deny ACEs are understood. A user input
//! must be owned by the process user; the system client and every ancestor
//! of it must be under Windows servicing control, not user control.

use super::files::Access;
use anyhow::{ensure, Result};
use std::fs::File;
use std::mem::{offset_of, size_of_val};
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{LocalFree, GENERIC_EXECUTE, GENERIC_READ};
use windows_sys::Win32::Security::{
    Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
    *,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ADD_SUBDIRECTORY, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ,
};

struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: sole owner of a successful GetSecurityInfo allocation.
        unsafe { LocalFree(self.0.cast()) };
    }
}

pub(super) struct Principals {
    user: [u32; 17],
}

/// Match an exact NT-authority SID. The servicing SID is the Windows
/// Modules Installer (NT SERVICE\TrustedInstaller), not all service SIDs.
fn nt_sid(sid: &[u8], parts: &[u32]) -> bool {
    sid.len() == 8 + 4 * parts.len()
        && sid[..8] == [1, parts.len() as u8, 0, 0, 0, 0, 0, 5]
        && sid[8..]
            .chunks_exact(4)
            .zip(parts)
            .all(|(a, b)| a == b.to_le_bytes())
}

fn servicing(sid: &[u8]) -> bool {
    nt_sid(sid, &[18]) // LocalSystem
        || nt_sid(sid, &[32, 544]) // builtin Administrators
        || nt_sid(sid, &[80, 956008885, 3418522649, 1831038044, 1853292631, 2271478464])
}

fn safe_public_mask(mask: u32, root: bool) -> bool {
    // Stock drive roots can permit creation of *new* subdirectories. That
    // cannot replace our existing protected child. Never allow DELETE_CHILD,
    // write attributes/reparse, WRITE_DAC, WRITE_OWNER or generic write/all.
    let readonly = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE | GENERIC_READ | GENERIC_EXECUTE;
    let allowed = readonly | if root { FILE_ADD_SUBDIRECTORY } else { 0 };
    mask & !allowed == 0
}

impl Principals {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            user: crate::drive_history::export_local::process_user_sid()?,
        })
    }

    fn current(&self, sid: &[u8]) -> bool {
        // SAFETY: the full aligned SID buffer is initialized, including unused
        // words. process_user_sid returned a copied, valid process-token SID.
        let bytes = unsafe {
            std::slice::from_raw_parts(self.user.as_ptr().cast::<u8>(), size_of_val(&self.user))
        };
        sid.len() == 8 + 4 * usize::from(bytes[1]) && bytes.starts_with(sid)
    }

    pub(super) fn inspect(
        &self,
        file: &File,
        access: Access,
        directory: bool,
        root: bool,
    ) -> Result<blake3::Hash> {
        let (mut owner, mut dacl, mut descriptor) = (null_mut(), null_mut(), null_mut());
        // SAFETY: borrowed handle and writable outputs. Returned owner and
        // DACL are inside the descriptor kept live until inspection completes.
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
        ensure!(
            status == 0 && !descriptor.is_null(),
            "cannot inspect SSH security descriptor"
        );
        let descriptor = Descriptor(descriptor);
        ensure!(
            !owner.is_null() && !dacl.is_null()
                // SAFETY: pointers are non-null outputs of GetSecurityInfo.
                && unsafe { IsValidSid(owner) != 0 && IsValidAcl(dacl) != 0 },
            "missing or invalid SSH owner or DACL"
        );
        // SAFETY: validated SID inside the live descriptor.
        let owner =
            unsafe { std::slice::from_raw_parts(owner.cast::<u8>(), GetLengthSid(owner) as usize) };
        let system = access == Access::System;
        let private = !directory && !system;
        let trusted = |sid: &[u8]| {
            (!system && self.current(sid))
                || if private {
                    nt_sid(sid, &[18]) || nt_sid(sid, &[32, 544])
                } else {
                    servicing(sid)
                }
        };
        ensure!(
            if private {
                self.current(owner)
            } else {
                trusted(owner)
            },
            "untrusted owner of SSH input or ancestor"
        );
        let mut info = ACL_SIZE_INFORMATION::default();
        let (mut control, mut revision) = (0, 0);
        // SAFETY: both security structures are live; output types match the APIs.
        ensure!(
            unsafe {
                GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) != 0
                    && GetAclInformation(
                        dacl,
                        (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                        size_of_val(&info) as u32,
                        AclSizeInformation,
                    ) != 0
            },
            "cannot inspect SSH DACL"
        );
        let mut digest = blake3::Hasher::new_derive_key("rpool SSH Windows owner and DACL v1");
        digest.update(owner);
        digest.update(&control.to_le_bytes());
        digest.update(&info.AceCount.to_le_bytes());
        for index in 0..info.AceCount {
            let mut raw = null_mut();
            // SAFETY: bounded index in a validated DACL, writable output.
            ensure!(
                unsafe { GetAce(dacl, index, &mut raw) } != 0 && !raw.is_null(),
                "cannot inspect SSH ACE"
            );
            // SAFETY: GetAce returned a valid header in the live ACL.
            let header = unsafe { &*raw.cast::<ACE_HEADER>() };
            let offset = offset_of!(ACCESS_ALLOWED_ACE, SidStart);
            let size = usize::from(header.AceSize);
            // Standard ACCESS_ALLOWED_ACE (0) and ACCESS_DENIED_ACE (1) have
            // identical mask/SID layouts. Reject callback/object ACEs etc.
            ensure!(
                matches!(header.AceType, 0 | 1) && size >= offset + 8,
                "unsupported SSH ACE"
            );
            // SAFETY: the validated ACE spans AceSize bytes. Verify its SID
            // length before calling any SID API on the inline data.
            let ace = unsafe { std::slice::from_raw_parts(raw.cast::<u8>(), size) };
            let sid = &ace[offset..];
            ensure!(
                sid.len() == 8 + 4 * usize::from(sid[1])
                    && unsafe { IsValidSid(raw.cast::<u8>().add(offset).cast()) != 0 },
                "invalid SSH ACE SID"
            );
            digest.update(ace);
            let inherit_only = u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0;
            if header.AceType == 1 || (directory && inherit_only) || trusted(sid) {
                continue;
            }
            // SAFETY: standard ACE layout and minimum size were checked above.
            let mask = unsafe { (*raw.cast::<ACCESS_ALLOWED_ACE>()).Mask };
            ensure!(
                !private && safe_public_mask(mask, root),
                "SSH input or ancestor grants unsafe access"
            );
        }
        Ok(digest.finalize())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_grants_cannot_replace_existing_entries() {
        assert!(safe_public_mask(
            FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
            false
        ));
        assert!(safe_public_mask(FILE_ADD_SUBDIRECTORY, true));
        assert!(!safe_public_mask(FILE_ADD_SUBDIRECTORY, false));
        for mask in [
            0x2, 0x40, 0x100, 0x10000, 0x40000, 0x80000, 0x10000000, 0x40000000,
        ] {
            assert!(!safe_public_mask(mask, true));
        }
    }
}
