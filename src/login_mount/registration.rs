//! Per-user desktop login registration. Never launches or stops an existing process.
use anyhow::{bail, Context, Result};
#[cfg(any(target_os = "macos", target_os = "linux", test))]
use std::path::Path;
use std::path::PathBuf;

#[cfg(windows)]
mod windows;

/// Marker shared with the CLI/launcher; no pool parameters in the OS entry.
const FLAG: &str = "--login-auto-mount";
/// Signature of our versioned text entries, to leave unrelated files alone.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
const MARKER: &str = "X-RPool-LoginMount=1";

/// Install or repair this app's trigger at the user's request.
pub(super) fn enable() -> Result<()> {
    let exe = executable()?;
    #[cfg(windows)]
    return windows::set(&windows_command(exe.as_os_str())?);
    #[cfg(target_os = "macos")]
    return write_entry(&entry_path()?, &launch_agent(&exe)?);
    #[cfg(target_os = "linux")]
    return write_entry(&entry_path()?, &desktop_entry(&exe)?);
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = exe;
        bail!("Login mounts are not supported on this platform");
    }
}

/// Remove only this app's trigger. A running GUI is unaffected.
pub(super) fn disable() -> Result<()> {
    #[cfg(windows)]
    return windows::remove();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return remove_entry(&entry_path()?);
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    Ok(())
}

/// Use a stable installed executable, never a shell. Windows needs both sibling binaries.
fn executable() -> Result<PathBuf> {
    let current = std::env::current_exe()?;
    #[cfg(windows)]
    let path = current.with_file_name("rpool-gui.exe");
    #[cfg(not(windows))]
    let path = current;
    if !path.is_absolute() || !path.is_file() {
        bail!("RPool needs an installed executable to start at login");
    }
    let temp = std::env::temp_dir();
    let in_temp = temp.is_absolute()
        && (path.starts_with(&temp)
            || temp
                .canonicalize()
                .ok()
                .zip(path.canonicalize().ok())
                .is_some_and(|(temp, exe)| exe.starts_with(temp)));
    #[cfg(target_os = "macos")]
    let in_temp = in_temp
        || path
            .components()
            .any(|c| c.as_os_str() == "AppTranslocation");
    if in_temp {
        bail!("Move RPool to a permanent folder before enabling login mounting");
    }
    Ok(path)
}

/// Absolute registry command for Explorer; REG_SZ does not expand variables.
#[cfg(any(windows, test))]
fn windows_command(path: &std::ffi::OsStr) -> Result<String> {
    let text = path.to_str().context("Invalid Windows launcher path")?;
    let bytes = text.as_bytes();
    if !matches!(bytes, [a, b':', b'\\', ..] if a.is_ascii_alphabetic())
        || text.contains('"')
        || text.chars().any(char::is_control)
        || !text.to_ascii_lowercase().ends_with("\\rpool-gui.exe")
    {
        bail!("Login mounting requires rpool-gui.exe on a local Windows drive");
    }
    let command = format!("\"{text}\" {FLAG}");
    if command.encode_utf16().count() > 260 {
        bail!("Move RPool to a shorter path to use Windows login mounting");
    }
    Ok(command)
}

/// User LaunchAgent for graphical logins. launchd receives tokenized arguments.
#[cfg(any(target_os = "macos", test))]
fn launch_agent(path: &Path) -> Result<String> {
    let path = text_path(path)?;
    let xml = path
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- {MARKER} -->
<plist version="1.0"><dict>
  <key>Label</key><string>io.github.Kim-WooJong.RPool.LoginMount</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>RunAtLoad</key><true/>
  <key>ProgramArguments</key><array><string>{xml}</string><string>{FLAG}</string><string>gui</string></array>
</dict></plist>
"#
    ))
}

/// XDG reads the string escape layer before the Exec argument escape layer.
#[cfg(any(target_os = "linux", test))]
fn desktop_entry(path: &Path) -> Result<String> {
    let path = text_path(path)?;
    // Field codes inside a quoted argument are undefined by the desktop-entry spec.
    if path.contains('%') {
        bail!("Move RPool to a path without % to use desktop login mounting");
    }
    let mut arg = String::new();
    for ch in path.chars() {
        if matches!(ch, '"' | '$' | '`' | '\\') {
            arg.push('\\');
        }
        arg.push(ch);
    }
    let arg = arg.replace('\\', "\\\\");
    Ok(format!("[Desktop Entry]\nType=Application\nName=RPool\n{MARKER}\nExec=\"{arg}\" {FLAG} gui\nTerminal=false\n"))
}

/// XML and XDG text files require an absolute printable Unicode path.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn text_path(path: &Path) -> Result<&str> {
    path.to_str()
        .filter(|text| path.is_absolute() && !text.chars().any(char::is_control))
        .context("RPool needs an absolute Unicode path without control characters")
}

/// Next-login LaunchAgent, no launchctl bootstrap or bootout.
#[cfg(target_os = "macos")]
fn entry_path() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .context("Missing absolute HOME")?;
    Ok(home.join("Library/LaunchAgents/io.github.Kim-WooJong.RPool.LoginMount.plist"))
}

/// Next-login XDG entry for desktop environments which implement XDG autostart.
#[cfg(target_os = "linux")]
fn entry_path() -> Result<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".config"))
        })
        .context("Missing desktop configuration directory")?;
    Ok(config.join("autostart/io.github.Kim-WooJong.RPool.LoginMount.desktop"))
}

/// Return a marked regular file or refuse to replace/delete a foreign entry.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn has_entry(path: &Path) -> Result<bool> {
    use std::fs;
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    if !meta.is_file()
        || meta.len() > 65536
        || !fs::read_to_string(path)?
            .lines()
            .any(|line| line == MARKER || line == format!("<!-- {MARKER} -->"))
    {
        bail!("An unrelated file occupies the RPool login entry; it was not changed");
    }
    Ok(true)
}

/// Replace the application's own entry or create it without clobbering a new arrival.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn write_entry(path: &Path, content: &str) -> Result<()> {
    if has_entry(path)? {
        return super::write_atomic(path, content.as_bytes());
    }
    use std::io::Write;
    let parent = path.parent().context("Missing desktop entry directory")?;
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(content.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|err| err.error)?;
    Ok(())
}

/// Do not unload a live LaunchAgent or quit a desktop process just to remove its trigger.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn remove_entry(path: &Path) -> Result<()> {
    if has_entry(path)? {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_mount_windows_argv_quotes_the_executable() {
        let command = windows_command(std::ffi::OsStr::new(
            r"C:\Apps\한국어 & RPool\rpool-gui.exe",
        ))
        .unwrap();
        assert_eq!(
            command,
            r#""C:\Apps\한국어 & RPool\rpool-gui.exe" --login-auto-mount"#
        );
        assert!(windows_command(std::ffi::OsStr::new(r"\\host\share\rpool-gui.exe")).is_err());
        assert!(windows_command(std::ffi::OsStr::new(&format!(
            r"C:\{}\rpool-gui.exe",
            "a".repeat(255)
        )))
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn login_mount_escapes_paths_in_desktop_files() {
        let root = Path::new("/Users/한 글 & <RPool>/rpool");
        assert!(launch_agent(root)
            .unwrap()
            .contains("한 글 &amp; &lt;RPool&gt;"));
        assert!(desktop_entry(Path::new("/home/한 글/a$b/rpool"))
            .unwrap()
            .contains(r#"Exec="/home/한 글/a\\$b/rpool" --login-auto-mount gui"#));
        assert!(desktop_entry(Path::new("/home/%/rpool")).is_err());
    }

    #[test]
    fn login_mount_never_replaces_or_removes_an_unrelated_desktop_entry() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("entry");
        let content = format!("example\n{MARKER}\n");
        write_entry(&path, &content).unwrap();
        write_entry(&path, &content).unwrap();
        remove_entry(&path).unwrap();
        std::fs::write(&path, "unrelated").unwrap();
        assert!(write_entry(&path, &content).is_err());
        assert!(remove_entry(&path).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "unrelated");
    }
}
