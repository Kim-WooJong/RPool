//! Separate opt-in online metadata read. A matching cloud tree is not a
//! receipt from a receiver workspace, and never signs or installs anything.
use super::{identity, wire};
use crate::mount::offline::receipt;
use crate::utils::now_unix;
use anyhow::{anyhow, ensure, Result};
use std::path::PathBuf;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct FolderRequest {
    pub key_file: PathBuf,
    pub pool: String,
    pub folder: String,
    pub absent: Option<String>,
    pub peer_key: String,
    pub offer: String,
    pub allow_metadata: bool,
}

/// An ephemeral preview, not an input for any mutation or file read.
pub(crate) struct FolderView {
    pub files: u64,
    pub folders: u64,
    pub checked_at: u64,
    pub expires_at: u64,
    pub rows: Vec<(String, Option<u64>)>,
}

pub(crate) fn matched_view(rclone: &str, request: &FolderRequest) -> Result<FolderView> {
    checked(rclone, request).map_err(|_| anyhow!(
        "No matched view. Check consent, the original offer, keys, selection, expiration and publication. No receipt or workspace change was made."
    ))
}

fn checked(rclone: &str, r: &FolderRequest) -> Result<FolderView> {
    ensure!(r.allow_metadata && r.key_file.is_absolute(), "metadata consent required");
    let started = now_unix();
    ensure!(started != 0, "clock unavailable");
    let local = identity::public(&r.key_file)?;
    wire::check_peer(&local, &r.peer_key)?;
    // Never use any field of an unverified offer as a pool or path argument.
    let offer = wire::open_offer(&r.offer, &r.peer_key, &local, started)?;
    let candidate = receipt::published(rclone, &r.pool, &r.folder, r.absent.as_deref())?;
    ensure!(identity::public(&r.key_file)? == local, "identity changed");
    let checked_at = now_unix();
    ensure!(checked_at >= started, "clock went backwards");
    let expires_at = offer.match_published(r, &candidate, checked_at)?;
    ensure!(candidate.files.checked_add(candidate.folders) == Some(candidate.rows.len() as u64),
        "incomplete display");
    Ok(FolderView {
        files: candidate.files,
        folders: candidate.folders,
        checked_at,
        expires_at,
        rows: candidate.rows,
    })
}
