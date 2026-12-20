//! TEST-ONLY laboratory (compiled only through `#[cfg(test)] mod
//! move_bundle_lab;` in `mount/mod.rs`): one same-pool directory move bound
//! by an immutable, bounded inventory; an opt-in receiver that applies the
//! whole bundle in one durable namespace transition or nothing; and receipts
//! per named receiving device that the sender classifies.
//!
//! Nothing here changes the pool wire format, metadata paths, publication,
//! pull or any default reader. Nothing is published automatically and nothing
//! touches a network: deliveries and receipts are values handed over
//! explicitly by the tests. Limits: `docs/MOVE_BUNDLE_LAB.md`.
use crate::mount::metadata_limits::RECORD_BYTES_MAX;
use crate::prelude::*;

mod inventory;
mod receipt;
mod receiver;
mod sender;

mod harness;
mod scale;
mod tests;

/// Lab bounds, well below `MAX_MOVE_MEMBERS`; a larger move is refused whole.
const MAX_FILES: usize = 8192;
const MAX_FOLDERS: usize = 8192;
const MAX_RECEIVERS: usize = 32;
const MAX_DEPENDENCIES: usize = 4 * (MAX_FILES + MAX_FOLDERS);
/// One inventory, two events per file, one record per folder, plus repeats.
const MAX_OBJECTS: usize = 2 * (1 + 2 * MAX_FILES + MAX_FOLDERS);
const MAX_DELIVERY_BYTES: usize = 64 * 1024 * 1024;
/// Earlier operations the sender still recognizes as stale.
const MAX_HISTORY: usize = 64;

/// Which immutable object a delivered item claims to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Inventory,
    Event,
    Folder,
}

/// One untrusted delivered object: claimed kind, claimed id, raw bytes.
#[derive(Debug, Clone)]
struct Object {
    kind: Kind,
    id: String,
    bytes: Vec<u8>,
}

fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn digest<T: Serialize>(value: &T) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(value)?)
        .to_hex()
        .to_string())
}

/// Parses a lab record only from its canonical encoding, so one id has
/// exactly one byte representation. Returns the BLAKE3 of the bytes.
fn canonical<T: Serialize + serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<(String, T)> {
    anyhow::ensure!(
        bytes.len() <= RECORD_BYTES_MAX,
        "lab record exceeds the metadata record bound"
    );
    let value: T = serde_json::from_slice(bytes)?;
    anyhow::ensure!(
        serde_json::to_vec(&value)? == bytes,
        "lab record is not canonical"
    );
    Ok((blake3::hash(bytes).to_hex().to_string(), value))
}

/// `path` is a strict descendant of `parent` (exact spelling).
fn below(path: &str, parent: &str) -> bool {
    path.strip_prefix(parent)
        .is_some_and(|suffix| suffix.starts_with('/'))
}

/// `path` is `root` or below it (exact spelling).
fn within(path: &str, root: &str) -> bool {
    path == root || below(path, root)
}
