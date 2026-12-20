//! Read-only R6 v1 compatibility check. Authenticates an existing recovery
//! record with an independent key file and then requires an exact match with
//! an independently supplied selection. Never creates a record or key and never
//! touches a pool, restic, credentials, a provider or a restore destination.
#![cfg(all(
    feature = "restic-readiness",
    any(target_os = "macos", target_os = "linux")
))]

mod files;
mod record;
#[cfg(test)]
mod tests;

use std::fmt;
use std::path::Path;

/// Fixed, value-free failure classes. Never carries a path, ID, key or ticket,
/// nor the text of any lower-level error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    /// Missing or malformed independently expected selection.
    Expected,
    /// Unsafe, unreadable, changed, linked or non-private local input.
    Input,
    /// Record and key resolve to the same file.
    Alias,
    /// Not exactly 32 raw bytes, or an obvious text/placeholder key.
    Key,
    /// Not a bounded, byte-canonical, supported R6 v1 record.
    Format,
    /// The record MAC does not verify with this key.
    Authentication,
    /// Authenticated, but the R4 ticket bindings are inconsistent.
    Selection,
    /// Authenticated and consistent, but not the expected selection.
    Mismatch,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Expected => "expected recovery selection is missing or malformed",
            Self::Input => "recovery input is not a private, stable, single-link local file",
            Self::Alias => "recovery record and key must be separate files",
            Self::Key => "recovery key file is not exactly 32 raw key bytes",
            Self::Format => "recovery record is not a canonical R6 v1 record",
            Self::Authentication => "recovery record authentication failed",
            Self::Selection => "authenticated recovery selection is inconsistent",
            Self::Mismatch => "authenticated recovery selection differs from the expected one",
        })
    }
}

impl std::error::Error for Failure {}

/// Succeeds only for an authenticated, internally consistent record whose
/// pool, archive and snapshot all equal the independently expected values.
/// Success is not evidence that the archive exists or is restorable.
pub(super) fn inspect(
    record: &Path,
    key_file: &Path,
    expected_pool: &str,
    expected_archive: &str,
    expected_snapshot: &str,
) -> anyhow::Result<()> {
    check(
        record,
        key_file,
        expected_pool,
        expected_archive,
        expected_snapshot,
    )
    .map_err(anyhow::Error::new)
}

/// Validate the expectation before any file access, then authenticate before
/// trusting any decoded field, then compare all three fields.
fn check(
    record: &Path,
    key_file: &Path,
    pool: &str,
    archive: &str,
    snapshot: &str,
) -> Result<(), Failure> {
    let expected = record::Expected::new(pool, archive, snapshot)?;
    let (key, key_id) = files::key(key_file)?;
    let (bytes, record_id) = files::read_record(record)?;
    if key_id == record_id {
        return Err(Failure::Alias);
    }
    let selection = record::decode(&bytes, &key)?;
    drop(key);
    expected.matches(&selection)
}
