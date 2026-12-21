//! A mount's rclone that outlived its RPool (crash, SIGKILL): the next mount
//! of the same workspace stops it cleanly instead of refusing to start.
//!
//! Only a process proven to be this workspace's orphan is touched: its
//! command line is an rclone mount naming this workspace's VFS cache
//! (`--cache-dir`) and the recorded target, and its parent is now PID 1.
//! A renamed owner, an unknown parent or a subreaper is not proof. It gets
//! SIGTERM, on which rclone flushes what it can, unmounts and exits; its
//! unsent saves stay in the VFS cache for the cache recovery of the next
//! start. The orphan counts as stopped only once it has exited and (macOS)
//! the OS no longer lists the mount; otherwise the lease keeps refusing.
use super::*;

/// How long the orphan gets to unmount and exit after SIGTERM.
const STOP_WAIT: Duration = Duration::from_secs(30);

/// `(parent pid, command line)` of a running `pid`, `None` when gone or unknown.
#[cfg(unix)]
fn ps(pid: u32) -> Option<(u32, String)> {
    let output = Command::new("ps")
        .args(["-ww", "-p", &pid.to_string(), "-o", "ppid=,command="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() { return None; }
    let text = std::str::from_utf8(&output.stdout).ok()?.trim();
    let (ppid, command) = text.split_once(char::is_whitespace)?;
    if command.trim().is_empty() || command.trim().chars().any(char::is_control) {
        return None;
    }
    Some((ppid.trim().parse().ok()?, command.trim().to_owned()))
}

/// True when `command` is an rclone mount of the workspace whose VFS cache is `cache`.
pub(super) fn is_workspace_mount(command: &str, cache: &Path) -> bool {
    let Some(cache) = cache.to_str() else {
        return false;
    };
    let mount = command.contains(" nfsmount :webdav: ") || command.contains(" mount :webdav: ");
    // The whole argument: `/w/ws1/vfs-cache` must not match `/w/ws1/vfs-cache2`.
    let option = format!("--cache-dir {cache}");
    mount && (command.contains(&format!("{option} ")) || command.ends_with(&option))
}

/// Only a successful observation of an unrelated command can establish PID
/// reuse. If process evidence is missing, keep the lease and require proof.
#[cfg(unix)]
pub(super) fn runs_workspace_mount(pid: u32, cache: &Path) -> bool {
    ps(pid).is_none_or(|(_, command)| is_workspace_mount(&command, cache))
}

/// The actual adapter starts rclone directly with the mount and its target
/// first. Never identify a live parent by searching its display name.
#[cfg(unix)]
fn orphan_candidate(parent: u32, command: &str, cache: &Path, target: &Path) -> bool {
    if parent != 1 || !is_workspace_mount(command, cache) {
        return false;
    }
    let (Some(target), Some(cache)) = (target.to_str(), cache.to_str()) else {
        return false;
    };
    let verb = if cfg!(target_os = "macos") { "nfsmount" } else { "mount" };
    let prefix = format!(" {verb} :webdav: {target} --vfs-cache-mode ");
    let Some((exe, options)) = command.split_once(&prefix) else { return false };
    Path::new(exe).file_name().is_some_and(|name| name == "rclone")
        && options.contains(&format!(" --cache-dir {cache} --rc --rc-addr "))
}

/// Stops `pid` if it is this workspace's orphaned rclone mount (see the
/// module docs). `Ok(true)`: it was, and it is gone (and unmounted);
/// `Ok(false)`: not provably ours or still running, leave the lease as is.
#[cfg(unix)]
pub(super) fn stop_orphan(pid: u32, cache: &Path, target: &Path) -> Result<bool> {
    if pid <= 1 || pid == std::process::id() { return Ok(false); }
    let Some((parent, command)) = ps(pid) else {
        return Ok(false);
    };
    if !orphan_candidate(parent, &command, cache, target) {
        return Ok(false);
    }
    let still_ours = || ps(pid).is_some_and(|(ppid, current)| ppid == 1 && current == command);
    eprintln!(
        "Stopping rclone PID {pid} left running by a previous mount of this workspace that ended abruptly; its unsent saves stay in the VFS cache"
    );
    // macOS: a plain unmount first lets the kernel flush its pending writes
    // into the still-running rclone (its VFS cache keeps them); rclone then
    // exits by itself. SIGTERM makes rclone force-unmount, which drops them.
    #[cfg(target_os = "macos")]
    if lease::macos_mount_attached(target)? {
        if !still_ours() { return Ok(false); }
        let _ = super::release::run_bounded("/sbin/umount", &[], target);
        let deadline = Instant::now() + Duration::from_secs(5);
        while process_alive(pid)? && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(200));
        }
    }
    if process_alive(pid)? {
        if !still_ours() { return Ok(false); }
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let deadline = Instant::now() + STOP_WAIT;
    while process_alive(pid)? {
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(200));
    }
    // The server is gone now: a volume it left would hang every app.
    #[cfg(target_os = "macos")]
    if !super::release::release_dead_mount(target)? {
        return Ok(false);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = target;
    Ok(true)
}

#[cfg(all(unix, test))]
mod owner_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_workspaces_rclone_mount_matches() {
        let cache = Path::new("/w/ws1/vfs-cache");
        assert!(is_workspace_mount(
            "rclone nfsmount :webdav: /m --vfs-cache-mode full --cache-dir /w/ws1/vfs-cache --rc",
            cache
        ));
        assert!(is_workspace_mount(
            "/usr/bin/rclone mount :webdav: /m --cache-dir /w/ws1/vfs-cache",
            cache
        ));
        // Another workspace, a prefix of the path, or not a mount.
        assert!(!is_workspace_mount(
            "rclone nfsmount :webdav: /m --cache-dir /w/ws2/vfs-cache",
            cache
        ));
        assert!(!is_workspace_mount(
            "rclone nfsmount :webdav: /m --cache-dir /w/ws1/vfs-cache2 --rc",
            cache
        ));
        assert!(!is_workspace_mount(
            "rclone rcd --cache-dir /w/ws1/vfs-cache",
            cache
        ));
        assert!(!is_workspace_mount("vim /w/ws1/vfs-cache", cache));
    }

    /// A live process that is not an rclone mount of this workspace is left alone.
    #[cfg(unix)]
    #[test]
    fn a_foreign_live_process_is_never_signalled() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let stopped =
            stop_orphan(child.id(), Path::new("/w/ws1/vfs-cache"), Path::new("/m")).unwrap();
        assert!(!stopped);
        assert!(child.try_wait().unwrap().is_none(), "still running");
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
