//! Per-device receipt: issued only from a receiver namespace that was saved
//! and then reloaded. It carries ids and digests only: no path, pool name,
//! credential or key. It is integrity-bound but NOT authenticated.
use super::{canonical, hex64};
use crate::prelude::*;

pub(super) const KIND: &str = "rpool-move-bundle-lab-receipt";
/// The only evidence a receipt can carry.
pub(super) const EVIDENCE: &str = "namespace-metadata-saved-then-reloaded";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub(super) kind: String,
    pub(super) version: u32,
    pub(super) inventory: String,
    pub(super) scope: String,
    pub(super) sender_device: String,
    pub(super) receiver_device: String,
    /// Generation of the reloaded receiver namespace that showed the move.
    pub(super) receiver_generation: u64,
    pub(super) expectation: String,
    pub(super) evidence: String,
    /// Always false: no shard, archive or file byte was read or checked.
    pub(super) file_bodies_verified: bool,
}

impl Receipt {
    pub(super) fn encode(&self) -> Result<(String, Vec<u8>)> {
        let bytes = serde_json::to_vec(self)?;
        Ok((blake3::hash(&bytes).to_hex().to_string(), bytes))
    }

    /// Canonical, bounded parse of untrusted receipt bytes.
    pub(super) fn parse(bytes: &[u8]) -> Result<(String, Self)> {
        let (id, receipt): (String, Self) = canonical(bytes)?;
        anyhow::ensure!(
            receipt.kind == KIND && receipt.version == 1 && receipt.evidence == EVIDENCE,
            "unsupported lab receipt"
        );
        anyhow::ensure!(
            [
                &receipt.inventory,
                &receipt.scope,
                &receipt.sender_device,
                &receipt.receiver_device,
                &receipt.expectation,
            ]
            .iter()
            .all(|value| hex64(value)),
            "invalid receipt identity"
        );
        Ok((id, receipt))
    }
}
