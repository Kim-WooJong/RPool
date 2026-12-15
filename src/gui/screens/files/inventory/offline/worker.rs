//! One explicit request at a time. No shell, console/history, clipboard, external
//! opener, installation helper, network retry or parsing of human output.
use super::source::{digest, Selection};
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

/// Only picker-provided OS paths are passed to the CLI, never displayed strings.
#[derive(Debug, Default, Clone)]
pub(super) struct Locations {
    pub workspace: Option<PathBuf>,
    pub store: Option<PathBuf>,
}

/// A successful, source-matched plan. The only authority for a subsequent ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Plan {
    pub snapshot: String,
    pub count: usize,
    pub logical: u64,
    pub missing: u64,
    pub network: u64,
    pub budget: u64,
    pub shortfall: u64,
    pub ready: bool,
    pub verified: bool,
}

/// No default path or version. Browse and prepare are separate consents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Workspace, Existing, New, Status, Prepare { network: bool }, Verify, Browse,
}

/// The worker sends neither filesystem diagnostics nor raw child output to egui.
#[derive(Debug)]
pub(super) enum Reply {
    Picked(Option<PathBuf>),
    Checked(Plan),
    Closed,
}

/// The status JSON must include the namespace digest, not just a pool label.
#[derive(Deserialize)]
struct Status {
    snapshot: String,
    scope: String,
    selection: String,
    published: bool,
    ready: bool,
    files: Vec<Row>,
    folders: BTreeMap<String, String>,
    logical_bytes: u64,
    missing_unique_bytes: u64,
    network_payload_bytes: u64,
    additional_disk_budget: u64,
    shortfall_bytes: u64,
}

/// A file in a recursive selection, not a prefix match or a version label.
#[derive(Deserialize)]
struct Row {
    path: String,
    revision: String,
    size: u64,
    missing_bytes: u64,
    uncached_bytes: u64,
}

/// Prepare does not return the status schema.
#[derive(Deserialize)]
struct Prepared { snapshot: String, ready: bool, files: usize, network_payload_bytes: u64 }

/// Verify only succeeds for the complete original snapshot.
#[derive(Deserialize)]
struct Verified { snapshot: String, verified: bool, verified_files: usize }

/// Only accept real absolute paths without controls or directional overrides.
fn checked(path: &Path) -> Result<()> {
    let s = path.to_str().context("invalid path encoding")?;
    ensure!(path.is_absolute() && path.file_name().is_some()
        && !s.starts_with("//") && !s.starts_with("\\\\")
        && !s.split(['/', '\\']).any(|p| matches!(p, "." | ".."))
        && !s.chars().any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')),
        "unsafe local path");
    Ok(())
}

/// No chooser every frame and no synchronous system dialog on the GUI thread.
fn pick(action: Action) -> Result<Reply> {
    let Some(mut path) = rfd::FileDialog::new().pick_folder() else { return Ok(Reply::Picked(None)) };
    checked(&path)?;
    if action == Action::New {
        // The button explicitly names this child before the parent is picked.
        path.push("RPool-Offline");
        ensure!(matches!(std::fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound), "store exists");
    }
    Ok(Reply::Picked(Some(path)))
}

/// No rclone parameter at all for local-only operations. No shell expansion.
fn command(verb: &str, store: &Path, network: Option<&str>) -> Result<Command> {
    checked(store)?;
    let mut cmd = Command::new(std::env::current_exe()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    if let Some(rclone) = network {
        ensure!(!rclone.trim().is_empty(), "no configured reader");
        cmd.arg(format!("--rclone={rclone}"));
    }
    cmd.args(["offline", verb, "--store"]).arg(store)
        .stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::null());
    Ok(cmd)
}

/// Bound the response, require successful exit + one entire JSON object, and
/// always reap the child. A test harness is never launched as a CLI.
fn report<T: DeserializeOwned>(mut cmd: Command, valid: &AtomicBool) -> Result<T> {
    const MAX: u64 = 64 << 20;
    ensure!(!cfg!(test) && valid.load(Ordering::Acquire), "expired request");
    let mut child = cmd.stdout(Stdio::piped()).spawn()?;
    let mut bytes = Vec::new();
    let read = child.stdout.take().context("missing pipe")
        .and_then(|out| Ok(out.take(MAX + 1).read_to_end(&mut bytes)?));
    if read.is_err() || bytes.len() as u64 > MAX {
        // The pipe is already closed. Reap our direct child only.
        let _ = child.kill();
        let _ = child.wait();
        anyhow::bail!("invalid report");
    }
    ensure!(child.wait()?.success(), "operation failed");
    Ok(serde_json::from_slice(&bytes)?)
}

/// Do not infer a pin from stored byte counts, an old receipt, or a warm cache.
fn status(target: &Selection, workspace: &Path, store: &Path, valid: &AtomicBool) -> Result<Plan> {
    let proof = target.proof.as_ref().context("unknown source")?;
    proof.guard()?;
    checked(workspace)?;
    let mut cmd = command("status", store, None)?;
    cmd.arg("--workspace").arg(workspace).arg(format!("--path={}", target.path));
    let s: Status = report(cmd, valid)?;
    ensure!(digest(&s.snapshot) && s.selection == target.path && s.scope == proof.scope
        && s.files.len() == proof.files.len() && s.folders == proof.folders, "source changed");
    let mut seen = BTreeSet::new();
    let (mut total, mut missing, mut network) = (0u64, 0u64, 0u64);
    for row in &s.files {
        ensure!(seen.insert(&row.path) && proof.files.get(&row.path)
            .is_some_and(|(id, size)| *id == row.revision && *size == row.size)
            && row.uncached_bytes <= row.missing_bytes && row.missing_bytes <= row.size, "revision mismatch");
        total = total.checked_add(row.size).context("overflow")?;
        missing = missing.checked_add(row.missing_bytes).context("overflow")?;
        network = network.checked_add(row.uncached_bytes).context("overflow")?;
    }
    ensure!(total == s.logical_bytes && s.missing_unique_bytes <= missing
        && (s.missing_unique_bytes == 0) == (missing == 0)
        && s.network_payload_bytes <= network && (s.network_payload_bytes == 0) == (network == 0)
        && s.network_payload_bytes <= s.missing_unique_bytes
        && s.ready == (s.published && missing == 0), "inconsistent report");
    Ok(Plan { snapshot: s.snapshot, count: s.files.len(), logical: total,
        missing: s.missing_unique_bytes, network: s.network_payload_bytes,
        budget: s.additional_disk_budget, shortfall: s.shortfall_bytes,
        ready: s.ready, verified: false })
}

/// Each operation uses the exact captured paths and generation for which the
/// button was pressed. A late read cannot advance to an unapproved transfer.
pub(super) fn run(
    action: Action, target: &Selection, locations: Locations, plan: Option<Plan>,
    valid: &AtomicBool, deadline: std::time::Instant,
) -> Result<Reply> {
    ensure!(!cfg!(test) && valid.load(Ordering::Acquire) && std::time::Instant::now() < deadline, "expired request");
    if matches!(action, Action::Workspace | Action::Existing | Action::New) { return pick(action); }
    let store = locations.store.as_deref().context("select store")?;
    if action == Action::Status {
        let workspace = locations.workspace.as_deref().context("select workspace")?;
        return status(target, workspace, store, valid).map(Reply::Checked);
    }
    let mut plan = plan.context("no reviewed plan")?;
    ensure!(digest(&plan.snapshot), "invalid snapshot");
    match action {
        Action::Prepare { network } => {
            let workspace = locations.workspace.as_deref().context("select workspace")?;
            let proof = target.proof.as_ref().context("unknown source")?;
            ensure!(!plan.ready && plan.shortfall == 0 && network == (plan.network != 0), "consent mismatch");
            ensure!(status(target, workspace, store, valid)? == plan, "review changed");
            proof.guard()?;
            let mut cmd = command("prepare", store, network.then_some(&proof.rclone))?;
            cmd.arg("--workspace").arg(workspace).arg(format!("--path={}", target.path))
                .arg("--snapshot").arg(&plan.snapshot).arg("--accept-plaintext");
            if network { cmd.arg("--allow-network"); }
            ensure!(std::time::Instant::now() < deadline, "review expired during inspection");
            let done: Prepared = report(cmd, valid)?;
            ensure!(done.snapshot == plan.snapshot && done.ready && done.files == plan.count
                && done.network_payload_bytes <= plan.network, "unexpected preparation result");
            plan.ready = true;
            plan.missing = 0;
            plan.network = 0;
            plan.budget = 0;
            Ok(Reply::Checked(plan))
        }
        Action::Verify if plan.ready => {
            let mut cmd = command("verify", store, None)?;
            cmd.arg("--snapshot").arg(&plan.snapshot);
            let done: Verified = report(cmd, valid)?;
            ensure!(done.snapshot == plan.snapshot && done.verified && done.verified_files == plan.count, "verification failed");
            plan.verified = true;
            Ok(Reply::Checked(plan))
        }
        Action::Browse if plan.ready && plan.verified => {
            let mut cmd = command("browse", store, None)?;
            cmd.arg("--snapshot").arg(&plan.snapshot).arg("--accept-plaintext");
            ensure!(valid.load(Ordering::Acquire) && cmd.status()?.success(), "viewer failed");
            Ok(Reply::Closed)
        }
        _ => anyhow::bail!("invalid action"),
    }
}
