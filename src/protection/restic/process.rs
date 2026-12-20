//! Invoke one trusted native binary, never a shell or an intermediate RPool CLI.
//! Only a checked open file can supply stdin. Neither raw stream is logged.
use super::{checkpoint, Action, Problem, Request};
use crate::models::sensitive::SensitiveBytes;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

/// Version is checked in a separate invocation with no credential handle.
pub(super) fn version(
    req: &Request,
    work: &Path,
    cancel: &AtomicBool,
) -> Result<SensitiveBytes, Problem> {
    let mut cmd = command(&req.executable, work);
    cmd.args(["--json", "version"]).stdin(Stdio::null());
    collect(cmd, 16 * 1024, Duration::from_secs(15), cancel)
}

/// No inherited backend, password command, proxy, debug log or loader options.
/// Also used by the opt-in real-tool fixture to initialize its offline repository.
pub(super) fn command(exe: &Path, work: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear().current_dir(work);
    // Keep periodic JSON progress well below the output cap on long scans.
    cmd.env("RESTIC_PROGRESS_FPS", "0.1");
    for key in [
        "TMPDIR",
        "TEMP",
        "TMP",
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
    ] {
        cmd.env(key, work);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        for key in ["SystemRoot", "WINDIR", "SystemDrive"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// Force a local backend, never inherited credentials or a URL.
fn base(repository: &Path) -> Vec<OsString> {
    let mut local = OsString::from("local:");
    local.push(repository);
    vec!["--json".into(), "--no-cache".into(), "--repo".into(), local]
}

/// Only inspection can reach this argv builder. A real backup or restore
/// requires a separate, explicitly gated path below.
fn arguments(repository: &Path, action: &Action) -> Result<Vec<OsString>, Problem> {
    let mut args = base(repository);
    match action {
        Action::Snapshots => args.extend(["--no-lock".into(), "snapshots".into()]),
        Action::Check { read_data } => {
            args.extend(["--no-lock".into(), "check".into()]);
            if *read_data {
                args.push("--read-data".into());
            }
        }
        Action::Preview { source } => {
            args.extend(["backup", "--dry-run", "--one-file-system", "--"].map(OsString::from));
            args.push(source.as_os_str().to_owned());
        }
        _ => return Err(Problem::Consent),
    }
    Ok(args)
}

/// Credentials are supplied as non-terminal password stdin (not backup data).
pub(super) fn observe(
    req: &Request,
    action: &Action,
    password: File,
    work: &Path,
    cancel: &AtomicBool,
) -> Result<SensitiveBytes, Problem> {
    let mut cmd = command(&req.executable, work);
    cmd.args(arguments(&req.repository, action)?)
        .stdin(Stdio::from(password));
    let seconds = match action {
        Action::Snapshots => 180,
        Action::Check { read_data: false } => 900,
        Action::Check { read_data: true } | Action::Preview { .. } => 7200,
        _ => return Err(Problem::Consent),
    };
    collect(cmd, 16 * 1024 * 1024, Duration::from_secs(seconds), cancel)
}

/// Only code holding a verified selection issues these internal steps.
#[derive(Clone, Copy)]
pub(super) enum Step<'a> {
    /// Capture a previously approved source with the normal append lock.
    Save(&'a Path, Option<DispatchWindow>),
    /// Query the exact saved path and full ID.
    Details(&'a str),
    /// Enumerate the entire snapshot before accepting or restoring it.
    Nodes(&'a str),
    /// Restore under a newly created private staging directory.
    Restore(&'a str, &'a Path),
}

/// A durable scoped intent can only start the backup inside this exact
/// interval. It is not renewed by reaching the next daily window.
#[derive(Clone, Copy)]
pub(super) struct DispatchWindow {
    pub sampled: u64,
    pub exclusive_end: u64,
}

impl DispatchWindow {
    pub fn allows(self, now: u64) -> bool {
        (self.sampled..self.exclusive_end).contains(&now)
    }
}

/// Save uses the preview arguments minus dry-run. A normal read lock protects
/// a real restore. No passthrough flags or unlock/repair/overwrite fallback.
pub(super) fn operation(
    req: &Request,
    step: Step<'_>,
    password: File,
    work: &Path,
    cancel: &AtomicBool,
) -> Result<SensitiveBytes, Problem> {
    if !super::LOCAL_WRITES {
        return Err(Problem::Disabled);
    }
    let mut cmd = command(&req.executable, work);
    cmd.args(base(&req.repository)).stdin(Stdio::from(password));
    match step {
        Step::Save(source, _) => {
            cmd.args(["backup", "--one-file-system", "--"]).arg(source);
        }
        Step::Details(id) | Step::Nodes(id) | Step::Restore(id, _) => {
            if !super::report::object_id(id) {
                return Err(Problem::Consent);
            }
            match step {
                Step::Details(_) => {
                    cmd.args(["--no-lock", "snapshots", id]);
                }
                Step::Nodes(_) => {
                    cmd.args(["--no-lock", "ls", id]);
                }
                Step::Restore(_, to) => {
                    cmd.args([
                        "restore",
                        id,
                        "--verify",
                        "--overwrite",
                        "never",
                        "--target",
                    ])
                    .arg(to);
                }
                _ => return Err(Problem::Consent),
            }
        }
    }
    // Check *after* journal fsync and Session::stable (including re-hashing
    // the executable). A late refusal after intent stays unresolved.
    if let Step::Save(_, Some(window)) = step {
        if !window.allows(crate::utils::now_unix()) {
            return Err(Problem::Unconfirmed);
        }
    }
    collect(cmd, 32 * 1024 * 1024, Duration::from_secs(7200), cancel)
}

/// Reap the owned process on cancellation, timeout, output overflow or panic.
/// These fixed commands use only the built-in local backend, never a helper.
struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(Some(_))) {
            return;
        }
        #[cfg(unix)]
        if matches!(self.0.try_wait(), Ok(None)) {
            // SAFETY: this guard alone owns and reaps this live child. A child
            // that exits here stays unreaped and its PID cannot be reassigned.
            let sent = unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGINT) } == 0;
            let grace = Instant::now();
            while sent && grace.elapsed() < Duration::from_secs(20) {
                if matches!(self.0.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(40));
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One bounded read. A disconnect or read error is not an empty output.
type Stream = Receiver<Result<SensitiveBytes, Problem>>;

/// Bound retained bytes, but continue draining an oversized stream so an
/// active writer is not abruptly killed by a pipe closure.
fn drain(mut input: impl Read + Send + 'static, max: usize) -> Result<Stream, Problem> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .spawn(move || {
            let mut data = SensitiveBytes(Vec::new());
            let result = match input.by_ref().take(max as u64 + 1).read_to_end(&mut data.0) {
                Err(_) => Err(Problem::Output),
                Ok(n) if n > max => {
                    let _ = std::io::copy(&mut input, &mut std::io::sink());
                    Err(Problem::Limit)
                }
                Ok(_) => Ok(data),
            };
            let _ = tx.send(result);
        })
        .map_err(|_| Problem::Failed)?;
    Ok(rx)
}

/// Keep waiting for EOF, not just process exit; never parse partial bytes.
fn receive(pipe: &Stream, slot: &mut Option<SensitiveBytes>) -> Result<(), Problem> {
    if slot.is_none() {
        match pipe.try_recv() {
            Ok(result) => *slot = Some(result?),
            Err(TryRecvError::Empty) => (),
            Err(TryRecvError::Disconnected) => return Err(Problem::Output),
        }
    }
    Ok(())
}

/// An exit code of three is partial even when a valid-looking ID was printed.
fn exit_problem(code: Option<i32>) -> Problem {
    match code {
        Some(3) => Problem::Incomplete,
        Some(10) => Problem::Path,
        Some(11) => Problem::Busy,
        Some(12) => Problem::Password,
        Some(130) => Problem::Cancelled,
        _ => Problem::Failed,
    }
}

/// A zero exit with warnings is not unambiguous evidence. Fail closed on
/// stderr, even for partial snapshot listings returned with exit code zero.
fn collect(
    mut cmd: Command,
    cap: usize,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<SensitiveBytes, Problem> {
    checkpoint(cancel)?;
    let started = Instant::now();
    let mut child = Guard(
        cmd.stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| Problem::Binary)?,
    );
    let stdout = drain(child.0.stdout.take().ok_or(Problem::Failed)?, cap)?;
    let stderr = drain(child.0.stderr.take().ok_or(Problem::Failed)?, 64 * 1024)?;
    let (mut out, mut err, mut exited) = (None, None, None);
    loop {
        checkpoint(cancel)?;
        if started.elapsed() >= timeout {
            return Err(Problem::Timeout);
        }
        receive(&stdout, &mut out)?;
        receive(&stderr, &mut err)?;
        if exited.is_none() {
            if let Some(status) = child.0.try_wait().map_err(|_| Problem::Failed)? {
                if !status.success() {
                    return Err(exit_problem(status.code()));
                }
                exited = Some(Instant::now());
            }
        }
        if let Some(end) = exited {
            if let (Some(_), Some(messages)) = (&out, &err) {
                if messages.0.iter().any(|b| !b.is_ascii_whitespace()) {
                    return Err(Problem::Output);
                }
                return out.ok_or(Problem::Output);
            }
            if end.elapsed() > Duration::from_secs(2) {
                return Err(Problem::Output);
            }
        }
        thread::sleep(Duration::from_millis(40));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_is_not_an_unlocked_real_backup() {
        let args = arguments(
            Path::new("/repo"),
            &Action::Preview {
                source: "/a b".into(),
            },
        )
        .unwrap();
        assert_eq!(
            args,
            [
                "--json",
                "--no-cache",
                "--repo",
                "local:/repo",
                "backup",
                "--dry-run",
                "--one-file-system",
                "--",
                "/a b"
            ]
            .map(OsString::from)
        );
        assert_eq!(exit_problem(Some(3)), Problem::Incomplete);
    }
}
