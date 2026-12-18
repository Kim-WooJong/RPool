//! WinFsp accepts directories as well as letters. Never probe the contents
//! of an occupied drive or turn an ambiguous OS answer into permission.
use anyhow::{ensure, Result};
use std::path::Path;

/// Match drive tokens only. A path like D:\folder is not a request for D:.
fn letter(target: &Path) -> Option<u8> {
    match target.to_str()?.as_bytes() {
        [c, b':'] | [c, b':', b'/' | b'\\'] if c.is_ascii_alphabetic() => {
            Some(c.to_ascii_uppercase())
        }
        _ => None,
    }
}

/// Both the logical volume view and the DOS device namespace must be free.
fn admit(c: u8, drives: u32, device_absent: impl FnOnce() -> bool) -> Result<()> {
    ensure!(
        drives != 0,
        "cannot determine occupied Windows drive letters"
    );
    ensure!(
        drives & (1u32 << (c - b'A')) == 0,
        "mount drive letter is already in use"
    );
    ensure!(
        device_absent(),
        "drive letter is reserved or its availability could not be verified"
    );
    Ok(())
}

/// The final claim still belongs to WinFsp; never detach any competing target.
#[cfg(windows)]
pub(crate) fn check_native_letter(target: &Path) -> Result<()> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_FILE_NOT_FOUND};
    use windows_sys::Win32::Storage::FileSystem::{GetLogicalDrives, QueryDosDeviceW};
    let Some(c) = letter(target) else {
        return Ok(());
    };
    // SAFETY: no pointers or preconditions for GetLogicalDrives.
    admit(c, unsafe { GetLogicalDrives() }, || {
        let name = [u16::from(c), u16::from(b':'), 0];
        let mut buf = [0u16; 1024];
        // SAFETY: the name is terminated and the writable buffer length is in
        // wide characters. Read the thread's error immediately on failure.
        unsafe {
            QueryDosDeviceW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) == 0
                && GetLastError() == ERROR_FILE_NOT_FOUND
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_do_not_capture_directory_targets() {
        for path in ["r:", "R:/", "r:\\"] {
            assert_eq!(letter(Path::new(path)), Some(b'R'));
        }
        for path in ["", "r", "R:relative", "R:\\dir", "1:", "//server/share"] {
            assert!(letter(Path::new(path)).is_none());
        }
    }

    #[test]
    fn ambiguous_or_busy_is_not_free() {
        for c in b'A'..=b'Z' {
            let bit = 1u32 << (c - b'A');
            assert!(admit(c, 0, || panic!("unknown mask")).is_err());
            assert!(admit(c, bit, || panic!("already occupied")).is_err());
            assert!(admit(c, !bit, || false).is_err());
            assert!(admit(c, !bit, || true).is_ok());
        }
    }
}
