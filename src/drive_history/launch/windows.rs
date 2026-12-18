//! Windows dispatch: the Shell's explicit "open" verb through ShellExecuteExW,
//! so the Attachment Execution Service (Internet-zone warning, SmartScreen,
//! Office Protected View) and UAC stay in charge. No parameters, no "runas",
//! no CreateProcess shortcut that would skip the zone check.
use super::format;
use crate::drive_history::export_local::{identity, LocalRoot};
use anyhow::{bail, ensure, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(not(test))]
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
};
#[cfg(not(test))]
use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize};
#[cfg(not(test))]
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};

const ZONE_STREAM: &str = ":Zone.Identifier";
const ZONE_TEXT: &[u8] = b"[ZoneTransfer]\r\nZoneId=3\r\n";

#[derive(PartialEq, Eq)]
struct Sealed {
    volume: u64,
    index: u64,
    size: u64,
    written: u64,
}

fn info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file owns the handle and info is writable for the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn sealed(file: &File) -> Result<Sealed> {
    let (volume, index) = identity(file)?;
    let meta = file.metadata()?;
    Ok(Sealed {
        volume,
        index,
        size: meta.len(),
        written: meta.last_write_time(),
    })
}

/// ShellExecute can inherit environment variables and the caller's token.
/// Do not hand an app our provider credentials or an elevated session.
fn desktop_context() -> Result<()> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = std::ptr::null_mut();
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
    let mut written = 0;
    // SAFETY: we own the returned handle and only query its elevation bit.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size,
            &mut written,
        );
        CloseHandle(token);
        ensure!(
            ok != 0 && written == size && elevation.TokenIsElevated == 0,
            "open files only from a non-elevated desktop session"
        );
    }
    let sensitive = std::env::vars_os().any(|(key, _)| {
        let name = key.to_string_lossy().to_ascii_uppercase();
        name.starts_with("RCLONE_CONFIG_")
            || name.starts_with("RPOOL_SECRET")
            || [
                "PASSWORD",
                "PASSPHRASE",
                "SECRET",
                "TOKEN",
                "CREDENTIAL",
                "API_KEY",
                "PRIVATE_KEY",
                "ACCESS_KEY",
            ]
            .iter()
            .any(|part| name.contains(part))
    });
    ensure!(
        !sensitive,
        "open files from a desktop session without credential environment variables"
    );
    Ok(())
}

pub(super) fn run(
    root: &LocalRoot,
    name: &str,
    hash: &str,
    size: u64,
    approved: (u64, u64),
    dispatched: &mut bool,
) -> Result<()> {
    desktop_context()?;
    let path = root.path().join(name);
    // Read access only, and no FILE_SHARE_WRITE/DELETE: while this handle is
    // open nobody can modify, replace or delete the verified bytes. A reparse
    // point is opened itself (not followed) and then refused.
    let mut file = OpenOptions::new()
        .read(true)
        .access_mode(GENERIC_READ | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)
        .context("cannot open the private snapshot exclusively")?;
    super::check_approval(&file, approved)?;
    let meta = file.metadata()?;
    let details = info(&file)?;
    ensure!(
        meta.is_file()
            && meta.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)
                == 0
            && details.nNumberOfLinks == 1
            && meta.len() == size
            && identity(&file)?.0 == identity(root.directory())?.0,
        "the snapshot is not the exact single regular file that was approved"
    );
    let head = format::verify_stream(&mut file, size, hash)?;
    format::check_document(name, &head)?;
    // Marker first (a read-only file refuses stream writes), then read-only.
    ensure_zone_marker(&path)?;
    let mut permissions = meta.permissions();
    permissions.set_readonly(true);
    file.set_permissions(permissions)
        .context("cannot make the private snapshot read-only")?;
    let result = (|| -> Result<()> {
        let seal = sealed(&file)?;
        recheck(root, &path, &seal)?;
        shell_open(&path, root.path(), dispatched)
    })();
    // Windows refuses to delete read-only files. Undo only our own change,
    // via this same exclusive handle, and never after attempting ShellExecute.
    if !*dispatched && !meta.permissions().readonly() {
        let _ = file.set_permissions(meta.permissions());
    }
    result
}

/// Keeps an Internet-zone (3) or Restricted (4) marker; anything else, or no
/// marker, becomes ZoneId=3. A stricter existing marker is never weakened.
fn ensure_zone_marker(path: &Path) -> Result<()> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(ZONE_STREAM);
    let stream = PathBuf::from(stream);
    if let Ok(existing) = File::open(&stream) {
        let mut text = String::new();
        // Lossy: a marker that is not valid text is rewritten below.
        if existing.take(4096).read_to_string(&mut text).is_ok() {
            let zone = text
                .lines()
                .find_map(|l| l.trim().strip_prefix("ZoneId="))
                .and_then(|z| z.trim().parse::<u32>().ok());
            if matches!(zone, Some(3 | 4)) {
                return Ok(());
            }
        }
    }
    let mut marker = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&stream)
        .context(
            "cannot mark the snapshot as downloaded (Zone.Identifier); is this an NTFS volume?",
        )?;
    marker.write_all(ZONE_TEXT)?;
    marker.sync_all()?;
    Ok(())
}

/// The name must still resolve to the same, unchanged file right before the
/// Shell resolves it by path.
fn recheck(root: &LocalRoot, path: &Path, seal: &Sealed) -> Result<()> {
    root.check_path()?;
    let probe = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let now = probe.metadata()?;
    ensure!(
        now.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && identity(&probe)? == (seal.volume, seal.index)
            && now.len() == seal.size
            && now.last_write_time() == seal.written,
        "the snapshot was replaced or changed just before opening; nothing was opened"
    );
    Ok(())
}

#[cfg(not(test))]
fn wide(text: &std::ffi::OsStr) -> Result<Vec<u16>> {
    let mut wide: Vec<u16> = text.encode_wide().collect();
    ensure!(!wide.contains(&0), "invalid path");
    wide.push(0);
    Ok(wide)
}

/// Never invoke COM or the desktop Shell in a test binary. No handoff occurs.
#[cfg(test)]
fn shell_open(_: &Path, _: &Path, _: &mut bool) -> Result<()> {
    bail!("test build: Windows shell opener is disabled")
}

#[cfg(not(test))]
fn shell_open(path: &Path, folder: &Path, dispatched: &mut bool) -> Result<()> {
    // The pin's canonical path has the \\?\ prefix, which the Shell rejects.
    let plain = |p: &Path| -> Result<PathBuf> {
        let text = p.to_str().context("the path is not valid Unicode")?;
        let text = text.strip_prefix(r"\\?\").unwrap_or(text);
        ensure!(
            !text.starts_with("UNC\\"),
            "network paths are not supported"
        );
        Ok(PathBuf::from(text))
    };
    let (file, folder) = (plain(path)?, plain(folder)?);
    let (file, folder) = (wide(file.as_os_str())?, wide(folder.as_os_str())?);
    ensure!(
        file.len() <= 260,
        "the snapshot path is too long for the Shell"
    );
    let verb = wide("open".as_ref())?;
    // A fresh thread has a clean COM apartment; ShellExecuteExW may show the
    // OS security dialog and blocks until it is answered.
    let outcome = std::thread::scope(|scope| {
        scope
            .spawn(|| -> io::Result<()> {
                // SAFETY: valid reserved pointer; flags are APARTMENTTHREADED | DISABLE_OLE1DDE.
                let init = unsafe { CoInitializeEx(std::ptr::null(), 0x2 | 0x4) };
                if init < 0 {
                    return Err(io::Error::other("could not initialize the desktop shell"));
                }
                // SAFETY: SHELLEXECUTEINFOW is plain data; all-zero is a valid empty value.
                let mut request: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
                request.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
                request.fMask = SEE_MASK_NOASYNC; // no SEE_MASK_FLAG_NO_UI: the OS may warn
                request.lpVerb = verb.as_ptr();
                request.lpFile = file.as_ptr();
                request.lpDirectory = folder.as_ptr();
                request.nShow = 1; // SW_SHOWNORMAL
                *dispatched = true;
                // SAFETY: request and all strings it points to outlive the call.
                let ok = unsafe { ShellExecuteExW(&mut request) };
                let result = if ok == 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                };
                if init >= 0 {
                    // SAFETY: balances the successful CoInitializeEx above.
                    unsafe { CoUninitialize() };
                }
                result
            })
            .join()
    });
    match outcome {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(anyhow::Error::new(error).context(
            "Windows did not open the file (it may have been declined in the security prompt)",
        )),
        Err(_) => bail!("opening the file failed unexpectedly"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drive_history::launch::{launch_tracked, Kind};

    #[test]
    fn test_shell_is_disabled_and_does_not_claim_dispatch() {
        let mut dispatched = false;
        let invalid = Path::new("\0");
        let error = shell_open(invalid, invalid, &mut dispatched).unwrap_err();
        assert!(error.to_string().contains("opener is disabled"));
        assert!(!dispatched);
    }

    #[test]
    fn executable_and_stream_names_fail_before_desktop_access() {
        for name in [
            "tool",
            "report.pdf.EXE",
            "report.pdf:payload.exe",
            "run.cmd",
        ] {
            let mut dispatched = false;
            let error = launch_tracked(
                Path::new("\0"),
                name,
                &"0".repeat(64),
                1,
                Kind::Document,
                (0, 0),
                &mut dispatched,
            )
            .unwrap_err();
            let message = error.to_string();
            assert!(message.contains("file type") || message.contains("file name"));
            assert!(!dispatched);
        }
    }

    #[test]
    fn zone_marker_marks_a_private_copy_and_preserves_restricted_zone() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("notes.txt");
        let stream = dir.path().join("notes.txt:Zone.Identifier");
        std::fs::write(&path, b"notes")?;
        ensure_zone_marker(&path)?;
        assert_eq!(std::fs::read(&stream)?, ZONE_TEXT);
        let restricted = b"[ZoneTransfer]\r\nZoneId=4\r\n";
        std::fs::write(&stream, restricted)?;
        ensure_zone_marker(&path)?;
        assert_eq!(std::fs::read(&stream)?.as_slice(), restricted);
        assert_eq!(std::fs::read(&path)?.as_slice(), b"notes");
        Ok(())
    }
}
