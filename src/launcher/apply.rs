//! The launcher never downloads or executes code from a staging path. It
//! activates only a verified engine under its fixed sibling name. All running
//! engines, including CLI and mount workers, must release the shared lease first.
use super::disk::{self, clock, digest, required, Install, ENGINE, GATE, LAUNCHER};
use super::proof;
use super::state::{Installed, Mode, Pending, State, Trial, NEXT, PREVIOUS};
use anyhow::{ensure, Context, Result};
use std::io::Read;
use std::path::Path;
use tempfile::NamedTempFile;

/// Copies through a fresh file so a failed read, permission change, sync or
/// digest mismatch can never leave a half-written active executable.
fn verified_copy(source: &Path, dir: &Path, hash: &str, size: Option<u64>) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(dir)?;
    let (actual, digest) = digest(required(source)?, Some(file.as_file_mut()))?;
    ensure!(digest == hash && size.is_none_or(|n| n == actual), "engine verification failed");
    file.as_file().sync_all()?;
    Ok(file)
}

fn replace(install: &Install, file: NamedTempFile, expected: &str) -> Result<()> {
    let path = install.dir.join(ENGINE);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file().set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    ensure!(Install::locate(LAUNCHER)?.binding == install.binding, "installation changed");
    ensure!(digest(required(&path)?, None)?.1 == expected, "unexpected current engine");
    disk::commit(file, &path)
}

/// Do not infer success or retry from a missing receipt. After a failed
/// attempt, preserve the backup and require the operator to opt in again.
fn hold(state: &mut State, install: &Install, pending: &Pending, restored: bool) -> Result<()> {
    state.mode = Mode::Notify;
    state.rolled_back = restored;
    state.pending = None;
    state.trial = None;
    state.installed = Some(Installed { tag: pending.from.clone(), hash: pending.before_hash.clone() });
    state.last_check = 0;
    state.save(install)
}

/// A write-ahead receipt separates interruption before the rename from
/// interruption after it. Never re-install a package just because spawn's
/// status was lost; classify the actual bytes first.
fn prepare(install: &Install, state: &mut State) -> Result<Option<(Pending, String)>> {
    let path = install.dir.join(ENGINE);
    let previous = install.area.join(PREVIOUS);
    if let Some(trial) = state.trial.clone() {
        let observed = digest(required(&path)?, None)?.1;
        let pending = trial.pending;
        if observed == pending.before_hash {
            hold(state, install, &pending, false)?;
            return Ok(None);
        }
        let release = proof::verify(pending.proof.as_bytes(), &pending.from, trial.verified_at)?;
        ensure!(observed == release.sha256 && digest(required(&previous)?, None)?.1 == pending.before_hash,
            "unrecognized interrupted installation");
        return Ok(Some((pending, release.sha256)));
    }
    let Some(pending) = state.pending.clone() else { return Ok(None) };
    let now = clock()?;
    ensure!(now >= state.last_check, "clock changed");
    let release = proof::verify(pending.proof.as_bytes(), &pending.from, now)?;
    ensure!(state.highest.as_ref() == Some(&release.tag), "superseded update");
    if let Some(active) = &state.installed {
        ensure!(active.tag == pending.from && active.hash == pending.before_hash, "another version was installed");
    }
    let next = verified_copy(&install.area.join(NEXT), &install.dir, &release.sha256, Some(release.size))?;
    let backup = verified_copy(&path, &install.area, &pending.before_hash, None)?;
    disk::commit(backup, &previous)?;
    ensure!(digest(required(&previous)?, None)?.1 == pending.before_hash, "backup changed");
    let verified_at = clock()?;
    ensure!(verified_at >= now && proof::verify(pending.proof.as_bytes(), &pending.from, verified_at)? == release,
        "expired before activation");
    state.pending = None;
    state.trial = Some(Trial { pending: pending.clone(), verified_at });
    state.installed = Some(Installed { tag: release.tag, hash: release.sha256.clone() });
    if state.save(install).is_err() {
        // No engine rename was attempted. A failed sync may still have left a
        // durable trial: retain it for reconciliation on the next idle start.
        // Run the old engine only if the installation and its bytes still match.
        ensure!(Install::locate(LAUNCHER)?.binding == install.binding
            && digest(required(&path)?, None)?.1 == pending.before_hash,
            "cannot confirm the original engine after a failed receipt");
        return Ok(None);
    }
    if replace(install, next, &pending.before_hash).is_err() {
        let observed = digest(required(&path)?, None)?.1;
        if observed == pending.before_hash {
            hold(state, install, &pending, false)?;
            return Ok(None);
        }
        ensure!(observed == release.sha256, "indeterminate rename");
    }
    Ok(Some((pending, release.sha256)))
}

/// The launcher is a stable bootstrap, not a second executable being swapped.
/// A successful spawn is NOT a health check. Only a known failure to create
/// the new process permits restoring the verified previous engine here.
pub(super) fn start(mut launch: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    if !proof::official() || std::env::args_os().skip(1).any(|a| a == "--login-auto-mount") {
        return launch();
    }
    let Ok(install) = Install::locate(LAUNCHER) else { return launch() };
    if !install.area.is_dir() { return launch() }
    let Ok(mut gate) = required(&install.dir.join(GATE)) else { return launch() };
    if gate.try_lock().is_err() { return launch() }
    let mut marker = Vec::new();
    if (&mut gate).take(32).read_to_end(&mut marker).is_err() || marker != b"rpool-runtime-v1\n" {
        return launch();
    }
    let Ok(_tx) = install.transaction(false) else { return launch() };
    let Ok(mut state) = State::load(&install) else { return launch() };
    if state.mode != Mode::Automatic { return launch() }
    let (pending, installed_hash) = match prepare(&install, &mut state) {
        Ok(Some(activated)) => activated,
        Ok(None) => return launch(),
        Err(_) if state.trial.is_none() => return launch(),
        Err(_) => return Err("Cannot confirm the installed version. Keep the installation and previous copy; inspect manually.".into()),
    };
    if launch().is_ok() {
        state.trial = None;
        // If final persistence failed, the next idle start reconciles the
        // existing image. Do not launch twice or roll back a running child.
        let _ = state.save(&install);
        return Ok(());
    }
    let mut restore = || -> Result<()> {
        let file = verified_copy(&install.area.join(PREVIOUS), &install.dir, &pending.before_hash, None)?;
        replace(&install, file, &installed_hash).context("previous engine could not be restored")?;
        hold(&mut state, &install, &pending, true)
    };
    restore().map_err(|_| "Update launch failed. Preserve the previous copy for manual recovery.".to_string())?;
    launch()
}
