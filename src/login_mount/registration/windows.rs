//! Current-user Windows startup entry. Never runs a shell or touches system-wide settings.
use anyhow::{bail, Context, Result};
use std::ptr;
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
    System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    },
};

/// The one value this app owns; older versions did not use it.
const NAME: &str = "RPool.LoginMount";
/// Explorer's per-user login registration point.
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Make a NUL-terminated UTF-16 registry string.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Owns the open HKCU key for the duration of one operation.
struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened successfully by key(), owned until this drop.
        unsafe { RegCloseKey(self.0) };
    }
}

/// Open/create HKCU Run with the minimum access to check and update this value.
fn key(create: bool) -> Result<Option<Key>> {
    let mut handle = ptr::null_mut();
    let path = wide(RUN);
    let access = KEY_QUERY_VALUE | KEY_SET_VALUE;
    // SAFETY: NUL-terminated path and valid out-pointer; optional arguments null.
    let code = unsafe {
        if create {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                access,
                ptr::null(),
                &mut handle,
                ptr::null_mut(),
            )
        } else {
            RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, access, &mut handle)
        }
    };
    if !create && code == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check(code).context("Open current-user startup settings")?;
    Ok(Some(Key(handle)))
}

/// Convert the Win32 status returned directly by registry APIs.
fn check(code: u32) -> std::io::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(code as i32))
    }
}

/// Is the value missing or a command from this adapter? Never adopt foreign data.
fn owned(key: &Key, name: &[u16]) -> Result<bool> {
    let mut data = [0u16; 261];
    let mut bytes = std::mem::size_of_val(&data) as u32;
    let mut kind = 0;
    // SAFETY: name terminates in NUL; length is exactly the writable aligned buffer size.
    let code = unsafe {
        RegQueryValueExW(
            key.0,
            name.as_ptr(),
            ptr::null(),
            &mut kind,
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    check(code).context("Read current-user RPool startup value")?;
    let len = (bytes / 2) as usize;
    if kind == REG_SZ && bytes % 2 == 0 && (1..=data.len()).contains(&len) && data[len - 1] == 0 {
        if let Ok(text) = String::from_utf16(&data[..len - 1]) {
            let suffix = format!("\" {}", super::FLAG);
            if let Some(exe) = text.strip_prefix('"').and_then(|s| s.strip_suffix(&suffix)) {
                if super::windows_command(exe.as_ref()).is_ok_and(|expected| expected == text) {
                    return Ok(true);
                }
            }
        }
    }
    bail!("An unrelated value occupies the RPool login entry; it was not changed")
}

/// Install only a validated, fully quoted REG_SZ launch command.
pub(super) fn set(command: &str) -> Result<()> {
    let key = key(true)?.context("Missing startup registry key")?;
    let name = wide(NAME);
    owned(&key, &name)?;
    let data = wide(command);
    // SAFETY: the strings live across the call; size includes the terminating NUL.
    let status = unsafe {
        RegSetValueExW(
            key.0,
            name.as_ptr(),
            0,
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        )
    };
    check(status).context("Register RPool for current-user login")
}

/// Unregister only our value without deleting other startup settings.
pub(super) fn remove() -> Result<()> {
    let Some(key) = key(false)? else {
        return Ok(());
    };
    let name = wide(NAME);
    if owned(&key, &name)? {
        // SAFETY: open key and NUL-terminated string.
        let status = unsafe { RegDeleteValueW(key.0, name.as_ptr()) };
        if status != ERROR_FILE_NOT_FOUND {
            check(status).context("Remove RPool from current-user login")?;
        }
    }
    Ok(())
}
