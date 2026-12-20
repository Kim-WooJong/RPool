//! Established R6 v1 decoding only (restic recovery `record.rs`): compact,
//! byte-canonical JSON with a keyed BLAKE3 MAC over a fixed domain, version and
//! selection. The R3/R4 ticket rules restate `transfer::Ticket::parse` and
//! `check_pool` locally; no new format, no encoder and no extension fields.
use super::Failure;
use serde::{Deserialize, Serialize};

/// The only accepted on-disk version.
pub(super) const VERSION: u8 = 1;
/// Reject larger files before allocating or parsing their contents.
pub(super) const MAX_BYTES: usize = 2048;
/// MAC domain; must stay byte-identical to the established R6 v1 writer.
const DOMAIN: &str = "RPool restic recovery selection";
/// Snapshot commitment carried in an R4 ticket's binding field.
const BINDING: &str = "RPool restic required snapshot v1";
/// Established upper bounds on the ticket and archive fields.
const TICKET_MAX: usize = 512;
/// Established upper bound on the archive ID.
const ARCHIVE_MAX: usize = 128;

/// All fields mandatory; field order is part of the canonical encoding.
/// Deliberately no `Debug`, so the values cannot be logged by accident.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    /// Exact, case-sensitive pool label.
    pub(super) pool: String,
    /// Full restic snapshot ID.
    pub(super) snapshot: String,
    /// Original R4 transfer ticket.
    pub(super) ticket: String,
    /// RPool index ID bound by the ticket.
    pub(super) archive: String,
}

/// Field order is part of the canonical encoding.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    /// Fail closed on any other version, even with a valid tag.
    pub(super) version: u8,
    /// Untrusted until the MAC and the ticket bindings are checked.
    pub(super) selection: Selection,
    /// 32-byte tag, lowercase hex.
    pub(super) mac: String,
}

/// Lowercase BLAKE3 hex of opaque bytes (ticket checksum and pool pin).
fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Canonical lowercase 64-digit hex (as `backup::check::is_hex64`).
fn hex64(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Full lowercase restic object ID, never a prefix, `latest` or all zeros.
pub(super) fn object_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && !id.bytes().all(|b| b == b'0')
}

/// CLI and GUI use the same established limits as the authenticated selection.
pub(super) use super::super::valid_recovery_pool as pool;

/// A reserved-namespace transfer snapshot ID; returns its `r3-` job.
pub(super) fn archive_job(id: &str) -> Option<&str> {
    if id.len() > ARCHIVE_MAX {
        return None;
    }
    let job = id.strip_prefix("bki-v1-")?.rsplitn(3, '-').nth(2)?;
    crate::backup::valid_transfer_snapshot(job, id).then_some(job)
}

/// The snapshot commitment an R4 ticket must carry for this snapshot.
fn binding(snapshot: &str) -> String {
    blake3::Hash::from(blake3::derive_key(BINDING, snapshot.as_bytes()))
        .to_hex()
        .to_string()
}

/// Parse a canonical `r3v1` ticket for exactly this pool; returns its archive
/// ID and binding. Any malformed, extended or foreign ticket is rejected.
fn ticket_for_pool<'a>(raw: &'a str, pool: &str) -> Option<(&'a str, &'a str)> {
    if raw.len() > TICKET_MAX || !raw.is_ascii() {
        return None;
    }
    let (body, checksum) = raw.rsplit_once('_')?;
    if digest(body.as_bytes()) != checksum {
        return None;
    }
    let mut fields = body.strip_prefix("r3v1_")?.split('_');
    let id = fields.next()?;
    archive_job(id)?;
    // binding, pool, tree, index and local pins, in that order.
    let mut pins = [""; 5];
    for pin in &mut pins {
        *pin = fields.next().filter(|value| hex64(value))?;
    }
    if fields.next().is_some() || digest(pool.as_bytes()) != pins[1] {
        return None;
    }
    Some((id, pins[0]))
}

impl Selection {
    /// Established R6 bounds plus the exact R4 archive and snapshot bindings.
    fn validate(&self) -> Result<(), Failure> {
        if !pool(&self.pool)
            || !object_id(&self.snapshot)
            || self.archive.len() > ARCHIVE_MAX
            || self.ticket.len() > TICKET_MAX
        {
            return Err(Failure::Selection);
        }
        let Some((archive, bound)) = ticket_for_pool(&self.ticket, &self.pool) else {
            return Err(Failure::Selection);
        };
        if archive != self.archive || bound != binding(&self.snapshot) {
            return Err(Failure::Selection);
        }
        Ok(())
    }

    /// Standard keyed BLAKE3 over the fixed JSON tuple (domain, version, selection).
    pub(super) fn tag(&self, key: &[u8; 32], version: u8) -> Result<blake3::Hash, Failure> {
        let payload = serde_json::to_vec(&(DOMAIN, version, self)).map_err(|_| Failure::Format)?;
        Ok(blake3::keyed_hash(key, &payload))
    }
}

/// Authenticate first, then check the bindings. Parse errors, record contents
/// and tag details never leave this function.
pub(super) fn decode(bytes: &[u8], key: &[u8; 32]) -> Result<Selection, Failure> {
    if bytes.len() > MAX_BYTES {
        return Err(Failure::Format);
    }
    let record: Record = serde_json::from_slice(bytes).map_err(|_| Failure::Format)?;
    if record.version != VERSION
        || record.mac.bytes().any(|b| b.is_ascii_uppercase())
        || serde_json::to_vec(&record).map_err(|_| Failure::Format)? != bytes
    {
        return Err(Failure::Format);
    }
    let tag = blake3::Hash::from_hex(&record.mac).map_err(|_| Failure::Format)?;
    // `blake3::Hash` equality is constant-time; never compare hex strings.
    if tag != record.selection.tag(key, record.version)? {
        return Err(Failure::Authentication);
    }
    record.selection.validate()?;
    Ok(record.selection)
}

/// Independently supplied expectation, validated before any file is opened.
pub(super) struct Expected<'a> {
    /// Exact pool label.
    pool: &'a str,
    /// Exact archive ID.
    archive: &'a str,
    /// Exact restic snapshot ID.
    snapshot: &'a str,
}

impl<'a> Expected<'a> {
    /// All three are mandatory and must use the same grammars as the record.
    pub(super) fn new(pool: &'a str, archive: &'a str, snapshot: &'a str) -> Result<Self, Failure> {
        if !self::pool(pool) || archive_job(archive).is_none() || !object_id(snapshot) {
            return Err(Failure::Expected);
        }
        Ok(Self {
            pool,
            archive,
            snapshot,
        })
    }

    /// Exact, case-sensitive equality of every field; no prefixes or `latest`.
    pub(super) fn matches(&self, selection: &Selection) -> Result<(), Failure> {
        let same = (selection.pool == self.pool)
            & (selection.archive == self.archive)
            & (selection.snapshot == self.snapshot);
        if same {
            Ok(())
        } else {
            Err(Failure::Mismatch)
        }
    }
}
