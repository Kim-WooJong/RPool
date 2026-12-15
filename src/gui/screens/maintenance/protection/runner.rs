//! Bounded, non-blocking child-process queries for the protection center.
//!
//! Each query runs the current executable as a child on a worker thread. The
//! UI thread only polls a channel. The child gets a wall-clock limit and an
//! output ceiling; when either, or a cancel, trips, the whole process group is
//! stopped and the partial output is never interpreted. Output larger than the
//! ceiling is reported as too large instead of being shown partly.
#![cfg_attr(test, allow(dead_code, unused_imports, unused_variables))]

use super::request::Spec;
use super::text::clean;
use crate::gui::i18n::{tr, trf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Standard-error bytes kept for the failure message.
const STDERR_CAP: usize = 16 * 1024;

pub(super) const HINT_OTHER_POOL: &str =
    "This history file belongs to a different pool. Use this pool's own file.";
pub(super) const HINT_LOCKED: &str = "The history file is in use by another process. Try again shortly.";
pub(super) const HINT_DAMAGED_LOG: &str =
    "The history file is damaged or incomplete. Keep a copy, then check or replace it; nothing was appended.";
pub(super) const HINT_PERMISSIONS: &str =
    "The history file must be a regular owner-only file with a single link.";
pub(super) const HINT_NO_POOL: &str = "The saved pool was not found by the command.";

/// Why a query produced no result.
pub(super) enum Failure {
    /// The child could not be started.
    Start(String),
    /// The time limit, in seconds, was reached and the child was stopped.
    TimedOut(u64),
    Cancelled,
    /// The output passed this many bytes and the child was stopped.
    TooLarge(usize),
    /// The child ended with an error; the last stderr line, cleaned.
    Exited { code: Option<i32>, message: String },
    /// The output could not be trusted (see the report readers).
    Invalid(&'static str),
    Stopped,
}

impl Failure {
    pub(super) fn text(&self) -> String {
        match self {
            Self::Start(detail) => trf(
                "The command could not be started: {detail}",
                &[("detail", &clean(detail, 200))],
            ),
            Self::TimedOut(secs) => trf(
                "Stopped after the {minutes} min time limit. Narrow the scope and try again.",
                &[("minutes", &secs.div_ceil(60))],
            ),
            Self::Cancelled => tr("Cancelled.").to_string(),
            Self::TooLarge(cap) => trf(
                "The output exceeded {size} and was discarded. Narrow the scope and try again.",
                &[("size", &crate::presentation::format_bytes(*cap as u64))],
            ),
            Self::Exited { code, message } => {
                // Provider or parser messages may contain remote names, paths
                // and other sensitive values. Only display a recognized hint.
                let shown = tr(hint_for(message).unwrap_or("no message"));
                match code {
                    Some(code) => trf(
                        "The command failed (exit {code}): {message}",
                        &[("code", code), ("message", &shown)],
                    ),
                    None => trf("The command failed: {message}", &[("message", &shown)]),
                }
            }
            Self::Invalid(reason) => tr(*reason).to_string(),
            Self::Stopped => tr("The query worker stopped unexpectedly.").to_string(),
        }
    }
}

/// A plain-language hint for well-known command errors.
fn hint_for(message: &str) -> Option<&'static str> {
    let m = message.to_ascii_lowercase();
    if m.contains("belongs to another pool") {
        Some(HINT_OTHER_POOL)
    } else if m.contains("locked by another process") {
        Some(HINT_LOCKED)
    } else if m.contains("incomplete final line")
        || m.contains("invalid history record")
        || m.contains("unsupported history version")
        || m.contains("history exceeds")
        || m.contains("future-dated")
    {
        Some(HINT_DAMAGED_LOG)
    } else if m.contains("owner-only") || m.contains("regular, non-symlink") || m.contains("one filesystem link") {
        Some(HINT_PERMISSIONS)
    } else if m.contains("saved pool not found") {
        Some(HINT_NO_POOL)
    } else {
        None
    }
}

pub(super) struct Done<T> {
    pub finished_unix: u64,
    pub result: Result<T, Failure>,
}

/// A running query. Dropping it cancels the child.
pub(super) struct Job<T> {
    rx: Receiver<Done<T>>,
    cancel: Arc<AtomicBool>,
    started: Instant,
}

impl<T: Send + 'static> Job<T> {
    /// Starts the child and the report reader on a worker thread. The reader
    /// runs there too, so large reports never stall a frame.
    pub(super) fn spawn<F>(rclone: String, spec: Spec, parse: F) -> Self
    where
        F: FnOnce(&[u8]) -> Result<T, &'static str> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let result = run(&rclone, &spec, &flag)
                .and_then(|bytes| parse(&bytes).map_err(Failure::Invalid));
            let _ = tx.send(Done { finished_unix: crate::utils::now_unix(), result });
        });
        Self { rx, cancel, started: Instant::now() }
    }
}

impl<T> Job<T> {
    /// The result once, when finished; never blocks.
    pub(super) fn poll(&self) -> Option<Done<T>> {
        match self.rx.try_recv() {
            Ok(done) => Some(done),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Done {
                finished_unix: crate::utils::now_unix(),
                result: Err(Failure::Stopped),
            }),
        }
    }

    pub(super) fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// Test binaries are not the application: never start them as a child.
#[cfg(test)]
fn run(_rclone: &str, _spec: &Spec, _cancel: &AtomicBool) -> Result<Vec<u8>, Failure> {
    Err(Failure::Start("child processes do not run in tests".to_string()))
}

#[cfg(not(test))]
fn run(rclone: &str, spec: &Spec, cancel: &AtomicBool) -> Result<Vec<u8>, Failure> {
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe().map_err(|error| Failure::Start(error.to_string()))?;
    let mut command = Command::new(exe);
    command
        .arg(format!("--rclone={rclone}"))
        .args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().map_err(|error| Failure::Start(error.to_string()))?;
    let over = Arc::new(AtomicBool::new(false));
    let out_rx = drain(child.stdout.take(), spec.stdout_cap, Some(Arc::clone(&over)));
    let err_rx = drain(child.stderr.take(), STDERR_CAP, None);

    let started = Instant::now();
    let mut stopped: Option<Failure> = None;
    let mut terminated_at: Option<Instant> = None;
    let mut hard = false;
    let status = loop {
        if stopped.is_none() {
            if cancel.load(Ordering::SeqCst) {
                stopped = Some(Failure::Cancelled);
            } else if over.load(Ordering::SeqCst) {
                stopped = Some(Failure::TooLarge(spec.stdout_cap));
            } else if started.elapsed() >= spec.timeout {
                stopped = Some(Failure::TimedOut(spec.timeout.as_secs()));
            }
            if stopped.is_some() {
                stop_tree(&mut child, false);
                terminated_at = Some(Instant::now());
            }
        }
        if !hard && terminated_at.is_some_and(|at| at.elapsed() > Duration::from_secs(2)) {
            stop_tree(&mut child, true);
            hard = true;
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(_) => {
                stop_tree(&mut child, true);
                if stopped.is_none() {
                    stopped = Some(Failure::Stopped);
                }
                break None;
            }
        }
    };
    let stdout = out_rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    let stderr = err_rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    if stopped.is_none() && over.load(Ordering::SeqCst) {
        stopped = Some(Failure::TooLarge(spec.stdout_cap));
    }
    if let Some(failure) = stopped {
        return Err(failure);
    }
    match status {
        Some(status) if status.success() => Ok(stdout),
        Some(status) => Err(Failure::Exited { code: status.code(), message: last_line(&stderr) }),
        None => Err(Failure::Stopped),
    }
}

/// Reads a pipe on its own thread, keeping at most cap bytes. For the output
/// pipe (over is Some) passing the cap raises the flag and stops reading; for
/// the error pipe the rest is drained and dropped so the child never blocks.
fn drain<R: std::io::Read + Send + 'static>(
    source: Option<R>,
    cap: usize,
    over: Option<Arc<AtomicBool>>,
) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut data = Vec::new();
        if let Some(mut source) = source {
            let mut buffer = [0u8; 8192];
            loop {
                match source.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        let take = n.min(cap.saturating_sub(data.len()));
                        data.extend_from_slice(&buffer[..take]);
                        if take < n {
                            if let Some(flag) = &over {
                                flag.store(true, Ordering::SeqCst);
                                break;
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        let _ = tx.send(data);
    });
    rx
}

fn last_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| clean(line, 300))
        .unwrap_or_default()
}

/// Stop the owned query process group on Unix; use the owned child handle on
/// Windows. Never look up another process by a saved numeric PID.
#[cfg(not(test))]
fn stop_tree(child: &mut std::process::Child, hard: bool) {
    // On Windows use the owned process handle, never an unverified lookup
    // by a numeric PID which might have been recycled after exit.
    #[cfg(windows)]
    if !hard {
        let _ = child.kill();
        return;
    }
    #[cfg(unix)]
    {
        use std::process::Command;
        if !matches!(child.try_wait(), Ok(None)) { return; }
        let group = format!("-{}", child.id());
        let signal = if hard { "-KILL" } else { "-TERM" };
        if Command::new("/bin/kill")
            .args([signal, "--", &group])
            .status()
            .is_ok_and(|status| status.success())
            && !hard
        {
            return;
        }
    }
    let _ = child.kill();
}
