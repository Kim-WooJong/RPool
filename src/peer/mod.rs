//! Explicit peer observations, separate from a mount's upload queue. A receipt
//! is a signed statement about one local metadata snapshot, not a lease, a
//! promise of ongoing sync, or evidence of file-body verification.
mod cli;
mod identity;
mod matched;
mod wire;

pub(crate) use cli::{command, Options};
pub(crate) use matched::{matched_view, FolderRequest, FolderView};
use crate::mount::offline::receipt;
use crate::utils::now_unix;
use anyhow::{anyhow, ensure, Result};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Create,
    Public,
    Offer,
    Acknowledge,
    Verify,
}

/// Keep operator selections in memory only. Never use in history or diagnostics.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Request {
    pub action: Action,
    pub key_file: PathBuf,
    pub workspace: PathBuf,
    pub pool: String,
    pub folder: String,
    pub absent: Option<String>,
    pub peer_key: String,
    pub offer: String,
    pub receipt: String,
    pub confirmed: bool,
}

pub(crate) struct ResultView {
    pub public_key: String,
    pub message: Option<String>,
    pub files: Option<u64>,
    pub folders: Option<u64>,
    /// Local observation when answering, remote observation when verifying.
    pub observed_unix: Option<u64>,
}

/// Independent pins always come from the operator, not the incoming message.
/// A selection never opens another PC, discovers a key or arms an action.
pub(crate) fn run(request: &Request) -> Result<ResultView> {
    perform(request).map_err(|_| anyhow!("Peer observation unavailable. Check the private key location, independent public keys, original request, time and clean stopped workspace. No delivery is inferred."))
}

fn perform(r: &Request) -> Result<ResultView> {
    use Action::*;
    ensure!(r.key_file.is_absolute(), "absolute key path required");
    ensure!(r.confirmed || matches!(r.action, Public | Verify), "consent required");
    if matches!(r.action, Create | Public) {
        let public_key = if r.action == Create {
            identity::create(&r.key_file)?
        } else {
            identity::public(&r.key_file)?
        };
        return Ok(ResultView {
            public_key,
            message: None,
            files: None,
            folders: None,
            observed_unix: None,
        });
    }
    ensure!(r.workspace.is_absolute() && !r.key_file.starts_with(&r.workspace), "separate key storage required");
    let workspace = crate::mount::offline::inspection::directory(&r.workspace)?;
    let parent = r.key_file.parent().ok_or_else(|| anyhow!("key location"))?;
    let private = crate::mount::offline::inspection::directory(parent)?;
    ensure!(!private.path().starts_with(workspace.path()), "key in workspace");
    let local = identity::public(&r.key_file)?;
    wire::check_peer(&local, &r.peer_key)?;
    let offer = match r.action {
        Offer => {
            ensure!(r.offer.is_empty() && r.receipt.is_empty(), "unexpected messages");
            None
        }
        Acknowledge => {
            ensure!(r.receipt.is_empty(), "unexpected receipt");
            Some(wire::open_offer(&r.offer, &r.peer_key, &local, now_unix())?)
        }
        Verify => Some(wire::open_offer(&r.offer, &local, &r.peer_key, now_unix())?),
        _ => return Err(anyhow!("invalid operation")),
    };
    let snapshot = receipt::capture(&r.workspace, &r.pool, &r.folder, r.absent.as_deref())?;
    workspace.check_path()?;
    private.check_path()?;
    let observed = now_unix();
    ensure!(observed != 0, "clock unavailable");
    let (message, at) = match (r.action, offer) {
        (Offer, None) => (Some(wire::issue(r, &local, &snapshot, observed)?), None),
        (Acknowledge, Some(challenge)) => (
            Some(challenge.acknowledge(r, &local, &snapshot, observed)?),
            Some(observed),
        ),
        (Verify, Some(challenge)) => (None, Some(challenge.verify(r, &snapshot, observed)?)),
        _ => return Err(anyhow!("unexpected request")),
    };
    ensure!(identity::public(&r.key_file)? == local, "local identity changed");
    Ok(ResultView {
        public_key: local,
        message,
        files: Some(snapshot.files),
        folders: Some(snapshot.folders),
        observed_unix: at,
    })
}
