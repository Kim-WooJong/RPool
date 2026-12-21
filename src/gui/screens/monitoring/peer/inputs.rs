//! The entries of the card, their validation, and the exact requests built
//! from them. Pure and free of file access: the UI thread never touches the
//! key file or the workspace; only the worker does, through `crate::peer::run`.
//! Nothing here is logged, stored or `Debug`-printable.
use crate::peer::{Action, Request};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use zeroize::Zeroize;

/// Longest opaque transfer text (offer or receipt) in bytes.
pub(super) const MAX_TRANSFER: usize = 4096;
/// Longest pool name or logical path in bytes.
const MAX_TEXT: usize = 1024;
/// Longest local path in bytes.
const MAX_PATH: usize = 4096;

/// The four tabs of the card.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Tool {
    /// Show or create this PC's key.
    #[default]
    Key,
    /// Issue a signed offer (issuer PC).
    Offer,
    /// Answer a pasted offer with a signed receipt (receiving PC).
    Acknowledge,
    /// Check a pasted receipt against the own original offer (issuer PC).
    Verify,
}

impl Tool {
    /// The operation the tab's main button starts (the Key tab also has a
    /// separate, harmless public-key button).
    pub(super) fn action(self) -> Action {
        match self {
            Tool::Key => Action::Create,
            Tool::Offer => Action::Offer,
            Tool::Acknowledge => Action::Acknowledge,
            Tool::Verify => Action::Verify,
        }
    }
}

/// Creating a key and signing need a separate explicit confirmation; showing
/// a public key and verifying only read and sign nothing.
pub(super) fn needs_confirmation(action: Action) -> bool {
    matches!(action, Action::Create | Action::Offer | Action::Acknowledge)
}

/// The first entry that cannot be used yet.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Problem {
    KeyFile,
    Workspace,
    Pool,
    Folder,
    Absent,
    PeerKey,
    Offer,
    Receipt,
}

/// Every text box of the card. Session-only; wiped on leaving and on drop.
#[derive(Default)]
pub(super) struct Inputs {
    pub(super) key_file: String,
    pub(super) workspace: String,
    pub(super) pool: String,
    pub(super) folder: String,
    pub(super) absent: String,
    pub(super) peer_key: String,
    pub(super) offer: String,
    pub(super) receipt: String,
}

impl Inputs {
    /// Whether anything was typed.
    pub(super) fn any(&self) -> bool {
        [
            &self.key_file,
            &self.workspace,
            &self.pool,
            &self.folder,
            &self.absent,
            &self.peer_key,
            &self.offer,
            &self.receipt,
        ]
        .iter()
        .any(|text| !text.is_empty())
    }

    /// Best-effort wipe of every entry.
    pub(super) fn clear(&mut self) {
        for text in [
            &mut self.key_file,
            &mut self.workspace,
            &mut self.pool,
            &mut self.folder,
            &mut self.absent,
            &mut self.peer_key,
            &mut self.offer,
            &mut self.receipt,
        ] {
            text.zeroize();
        }
    }
}

impl Drop for Inputs {
    fn drop(&mut self) {
        self.clear();
    }
}

/// The request for `action` built from exactly the entries that action uses;
/// every other field stays empty so the displayed operation is the sent one.
/// Entries are trimmed, never otherwise altered.
pub(super) fn request(inputs: &Inputs, action: Action) -> Result<Request, Problem> {
    let mut request = Request {
        action,
        key_file: absolute(&inputs.key_file).ok_or(Problem::KeyFile)?,
        workspace: PathBuf::new(),
        pool: String::new(),
        folder: String::new(),
        absent: None,
        peer_key: String::new(),
        offer: String::new(),
        receipt: String::new(),
        confirmed: needs_confirmation(action),
    };
    if matches!(action, Action::Create | Action::Public) {
        return Ok(request);
    }
    request.workspace = absolute(&inputs.workspace).ok_or(Problem::Workspace)?;
    request.pool = text(&inputs.pool).ok_or(Problem::Pool)?;
    request.folder = logical(&inputs.folder).ok_or(Problem::Folder)?;
    if !inputs.absent.trim().is_empty() {
        let absent = logical(&inputs.absent).ok_or(Problem::Absent)?;
        if absent.trim_matches('/') == request.folder.trim_matches('/') {
            return Err(Problem::Absent);
        }
        request.absent = Some(absent);
    }
    request.peer_key = public_key(&inputs.peer_key).ok_or(Problem::PeerKey)?;
    if matches!(action, Action::Acknowledge | Action::Verify) {
        request.offer = transfer(&inputs.offer).ok_or(Problem::Offer)?;
    }
    if action == Action::Verify {
        request.receipt = transfer(&inputs.receipt).ok_or(Problem::Receipt)?;
    }
    Ok(request)
}

/// Short display fingerprint of a pasted text, so the confirmation shows
/// which text it is bound to without repeating it.
pub(super) fn fingerprint(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn clean(value: &str, limit: usize) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control))
        .then_some(value)
}

fn absolute(value: &str) -> Option<PathBuf> {
    let path = PathBuf::from(clean(value, MAX_PATH)?);
    path.is_absolute().then_some(path)
}

fn text(value: &str) -> Option<String> {
    clean(value, MAX_TEXT).map(str::to_owned)
}

/// A logical path inside a pool: not empty and not the pool root.
fn logical(value: &str) -> Option<String> {
    let value = clean(value, MAX_TEXT)?;
    (!value.trim_matches('/').is_empty()).then(|| value.to_owned())
}

fn public_key(value: &str) -> Option<String> {
    let value = value.trim();
    (value.len() == 64 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| value.to_owned())
}

/// An opaque transfer string: one line without control characters.
fn transfer(value: &str) -> Option<String> {
    clean(value, MAX_TRANSFER).map(str::to_owned)
}
