//! Existing GUI only, opt-in, stable-channel updater. Never runs an installer
//! in the engine, and has no assistant or remote control entry point.
mod disk;
mod network;
mod proof;
mod runtime;
mod state;

use anyhow::{ensure, Context, Result};
use disk::{clock, digest, required, Install, ENGINE};
pub(crate) use runtime::guard;
pub(crate) use state::Mode;
use state::{Pending, State, NEXT};
use tempfile::NamedTempFile;

const DAY: u64 = 86_400;
const CURRENT: &str = concat!("v", env!("CARGO_PKG_VERSION"));

/// Only stable, validated release tags can appear in a banner.
#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    Current,
    Available(String),
    Staged(String),
    Manual(String),
    Disabled,
    NotDue,
    RolledBack,
    InvalidRelease,
    Busy,
}

/// Read a mode for this installation only. Missing or malformed = no opt-in.
pub(crate) fn preferences() -> (Mode, u64) {
    Install::locate(ENGINE).and_then(|i| State::load(&i))
        .map(|s| (s.mode, s.last_check)).unwrap_or_default()
}

/// Reopen a pending notice after a launch deferred by another engine.
/// This is an offline observation only, never an activation grant.
pub(crate) fn queued_notice() -> Option<Outcome> {
    if !proof::official() { return None }
    let install = Install::locate(ENGINE).ok()?;
    let state = State::load(&install).ok()?;
    if state.rolled_back { return Some(Outcome::RolledBack) }
    if state.mode != Mode::Automatic { return None }
    let pending = state.pending?;
    let release = proof::verify(pending.proof.as_bytes(), CURRENT, clock().ok()?).ok()?;
    let (n, hash) = digest(required(&install.area.join(NEXT)).ok()?, None).ok()?;
    (pending.from == CURRENT && state.highest.as_ref() == Some(&release.tag)
        && n == release.size && hash == release.sha256).then_some(Outcome::Staged(release.tag))
}

/// The engine must have joined the lifetime gate before the GUI even started.
pub(crate) fn automatic_supported() -> bool {
    proof::official() && runtime::joined() && Install::locate(ENGINE).is_ok()
}

/// A new choice invalidates any prior download; cancellation never triggers a
/// cleanup of the installation or an implicit downgrade.
pub(crate) fn set_mode(mode: Mode) -> Result<()> {
    ensure!(mode != Mode::Automatic || automatic_supported(), "manual installation required");
    let install = Install::locate(ENGINE)?;
    if mode == Mode::Off && !install.area.try_exists()? { return Ok(()) }
    let _tx = install.transaction(true)?;
    let mut state = State::load(&install)?;
    ensure!(state.trial.is_none(), "reopen with the launcher to finish recovery");
    if state.mode != mode {
        state.mode = mode;
        state.last_check = 0;
        state.pending = None;
        state.rolled_back = false;
        state.save(&install)?;
    }
    Ok(())
}

/// Fetching the public release catalog is possible even without a release key.
/// It never provides authority to execute any downloaded bytes.
fn discover() -> Result<Option<String>> {
    let tag = network::latest()?;
    let base = CURRENT.split(['-', '+']).next().context("invalid build version")?;
    let latest = proof::version(&tag)?;
    let current = proof::version(base)?;
    Ok((latest > current || (latest == current && CURRENT.contains('-'))).then_some(tag))
}

/// Automatic checks are charged before the request, including a failed call.
/// The transaction is never held while waiting for the network. Rechecking
/// its serial before publication lets an intervening opt-out win.
pub(crate) fn check(manual: bool) -> Result<Outcome> {
    let now = clock()?;
    let (mode, _) = preferences();
    if mode == Mode::Off {
        return if manual {
            Ok(discover()?.map_or(Outcome::Current, Outcome::Available))
        } else {
            Ok(Outcome::Disabled)
        };
    }
    let install = Install::locate(ENGINE)?;
    let serial = {
        let Ok(_tx) = install.transaction(false) else { return Ok(Outcome::Busy) };
        let mut state = State::load(&install)?;
        if state.mode != mode { return Ok(Outcome::Disabled) }
        if state.trial.is_some() { return Ok(Outcome::Busy) }
        if state.rolled_back && !manual {
            state.rolled_back = false;
            state.save(&install)?;
            return Ok(Outcome::RolledBack);
        }
        ensure!(now >= state.last_check, "clock moved backwards");
        if !manual && state.last_check != 0 && now - state.last_check < DAY {
            return Ok(Outcome::NotDue);
        }
        state.last_check = now;
        state.rolled_back = false;
        state.save(&install)?;
        state.serial
    };
    let Some(tag) = discover()? else { return Ok(Outcome::Current) };
    if mode != Mode::Automatic { return Ok(Outcome::Available(tag)) }
    if !automatic_supported() || proof::version(&tag)?[0] != proof::version(CURRENT)?[0] {
        return Ok(Outcome::Manual(tag));
    }
    let target = proof::target().context("unsupported target")?;
    let bytes = network::proof(&tag, target)?;
    let release = match proof::verify(&bytes, CURRENT, clock()?) {
        Ok(release) if release.tag == tag => release,
        _ => return Ok(Outcome::InvalidRelease),
    };
    {
        let Ok(_tx) = install.transaction(false) else { return Ok(Outcome::Busy) };
        let state = State::load(&install)?;
        if state.serial != serial || state.mode != Mode::Automatic { return Ok(Outcome::Disabled) }
        if let Some(highest) = &state.highest {
            if proof::version(&tag)? < proof::version(highest)? { return Ok(Outcome::InvalidRelease) }
        }
        if let Some(old) = &state.pending {
            if old.from == CURRENT && old.proof.as_bytes() == bytes && required(&install.area.join(NEXT))
                .and_then(|f| digest(f, None)).is_ok_and(|(n, h)| n == release.size && h == release.sha256) {
                return Ok(Outcome::Staged(tag));
            }
        }
    }
    let mut temp = NamedTempFile::new_in(&install.area)?;
    network::payload(&tag, target, release.size, temp.as_file_mut())?;
    let (n, hash) = digest(temp.reopen()?, None)?;
    if n != release.size || hash != release.sha256 { return Ok(Outcome::InvalidRelease) }
    let Ok(_tx) = install.transaction(false) else { return Ok(Outcome::Busy) };
    let mut state = State::load(&install)?;
    if state.serial != serial || state.mode != Mode::Automatic || state.trial.is_some() {
        return Ok(Outcome::Disabled);
    }
    let finished = clock()?;
    ensure!(finished >= now && proof::verify(&bytes, CURRENT, finished)? == release, "expired update");
    let (_, before_hash) = digest(required(&install.dir.join(ENGINE))?, None)?;
    ensure!(Install::locate(ENGINE)?.binding == install.binding, "install changed");
    disk::commit(temp, &install.area.join(NEXT))?;
    state.pending = Some(Pending { from: CURRENT.into(), before_hash, proof: String::from_utf8(bytes)? });
    state.highest = Some(tag.clone());
    state.save(&install)?;
    Ok(Outcome::Staged(tag))
}
