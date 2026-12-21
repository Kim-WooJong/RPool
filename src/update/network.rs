//! Fixed public-release transport for the auto-updater.
//!
//! The only network client is the operating system's own curl, started by
//! absolute path without a shell: no PATH lookup, no curl config file, an empty
//! environment (no proxy variables, tokens, CA overrides or cookies), no stdin,
//! no stderr and no private inputs. Only three fixed GitHub URLs are built, from
//! a canonical tag and a whitelisted target. Authenticity of what is downloaded
//! is decided by the caller (proof and checksum); this module only bounds it.
//!
//! Nothing here logs. Errors are fixed strings that never contain a URL, a
//! response body, a local path or curl's own diagnostics.

use anyhow::{anyhow, bail, ensure, Result};
use serde::Deserialize;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const LATEST_URL: &str = "https://api.github.com/repos/Kim-WooJong/RPool/releases/latest";
const DOWNLOAD_BASE: &str = "https://github.com/Kim-WooJong/RPool/releases/download";
const TARGETS: [&str; 4] = [
    "windows-x86_64",
    "linux-x86_64",
    "macos-arm64",
    "macos-x86_64",
];

const LATEST_LIMIT: u64 = 1024 * 1024;
const PROOF_LIMIT: u64 = 2048;
const PAYLOAD_MAX: u64 = 268_435_456;

const SMALL_MAX_TIME: u64 = 30;
const PAYLOAD_MAX_TIME_CAP: u64 = 3600;
/// Grace between curl's own --max-time and the independent watchdog kill.
const WATCHDOG_GRACE: Duration = Duration::from_secs(15);
/// How long curl may linger after closing stdout before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(5);

/// Latest published, non-draft, non-prerelease tag as a canonical "vX.Y.Z".
pub(super) fn latest() -> Result<String> {
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        draft: bool,
        prerelease: bool,
    }
    let mut body = Vec::new();
    fetch(
        &Request {
            url: LATEST_URL.to_owned(),
            limit: LATEST_LIMIT,
            max_time: SMALL_MAX_TIME,
            api: true,
        },
        |chunk| {
            body.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    let release: Release = serde_json::from_slice(&body)
        .map_err(|_| anyhow!("update service returned an invalid response"))?;
    ensure!(
        !release.draft && !release.prerelease && canonical_tag(&release.tag_name),
        "update service returned an unusable release"
    );
    Ok(release.tag_name)
}

/// Raw proof bytes (at most 2048) for one tag and target.
pub(super) fn proof(tag: &str, target: &str) -> Result<Vec<u8>> {
    let url = asset_url(tag, target, "proof")?;
    let mut body = Vec::new();
    fetch(
        &Request {
            url,
            limit: PROOF_LIMIT,
            max_time: SMALL_MAX_TIME,
            api: false,
        },
        |chunk| {
            body.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    ensure!(!body.is_empty(), "update download was empty");
    Ok(body)
}

/// Streams the payload into out; succeeds only if exactly size bytes arrived.
/// On error out may hold a partial prefix; the caller must discard it.
pub(super) fn payload(tag: &str, target: &str, size: u64, out: &mut std::fs::File) -> Result<()> {
    ensure!(
        (1..=PAYLOAD_MAX).contains(&size),
        "update size is out of range"
    );
    let url = asset_url(tag, target, "bin")?;
    // Roughly 64 KiB/s overall plus a fixed allowance, capped.
    let max_time = (60 + size / 65_536).min(PAYLOAD_MAX_TIME_CAP);
    let mut written = 0u64;
    let total = fetch(
        &Request {
            url,
            limit: size,
            max_time,
            api: false,
        },
        |chunk| {
            out.write_all(chunk)?;
            written += chunk.len() as u64;
            Ok(())
        },
    )?;
    ensure!(
        total == size && written == size,
        "update download has the wrong size"
    );
    out.flush()
        .map_err(|_| anyhow!("update download could not be stored"))?;
    Ok(())
}

// ---------------------------------------------------------------- validation

/// "v" + three decimal u32 parts, no sign, no leading zeros, nothing else.
fn canonical_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    if tag.len() > 40 {
        return false;
    }
    let parts: Vec<&str> = rest.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && (*p == "0" || !p.starts_with('0'))
                && p.parse::<u32>().is_ok()
        })
}

fn asset_url(tag: &str, target: &str, ext: &str) -> Result<String> {
    ensure!(canonical_tag(tag), "invalid update version");
    ensure!(TARGETS.contains(&target), "unsupported update target");
    ensure!(ext == "proof" || ext == "bin", "invalid update asset");
    Ok(format!(
        "{DOWNLOAD_BASE}/{tag}/rpool-update-v1-{tag}-{target}.{ext}"
    ))
}

// ------------------------------------------------------------------ transport

struct Request {
    url: String,
    /// Maximum body bytes; enforced by curl and again on the pipe.
    limit: u64,
    /// curl --max-time, seconds.
    max_time: u64,
    api: bool,
}

/// Runs one GET. Feeds body chunks to sink and returns the body length. The
/// child is always killed and reaped on every exit path, including panics.
fn fetch(req: &Request, mut sink: impl FnMut(&[u8]) -> io::Result<()>) -> Result<u64> {
    // Never silently bypass an operator's proxy or inherit its credentials.
    ensure!(
        !["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"]
            .iter().any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty())),
        "automatic update requires a direct HTTPS environment"
    );
    let (curl, workdir) = trusted_curl()?;
    let mut cmd = Command::new(curl);
    // "-q" disables curl's config file and must be the first argument.
    cmd.arg("-q")
        .args(["--silent", "--fail", "--location"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args(["--tlsv1.2", "--max-redirs", "5"])
        .args(["--connect-timeout", "15"])
        .args(["--speed-limit", "4096", "--speed-time", "30"])
        .args(["--user-agent", "RPool-updater"])
        .arg("--max-time")
        .arg(req.max_time.to_string())
        .arg("--max-filesize")
        .arg(req.limit.to_string());
    if req.api {
        cmd.args(["--header", "Accept: application/vnd.github+json"])
            .args(["--header", "X-GitHub-Api-Version: 2022-11-28"]);
    }
    cmd.args(["--output", "-", "--url"]).arg(&req.url);
    cmd.env_clear()
        .current_dir(&workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    apply_platform(&mut cmd, &workdir);

    let mut child = cmd
        .spawn()
        .map_err(|_| anyhow!("update client could not be started"))?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        bail!("update client could not be started");
    };
    let hard = Duration::from_secs(req.max_time) + WATCHDOG_GRACE;
    let mut job = Job::start(child, hard)?;

    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    let failure: Option<&'static str> = loop {
        match stdout.read(&mut buf) {
            Ok(0) => break None,
            Ok(n) => {
                total += n as u64;
                if total > req.limit {
                    break Some("update download is too large");
                }
                if sink(&buf[..n]).is_err() {
                    break Some("update download could not be stored");
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break Some("update download was interrupted"),
        }
    };
    drop(stdout);
    if let Some(msg) = failure {
        job.abort();
        bail!("{msg}");
    }
    let status = job.finish();
    if status.is_some_and(|s| s.success()) {
        return Ok(total);
    }
    if job.expired() {
        bail!("update request timed out");
    }
    match status.and_then(|s| s.code()) {
        Some(code) => bail!("update request failed (client status {code})"),
        None => bail!("update request failed"),
    }
}

/// Owns the curl child plus an independent watchdog thread. The watchdog does
/// not depend on the caller: it kills and reaps curl at the hard deadline even
/// if the thread reading stdout is blocked or gone.
struct Job {
    child: Arc<Mutex<Child>>,
    stop: Option<Sender<()>>,
    expired: Arc<AtomicBool>,
    watchdog: Option<JoinHandle<()>>,
}

fn lock(child: &Mutex<Child>) -> MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(|e| e.into_inner())
}

impl Job {
    fn start(child: Child, hard: Duration) -> Result<Job> {
        let child = Arc::new(Mutex::new(child));
        let expired = Arc::new(AtomicBool::new(false));
        let (stop, rx) = mpsc::channel::<()>();
        let (shared, flag) = (Arc::clone(&child), Arc::clone(&expired));
        let spawned = std::thread::Builder::new()
            .name("rpool-update-watchdog".into())
            .spawn(move || {
                if let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(hard) {
                    flag.store(true, Ordering::SeqCst);
                    let mut guard = lock(&shared);
                    let _ = guard.kill();
                    let _ = guard.wait();
                }
            });
        match spawned {
            Ok(handle) => Ok(Job {
                child,
                stop: Some(stop),
                expired,
                watchdog: Some(handle),
            }),
            Err(_) => {
                let mut guard = lock(&child);
                let _ = guard.kill();
                let _ = guard.wait();
                bail!("update client could not be supervised")
            }
        }
    }

    fn expired(&self) -> bool {
        self.expired.load(Ordering::SeqCst)
    }

    /// Waits for curl to exit after stdout closed; kills it if it lingers.
    fn finish(&mut self) -> Option<ExitStatus> {
        let until = Instant::now() + EXIT_GRACE;
        loop {
            match lock(&self.child).try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {}
                Err(_) => return None,
            }
            if Instant::now() >= until {
                let mut guard = lock(&self.child);
                let _ = guard.kill();
                return guard.wait().ok();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn abort(&mut self) {
        let mut guard = lock(&self.child);
        let _ = guard.kill();
        let _ = guard.wait();
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // Closing the channel releases the watchdog; then make sure curl is gone.
        self.stop.take();
        self.abort();
        if let Some(handle) = self.watchdog.take() {
            let _ = handle.join();
        }
    }
}

// ------------------------------------------------------------ trusted curl

/// Returns the absolute curl path and a neutral working directory.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn trusted_curl() -> Result<(PathBuf, PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let curl = PathBuf::from("/usr/bin/curl");
    let meta = std::fs::metadata(&curl).map_err(|_| anyhow!("system update client is missing"))?;
    ensure!(
        meta.is_file() && meta.uid() == 0 && meta.mode() & 0o022 == 0,
        "system update client is not trusted"
    );
    Ok((curl, PathBuf::from("/")))
}

#[cfg(windows)]
fn trusted_curl() -> Result<(PathBuf, PathBuf)> {
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    // Do not derive this location from PATH, SystemRoot, windir or the registry.
    let mut buf = [0u16; 260];
    // SAFETY: the writable buffer is sized in UTF-16 code units as passed.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    ensure!(
        (1..buf.len()).contains(&n),
        "system update client is missing"
    );
    let system = PathBuf::from(
        String::from_utf16(&buf[..n]).map_err(|_| anyhow!("system update client is missing"))?,
    );
    ensure!(system.is_absolute(), "system update client is missing");
    let curl = system.join("curl.exe");
    let meta = std::fs::metadata(&curl).map_err(|_| anyhow!("system update client is missing"))?;
    ensure!(meta.is_file(), "system update client is not trusted");
    Ok((curl, system))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn trusted_curl() -> Result<(PathBuf, PathBuf)> {
    bail!("automatic update is unsupported on this platform")
}

/// Windows loads networking DLLs relative to SystemRoot; derive it from the
/// system directory rather than from the caller's environment.
#[cfg(windows)]
fn apply_platform(cmd: &mut Command, system: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    if let Some(root) = system.parent() {
        cmd.env("SystemRoot", root).env("windir", root);
    }
}

#[cfg(not(windows))]
fn apply_platform(cmd: &mut Command, _workdir: &std::path::Path) {
    cmd.env("LC_ALL", "C");
}
