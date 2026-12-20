//! Canonical, bounded R6 v1. The R3 ticket checksum alone does not authenticate
//! the operator's choice. A dedicated secret authenticates the complete selection.
use super::{
    super::{delivery, report},
    Problem, Verified,
};
use crate::backup::transfer;
use serde::{Deserialize, Serialize};

/// The on-disk format version, independent of restic and the ticket grammar.
pub(super) const VERSION: u8 = 1;
/// Reject larger files before allocating or parsing their contents.
pub(super) const MAX_BYTES: usize = 2048;
/// Separate this MAC from every other use of keyed BLAKE3.
const DOMAIN: &str = "RPool restic recovery selection";

/// All fields are mandatory. Never deserialize settings or a general report.
#[derive(clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    /// Independently trusted R4 pool name, case sensitive.
    #[arg(long)]
    pub(super) pool: String,
    /// Full trusted restic snapshot ID, never a prefix or latest.
    #[arg(long)]
    pub(super) snapshot: String,
    /// Original trusted R4 transfer ticket, not a provider-supplied replacement.
    #[arg(long)]
    pub(super) ticket: String,
    /// Full independently retained RPool archive ID for that transfer.
    #[arg(long)]
    pub(super) archive: String,
}

/// Only compact, byte-canonical JSON is accepted; no extensions or alternate
/// spellings that could be interpreted differently by another reader.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    /// Fail closed on unknown versions, including ones with an otherwise valid tag.
    version: u8,
    /// Untrusted until both the MAC and the R4 bindings have been checked.
    selection: Selection,
    /// All 32 bytes, lowercase hex.
    mac: String,
}

impl Selection {
    /// Bound the CLI inputs too, before serializing them or computing a MAC.
    fn validate(&self) -> Result<(), Problem> {
        if self.pool.len() > 255
            || self.pool.ends_with('.')
            || crate::pool::validate_pool_name(&self.pool).is_err()
            || !report::object_id(&self.snapshot)
            || self.archive.len() > 128
            || self.ticket.len() > 512
        {
            return Err(Problem::Consent);
        }
        let (archive, bound) =
            transfer::describe_for_pool(&self.ticket, &self.pool).map_err(|_| Problem::Consent)?;
        if archive != self.archive || bound != delivery::binding(&self.snapshot) {
            return Err(Problem::Consent);
        }
        Ok(())
    }

    /// Delimit every field with a fixed JSON schema, including the domain and
    /// version; no dependence on map ordering, whitespace or platform paths.
    fn tag(&self, key: &[u8; 32], version: u8) -> Result<blake3::Hash, Problem> {
        let payload = serde_json::to_vec(&(DOMAIN, version, self)).map_err(|_| Problem::Output)?;
        Ok(blake3::keyed_hash(key, &payload))
    }

    /// Project only the validated fields for the two existing engines.
    fn verified(self) -> Verified {
        Verified {
            pool: self.pool,
            snapshot: self.snapshot,
            ticket: self.ticket,
            archive: self.archive,
        }
    }
}

/// Seal only an internally consistent trusted selection, never arbitrary JSON.
pub(super) fn encode(selection: Selection, key: &[u8; 32]) -> Result<(Vec<u8>, Verified), Problem> {
    selection.validate()?;
    let record = Record {
        version: VERSION,
        mac: selection.tag(key, VERSION)?.to_hex().to_string(),
        selection,
    };
    let bytes = serde_json::to_vec(&record).map_err(|_| Problem::Output)?;
    if bytes.len() > MAX_BYTES {
        return Err(Problem::Limit);
    }
    Ok((bytes, record.selection.verified()))
}

/// Keep parse errors, attacker-controlled data and tag mismatch details private.
pub(super) fn decode(bytes: &[u8], key: &[u8; 32]) -> Result<Verified, Problem> {
    if bytes.len() > MAX_BYTES {
        return Err(Problem::Limit);
    }
    let record: Record = serde_json::from_slice(bytes).map_err(|_| Problem::Output)?;
    if record.version != VERSION
        || record.mac.bytes().any(|b| b.is_ascii_uppercase())
        || serde_json::to_vec(&record).map_err(|_| Problem::Output)? != bytes
    {
        return Err(Problem::Output);
    }
    let tag = blake3::Hash::from_hex(&record.mac).map_err(|_| Problem::Output)?;
    // Hash equality uses BLAKE3's constant-time comparison, not String equality.
    if tag != record.selection.tag(key, record.version)? {
        return Err(Problem::Consent);
    }
    record.selection.validate()?;
    Ok(record.selection.verified())
}
