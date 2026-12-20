//! Pure commitments for a freeze approval and the private wrapper marker.
//! Checksums detect accidental damage and mix-ups; they are not signatures.
use super::super::super::report::object_id;
use super::REPOSITORY;
use crate::backup::transfer::Tree;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Longest accepted interval between preview and confirmation, in seconds.
pub(super) const VALID_FOR: u64 = 15 * 60;
/// Maximum encoded marker bytes.
pub(super) const LIMIT: usize = 16 * 1024;
/// Marker format, distinct from the public command output schema.
pub(super) const SCHEMA: &str = "rpool.restic.frozen-marker.v1";

/// Canonical lowercase 64-hex digest.
fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Absolute, bounded, printable local spelling.
fn bounded_path(value: &str) -> bool {
    value.starts_with('/') && value.len() <= 4096 && !value.chars().any(char::is_control)
}

/// Owner binding IDs are opaque but short and printable.
pub(super) fn owner_id(value: &str) -> bool {
    (1..=128).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// A wrapper is recognized by its fixed repository leaf or a sibling marker,
/// never by its contents alone. Ordinary repositories have neither.
pub(super) fn reserved(leaf: Option<&str>, marker: bool) -> bool {
    marker || leaf.is_some_and(|name| name.eq_ignore_ascii_case(REPOSITORY))
}

/// Commitment to every path, kind, length and content hash of the inventory.
pub(super) fn tree_digest(tree: &Tree) -> Result<String> {
    let mut h = blake3::Hasher::new_derive_key("RPool restic frozen tree v1");
    h.update(&serde_json::to_vec(tree)?);
    Ok(h.finalize().to_hex().to_string())
}

/// Content digest of the restic config, which carries the repository ID.
pub(super) fn config(tree: &Tree) -> Result<String> {
    let (size, hash) = tree
        .get("config")
        .and_then(Option::as_ref)
        .context("repository config")?;
    ensure!(*size > 0 && hex64(hash), "repository config");
    Ok(hash.clone())
}

/// Everything a confirmation must reproduce exactly. Never printed.
#[derive(Clone, Copy, Serialize)]
pub(super) struct Plan<'a> {
    /// Reconciled scheduled slot.
    pub slot: u64,
    /// Precise restic snapshot ID saved in that slot.
    pub snapshot: &'a str,
    /// Digest of the immutable originating owner policy.
    pub owner: &'a str,
    /// Physical identity of the originating RPool profile.
    pub profile: (u64, u64),
    /// Checkpoint generation fingerprint of the live repository.
    pub checkpoint: &'a str,
    /// Effective kernel boot commitment of the grant.
    pub boot: &'a str,
    /// Full verified inventory commitment.
    pub tree: &'a str,
    /// Snapshot, physical file and byte counts.
    pub counts: (u64, u64, u64),
    /// Approved executable digest, as enrolled.
    pub sha256: &'a str,
    /// Exact enrolled live repository spelling.
    pub repo: &'a Path,
    /// Physical identity of the live repository root.
    pub origin: (u64, u64),
    /// Exact requested destination spelling.
    pub to: &'a Path,
    /// Canonical destination below the pinned parent.
    pub target: &'a Path,
    /// Physical identity of the destination parent.
    pub parent: (u64, u64),
}

/// 16 hex digits of issue time followed by 48 digits of commitment.
pub(super) fn approval(plan: &Plan<'_>, issued: u64) -> Result<String> {
    let mut h = blake3::Hasher::new_derive_key("RPool restic scheduled freeze approval v1");
    h.update(&issued.to_le_bytes());
    h.update(&serde_json::to_vec(plan)?);
    Ok(format!(
        "{issued:016x}{}",
        &h.finalize().to_hex().as_str()[..48]
    ))
}

/// Parse only the format; the caller separately checks age and commitment.
pub(super) fn issued(token: &str) -> Result<u64> {
    ensure!(hex64(token), "approval");
    Ok(u64::from_str_radix(&token[..16], 16)?)
}

/// No future-dated or stale confirmation.
pub(super) fn within(issued: u64, now: u64) -> bool {
    now.checked_sub(issued).is_some_and(|age| age <= VALID_FOR)
}

/// Private sibling of the frozen repository. It never enters a transfer tree.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Marker {
    /// Refuse other formats rather than applying defaults.
    pub schema: String,
    /// Fixed wrapper leaf of the encrypted copy.
    pub repository: String,
    /// Physical identity of the originating live repository root.
    pub origin: (u64, u64),
    /// Commitment used by the original slot's create-only local witness.
    pub generation: String,
    /// Restic config digest, binding the repository identity.
    pub config: String,
    /// Full inventory commitment of the frozen copy.
    pub tree: String,
    /// Physical repository files.
    pub files: u64,
    /// Encrypted bytes.
    pub bytes: u64,
    /// Complete restic snapshot count.
    pub snapshots: u64,
    /// Precise restic snapshot ID.
    pub snapshot: String,
    /// Reconciled scheduled slot.
    pub slot: u64,
    /// Originating RPool profile identity.
    pub profile: (u64, u64),
    /// Exact enrolled spelling of the private live repository.
    pub live: String,
    /// Originating journal owner binding ID.
    pub owner: String,
    /// Canonical installed wrapper path; a move is a relocation.
    pub bundle: String,
    /// Physical identity of the wrapper directory.
    pub wrapper: (u64, u64),
    /// Physical identity of the frozen repository root.
    pub root: (u64, u64),
    /// Commitment to all preceding fields.
    pub checksum: String,
}

impl Marker {
    /// Digest of the record with an empty checksum field.
    fn digest(&self) -> Result<String> {
        let mut body = self.clone();
        body.checksum.clear();
        let mut h = blake3::Hasher::new_derive_key("RPool restic frozen marker v1");
        h.update(&serde_json::to_vec(&body)?);
        Ok(h.finalize().to_hex().to_string())
    }

    /// Field constraints independent of the checksum.
    fn valid(&self) -> bool {
        self.schema == SCHEMA
            && self.repository == REPOSITORY
            && hex64(&self.config)
            && hex64(&self.generation)
            && hex64(&self.tree)
            && object_id(&self.snapshot)
            && owner_id(&self.owner)
            && bounded_path(&self.live)
            && bounded_path(&self.bundle)
            && self.slot > 0
            && self.files > 0
            && self.snapshots > 0
    }

    /// Commit to the final field values.
    pub fn seal(mut self) -> Result<Self> {
        self.checksum = self.digest()?;
        Ok(self)
    }

    /// Bounded canonical bytes of a sealed, valid record.
    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!(self.valid() && self.checksum == self.digest()?, "marker");
        let bytes = serde_json::to_vec(self)?;
        ensure!((1..=LIMIT).contains(&bytes.len()), "marker size");
        Ok(bytes)
    }

    /// Reject oversize, unknown, invalid or damaged records.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!((1..=LIMIT).contains(&bytes.len()), "marker size");
        let marker: Self = serde_json::from_slice(bytes)?;
        ensure!(
            marker.valid() && marker.checksum == marker.digest()? && marker.encode()? == bytes,
            "damaged marker"
        );
        Ok(marker)
    }

    /// The caller's selection and verified inventory are the frozen ones.
    pub fn covers(&self, snapshot: &str, tree: &Tree) -> Result<bool> {
        // Missing or malformed repository identity is an error, not a different selection.
        let identity = config(tree)?;
        Ok(self.snapshot == snapshot && self.config == identity && self.tree == tree_digest(tree)?)
    }
}
