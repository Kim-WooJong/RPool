//! Canonical non-secret approval token. The checksum detects transcription errors;
//! it is not a signature. Always compare to an independently trusted copy.
use super::{check, resume, State, Tree};
use crate::backup::model::{self, Snapshot};
use anyhow::{ensure, Context, Result};

/// Stable across generations of one encrypted repository. The 35-byte name is
/// outside the native NAME grammar, but still a portable archive component.
pub(super) fn job_for(tree: &Tree) -> Result<String> {
    let (size, hash) = tree
        .get("config")
        .and_then(Option::as_ref)
        .context("missing repository config")?;
    ensure!(
        *size > 0 && check::is_hex64(hash),
        "invalid repository config"
    );
    let key = blake3::derive_key("rpool transfer repository v1", hash.as_bytes());
    Ok(format!(
        "r3-{}",
        &blake3::Hash::from(key).to_hex().as_str()[..32]
    ))
}

/// Hash opaque bytes into a canonical lowercase field.
fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Publisher-only pin: no host path, route file contents or identity exported.
fn local_pin(state: &State) -> Result<String> {
    Ok(digest(&serde_json::to_vec(&(
        "rpool-transfer-local-v1",
        state.version,
        state.source_identity,
        &state.policy,
        state.reused_files,
    ))?))
}

/// Freeze byte-exact index and logical tree separately. The local pin need not be
/// reconstructed on another host to validate the other fields during recovery.
pub(super) fn issue(pool: &str, binding: &str, state: &State, payload: &[u8]) -> Result<String> {
    let body = format!(
        "r3v1_{}_{binding}_{}_{}_{}_{}",
        state.id,
        digest(pool.as_bytes()),
        state.tree_hash,
        digest(payload),
        local_pin(state)?
    );
    Ok(format!("{body}_{}", digest(body.as_bytes())))
}

/// Borrowed canonical pins; no unrestricted caller text becomes a path component.
pub(super) struct Ticket<'a> {
    /// Exact external token, also stored inside the protected journal.
    raw: &'a str,
    /// Sole acceptable snapshot ID, never `latest`.
    pub(super) id: &'a str,
    /// Reserved transfer job extracted from the ID.
    pub(super) job: &'a str,
    /// Caller-defined commitment to repository configuration and selected revision.
    pub(super) binding: &'a str,
    /// Digest of the exact named pool label.
    pool: &'a str,
    /// Digest of all paths, kinds, sizes and BLAKE3 values.
    tree: &'a str,
    /// Digest of the entire serialized snapshot, including blob references.
    index: &'a str,
    /// Commitment to the original strict policy and source folder identity.
    local: &'a str,
}

impl<'a> Ticket<'a> {
    /// Reject excess fields, ambiguous spellings and malformed checksums locally.
    pub(super) fn parse(raw: &'a str) -> Result<Self> {
        /// Never echo rejected input into diagnostics.
        const INVALID: &str = "invalid transfer ticket";
        ensure!(raw.len() <= 512 && raw.is_ascii(), "{INVALID}");
        let (body, checksum) = raw.rsplit_once('_').context(INVALID)?;
        ensure!(digest(body.as_bytes()) == checksum, "{INVALID}");
        let mut fields = body.strip_prefix("r3v1_").context(INVALID)?.split('_');
        let id = fields.next().context(INVALID)?;
        let job = id
            .strip_prefix("bki-v1-")
            .and_then(|tail| tail.rsplitn(3, '-').nth(2))
            .context(INVALID)?;
        ensure!(
            model::transfer_job(job) && model::snapshot_id(job, id),
            "{INVALID}"
        );
        let mut pin = || {
            fields
                .next()
                .filter(|value| check::is_hex64(value))
                .context(INVALID)
        };
        let ticket = Self {
            raw,
            id,
            job,
            binding: pin()?,
            pool: pin()?,
            tree: pin()?,
            index: pin()?,
            local: pin()?,
        };
        ensure!(fields.next().is_none(), "{INVALID}");
        Ok(ticket)
    }

    /// Recovery can use new credentials and paths, never another pool label.
    pub(super) fn check_pool(&self, pool: &str) -> Result<()> {
        ensure!(
            digest(pool.as_bytes()) == self.pool,
            "different transfer pool"
        );
        Ok(())
    }

    /// Verify the inventory and the stable repository namespace independently.
    pub(super) fn check_tree(&self, tree: &Tree) -> Result<()> {
        ensure!(
            job_for(tree)? == self.job && resume::tree_hash(tree)? == self.tree,
            "different transfer tree"
        );
        Ok(())
    }

    /// Compare both the externally held token and all materialized state. Neither
    /// the journal's saved tree hash nor its completion flag proves its contents.
    pub(super) fn check_state(&self, state: &State, expected: &Tree, payload: &[u8]) -> Result<()> {
        self.check_tree(expected)?;
        ensure!(
            state.version == 2
                && state.id == self.id
                && state.tree_hash == self.tree
                && state
                    .transfer
                    .as_ref()
                    .is_some_and(|delivery| delivery.ticket == self.raw)
                && local_pin(state)? == self.local
                && digest(payload) == self.index
                && check::entries_tree(&state.entries) == *expected,
            "frozen transfer plan differs from approval"
        );
        Ok(())
    }

    /// The loader already enforced byte-canonical encoding. Check both commitments
    /// before opening a destination or reading any referenced file payload.
    pub(super) fn check_snapshot(&self, snapshot: &Snapshot) -> Result<Tree> {
        model::validate(snapshot, self.job, self.id)?;
        ensure!(
            digest(&serde_json::to_vec(snapshot)?) == self.index,
            "different transfer index"
        );
        let tree = check::expected_tree(snapshot);
        self.check_tree(&tree)?;
        Ok(tree)
    }
}
