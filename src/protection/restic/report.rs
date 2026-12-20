//! Validate restic 0.20 JSON before projecting it onto a narrow public schema.
//! Never deserialize a full snapshot, dump a raw record or forward a serde error.
use super::{Action, Problem, VERSION};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// A single typed result, never a native or scheduled-backup receipt.
#[derive(Serialize)]
pub(crate) struct Report {
    /// Owned by RPool; independent of the repository's format version.
    schema: &'static str,
    /// The exact external tool version reported before stdin was connected.
    pub version: String,
    /// End of the observation, in Unix seconds.
    pub checked_at: u64,
    /// Operation-specific, non-secret fields only.
    #[serde(flatten)]
    pub data: Data,
}

impl Report {
    /// Stamp only after the final identity and repository stability checks.
    pub(super) fn new(data: Data) -> Self {
        Self {
            schema: match &data {
                Data::Snapshots { .. } | Data::Preview { .. } | Data::Check { .. } => {
                    "rpool.restic.local-inspection.v1"
                }
                Data::Saved { .. } | Data::Restored { .. } => "rpool.restic.local-operation.v1",
                _ => "rpool.restic.pool-transfer.v1",
            },
            version: VERSION.to_owned(),
            checked_at: crate::utils::now_unix(),
            data,
        }
    }
}

/// The only fields allowed out of a snapshot listing.
#[derive(Deserialize, Serialize)]
pub(crate) struct Snapshot {
    /// Full repository identifier, never a prefix or a mutable latest pointer.
    pub id: String,
    /// Original RFC3339 time, including offset and available precision.
    pub time: String,
}

/// Inspection, local write, remote delivery and repository recovery stay distinct.
#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "kebab-case")]
pub(crate) enum Data {
    /// Exact snapshot identities for this observation, newest first.
    Snapshots {
        /// An empty array is distinct from an unreadable repository.
        entries: Vec<Snapshot>,
    },
    /// A check with zero reported errors and no broken packs.
    Check {
        /// Whether all packs were read, not merely the structure checked.
        read_data: bool,
        /// Advisory only; this adapter cannot invoke maintenance operations.
        suggest_prune: bool,
    },
    /// A simulated backup. No ID is ever forwarded from a dry run.
    Preview {
        /// Local input binding, not a saved snapshot ID. Empty when writes are gated.
        #[serde(skip_serializing_if = "String::is_empty")]
        approval: String,
        /// File counts from restic's chosen comparison parent.
        files_new: u64,
        /// Number of files classified as changed.
        files_changed: u64,
        /// Number of files classified as unchanged.
        files_unmodified: u64,
        /// Logical bytes of the scanned files.
        total_bytes_processed: u64,
        /// Estimated new uncompressed data and tree bytes.
        data_added: u64,
        /// Estimated packed bytes, not measured upload traffic.
        data_added_packed: u64,
    },
    /// Re-observed a new exact local snapshot after a successful capture.
    Saved {
        /// Full restic identifier.
        snapshot: String,
        /// File count checked against the source.
        files: u64,
        /// Logical bytes in those files.
        bytes: u64,
        /// New packed bytes, not pool traffic.
        data_added_packed: u64,
    },
    /// Verified files restored into a fresh private destination.
    Restored {
        /// Exact restic identifier.
        snapshot: String,
        /// Number of ordinary files.
        files: u64,
        /// Bytes in the restored files.
        bytes: u64,
    },
    /// Review and retain the ticket before any pool publication.
    PoolPlan {
        /// Independent plan pin needed for send, resume and recovery.
        ticket: String,
        /// RPool index ID, not proof of publication.
        archive: String,
        /// Designated restic ID.
        snapshot: String,
        /// All these recovery points are included, not just the selected one.
        snapshots: u64,
        /// Repository files including encrypted keys.
        files: u64,
        /// Logical size before RPool reuse and parity.
        bytes: u64,
    },
    /// Read-back of the exact repository generation through the storage engine.
    Delivered {
        /// Independently retain this pin.
        ticket: String,
        /// RPool backup index ID.
        archive: String,
        /// Required restic snapshot ID.
        snapshot: String,
        /// Whether this invocation was explicit reconciliation.
        resumed: bool,
    },
    /// The encrypted repository has been recovered, not the plaintext files.
    Recovered {
        /// RPool backup index ID.
        archive: String,
        /// Full restic recovery point checked in the recovered repository.
        snapshot: String,
    },
}

/// Validate an uncredentialed version probe. No loose substring matching.
pub(super) fn version(bytes: &[u8]) -> Result<(), Problem> {
    #[derive(Deserialize)]
    struct Version<'a> {
        message_type: &'a str,
        version: &'a str,
    }
    let v: Version<'_> = serde_json::from_slice(bytes).map_err(|_| Problem::Version)?;
    if v.message_type != "version" || v.version != VERSION {
        return Err(Problem::Version);
    }
    Ok(())
}

/// Restic's object IDs are full lower-case SHA-256 strings.
pub(super) fn object_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && !id.bytes().all(|b| b == b'0')
}

/// Reject duplicate, truncated or ambiguous snapshots, sorting by real UTC time.
fn snapshots(bytes: &[u8]) -> Result<Data, Problem> {
    let entries: Vec<Snapshot> = serde_json::from_slice(bytes).map_err(|_| Problem::Output)?;
    if entries.len() > 4096 {
        return Err(Problem::Limit);
    }
    let mut ids = BTreeSet::new();
    let mut rows = Vec::with_capacity(entries.len());
    for entry in entries {
        if !object_id(&entry.id)
            || !ids.insert(entry.id.clone())
            || entry.time.len() > 48
            || !entry.time.is_ascii()
            || entry.time.bytes().any(|b| b.is_ascii_control())
        {
            return Err(Problem::Output);
        }
        let time = DateTime::parse_from_rfc3339(&entry.time).map_err(|_| Problem::Output)?;
        rows.push((time, entry));
    }
    rows.sort_by(|(a, x), (b, y)| b.cmp(a).then_with(|| x.id.cmp(&y.id)));
    Ok(Data::Snapshots {
        entries: rows.into_iter().map(|(_, item)| item).collect(),
    })
}

/// Require a unique terminal summary. An error before or after it invalidates
/// the entire run, even if a future restic version exits successfully.
pub(super) fn summary(bytes: &[u8]) -> Result<&[u8], Problem> {
    #[derive(Deserialize)]
    struct Kind<'a> {
        message_type: &'a str,
        #[serde(default)]
        error_count: u64,
    }
    let mut result = None;
    for line in bytes
        .split(|b| *b == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|line| !line.is_empty())
    {
        if result.is_some() {
            return Err(Problem::Output);
        }
        let kind: Kind<'_> = serde_json::from_slice(line).map_err(|_| Problem::Output)?;
        if kind.error_count != 0 {
            return Err(Problem::Incomplete);
        }
        match kind.message_type {
            "status" | "verbose_status" => (),
            "summary" => result = Some(line),
            "error" | "exit_error" => return Err(Problem::Incomplete),
            _ => return Err(Problem::Output),
        }
    }
    result.ok_or(Problem::Output)
}

/// Project the result for exactly the action that produced it.
pub(super) fn decode(action: &Action, bytes: &[u8]) -> Result<Data, Problem> {
    match action {
        Action::Snapshots => snapshots(bytes),
        Action::Check { read_data } => {
            #[derive(Deserialize)]
            struct Check {
                num_errors: u64,
                broken_packs: serde_json::Value,
                suggest_repair_index: bool,
                suggest_prune: bool,
            }
            let report: Check =
                serde_json::from_slice(summary(bytes)?).map_err(|_| Problem::Output)?;
            if report.num_errors != 0
                || report.suggest_repair_index
                || !(report.broken_packs.is_null()
                    || report.broken_packs.as_array().is_some_and(Vec::is_empty))
            {
                return Err(Problem::Failed);
            }
            Ok(Data::Check {
                read_data: *read_data,
                suggest_prune: report.suggest_prune,
            })
        }
        Action::Preview { .. } => {
            #[derive(Deserialize)]
            struct Estimate {
                dry_run: bool,
                files_new: u64,
                files_changed: u64,
                files_unmodified: u64,
                total_files_processed: u64,
                total_bytes_processed: u64,
                data_added: u64,
                data_added_packed: u64,
            }
            let p: Estimate =
                serde_json::from_slice(summary(bytes)?).map_err(|_| Problem::Output)?;
            let counted = p
                .files_new
                .checked_add(p.files_changed)
                .and_then(|v| v.checked_add(p.files_unmodified));
            if !p.dry_run || counted != Some(p.total_files_processed) {
                return Err(Problem::Output);
            }
            Ok(Data::Preview {
                approval: String::new(),
                files_new: p.files_new,
                files_changed: p.files_changed,
                files_unmodified: p.files_unmodified,
                total_bytes_processed: p.total_bytes_processed,
                data_added: p.data_added,
                data_added_packed: p.data_added_packed,
            })
        }
        // A normal inspection can never parse a mutation receipt.
        _ => Err(Problem::Output),
    }
}
