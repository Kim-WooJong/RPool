//! Every managed engine process, including CLI workers and mounted children,
//! holds this shared installation lease until after daemon cleanup. No file is
//! created, no registry is pruned and the app profile is not consulted.
use super::{disk, proof, state::State};
use anyhow::{ensure, Context, Result};
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

static JOINED: AtomicBool = AtomicBool::new(false);

pub(super) fn joined() -> bool { JOINED.load(Ordering::Acquire) }

pub(crate) fn guard() -> Result<Option<File>> {
    if !proof::official() { return Ok(None) }
    let me = std::env::current_exe().context("cannot locate managed installation")?;
    let path = me.with_file_name(disk::GATE);
    let meta = match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result.context("update lease unavailable")?,
    };
    ensure!(meta.is_file() && !meta.is_symlink(), "unsafe installation lease");
    let gate = File::open(path).context("update lease unavailable")?;
    gate.lock_shared().context("cannot join the installation lease")?;
    ensure!(me.is_file(), "the engine was changed during startup; reopen RPool");
    let mut marker = Vec::new();
    (&gate).take(32).read_to_end(&mut marker)?;
    ensure!(marker == b"rpool-runtime-v1\n", "invalid installation lease");
    // If an older process image reached main while the launcher was replacing
    // the file, never let it dispatch work against the newly installed binary.
    if let Ok(install) = disk::Install::locate(disk::ENGINE) {
        if let Ok(state) = State::load(&install) {
            if let Some(installed) = state.installed {
                if installed.tag != super::CURRENT {
                    let (_, current) = disk::digest(disk::required(&me)?, None)?;
                    ensure!(current != installed.hash, "RPool changed while starting; reopen the application");
                }
            }
        }
        JOINED.store(true, Ordering::Release);
    }
    Ok(Some(gate))
}
