//! User-confirmed opening of one verified private document/media snapshot
//! with the operating system's default handler.
//!
//! Contract with the caller (GUI), which this module cannot check:
//! - `directory` is a private folder made by `LocalRoot::private_dir` that holds
//!   the exact verified snapshot `name`; the user approved *this* snapshot,
//!   including its hash.
//! - `launch_tracked` is called at most once per approval, from a worker thread (it
//!   blocks while the OS shows its own security dialog).
//!
//! Required checks before dispatch (order varies by platform):
//! 1. `classify`: one safe basename, allow-listed extension, `Kind` must equal the
//!    consent that was given.
//! 2. Pins the folder (`LocalRoot`), rejects links, requires one regular file
//!    with one name and exactly `size` bytes.
//! 3. Sets the platform's "from outside" marker (Windows `Zone.Identifier`
//!    ZoneId 3, macOS `com.apple.quarantine`) and makes the private copy read-only.
//!    Existing markers are never removed or weakened.
//! 4. Re-hashes the whole file (blake3 hex, as the archive uses) and checks
//!    that the header matches the extension. This cannot rule out active
//!    content inside a document (see `format`).
//! 5. Re-checks that the name still refers to that very file, unchanged, and
//!    hands only the document path to the system opener.
//!
//! The original file, the chosen export folder and every other file are never
//! touched or deleted.
use super::export_local::LocalRoot;
use anyhow::{ensure, Result};
use std::path::Path;

mod format;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use unix as platform;
#[cfg(windows)]
use windows as platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Allow-listed document/media; opened by the OS default application.
    Document,
}

/// Requires a single safe basename with an allowed document/media extension.
/// `launch_tracked` also checks the verified bytes before dispatch.
pub(crate) fn classify(name: &str) -> Result<Kind> {
    format::classify(name)
}

pub(crate) fn valid_size(kind: Kind, size: u64) -> bool {
    (1..=format::max_size(kind)).contains(&size)
}

/// Recheck the actual platform handle, not just the earlier path lookup.
/// The caller retains a pin on the original until dispatch returns.
fn check_approval(file: &std::fs::File, approved: (u64, u64)) -> Result<()> {
    ensure!(
        super::export_local::identity(file)? == approved,
        "the approved file was replaced"
    );
    Ok(())
}

/// Retain a snapshot once a handler may have received it. A failed Unix
/// spawn is pre-dispatch; a failed ShellExecute call may be ambiguous.
pub(crate) fn launch_tracked(
    directory: &Path,
    name: &str,
    hash: &str,
    size: u64,
    confirmed: Kind,
    approved: (u64, u64),
    dispatched: &mut bool,
) -> Result<()> {
    let kind = classify(name)?;
    ensure!(
        kind == confirmed,
        "the file type no longer matches what was approved; nothing was opened"
    );
    ensure!(
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid snapshot hash"
    );
    ensure!(
        valid_size(kind, size),
        "this file is empty or too large to open from a snapshot"
    );
    let shown = std::fs::symlink_metadata(directory)?;
    ensure!(
        shown.is_dir() && !shown.file_type().is_symlink(),
        "the snapshot folder must be a real folder, not a link"
    );
    let root = LocalRoot::open(directory)?;
    run(&root, name, hash, size, approved, dispatched)
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use platform::run;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn run(_: &LocalRoot, _: &str, _: &str, _: u64, _: (u64, u64), _: &mut bool) -> Result<()> {
    anyhow::bail!("opening files is unsupported on this platform")
}
