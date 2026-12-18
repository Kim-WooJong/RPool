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

/// Only this allowlist can issue restic repository commands. The preview uses
/// restic's own dry backend; never substitute --no-lock for --dry-run.
fn arguments(repository: &Path, action: &Action) -> Vec<OsString> {
    let mut local = OsString::from("local:");
    local.push(repository);
    let mut args = vec!["--json".into(), "--no-cache".into(), "--repo".into(), local];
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
    }
    args
}

/// Credentials are supplied as non-terminal password stdin (not backup data).
pub(super) fn observe(
    req: &Request,
    password: File,
    work: &Path,
    cancel: &AtomicBool,
) -> Result<SensitiveBytes, Problem> {
    let mut cmd = command(&req.executable, work);
    cmd.args(arguments(&req.repository, &req.action))
        .stdin(Stdio::from(password));
    let seconds = match req.action {
        Action::Snapshots => 180,
        Action::Check { read_data: false } => 900,
        Action::Check { read_data: true } | Action::Preview { .. } => 7200,
    };
    collect(cmd, 16 * 1024 * 1024, Duration::from_secs(seconds), cancel)
}

/// Reap the owned process on cancellation, timeout, output overflow or panic.
/// These fixed commands use only the built-in local backend, never a helper.
struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// One bounded read. A disconnect or read error is not an empty output.
type Stream = Receiver<Result<SensitiveBytes, Problem>>;

/// Drain both pipes concurrently. Overflow closes the pipe and signals the owner.
fn drain(mut input: impl Read + Send + 'static, max: usize) -> Result<Stream, Problem> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .spawn(move || {
            let mut data = SensitiveBytes(Vec::new());
            let result = match input.by_ref().take(max as u64 + 1).read_to_end(&mut data.0) {
                Err(_) => Err(Problem::Output),
                Ok(n) if n > max => Err(Problem::Limit),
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
        );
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
