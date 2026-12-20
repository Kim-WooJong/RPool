//! "Is it delivered?" is three different questions plus one unknown. This
//! module names them separately for the CLI text and the additive `delivery`
//! object of `rpool mount monitor --json`; no number here is a sum of them.
//!
//! 1. file data awaiting upload: sealed write/delete intents of this PC
//!    (`queue`);
//! 2. events awaiting publication: local events/folder records not yet in the
//!    published set (`publication.unpublished`). A metadata-only move has no file
//!    data at all, so (1) can be zero while (2) is not;
//! 3. peer receipt: RPool has no acknowledgement from other PCs, so this is
//!    always unknown. No field anywhere may be read as "peers have it".
use super::format::duration;
use super::model::{Backlog, NetStatus};
use super::observation::NamespaceBusy;
use crate::presentation::format_bytes;
use serde::Serialize;

/// How current the figures are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Sampling {
    /// The newest valid status; its figures are `age_seconds` old.
    Sampled {
        /// Seconds since that status was written.
        age_seconds: u64,
    },
    /// The mount's namespace is locked by a writer. Figures are held from an
    /// older sample (if any) and are not a current observation.
    Busy {
        /// First tick of this busy period, Unix seconds.
        busy_since_unix: u64,
        /// Seconds the namespace has been unreadable.
        busy_seconds: u64,
        /// Age of the held figures; `None` when nothing was ever published.
        held_age_seconds: Option<u64>,
    },
    /// No live, matching status: starting, stale, unreadable or stopped.
    Unavailable,
}

/// Sealed local intents awaiting upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct FileData {
    /// Pending writes and deletions.
    pub changes: u64,
    /// Bytes waiting for upload.
    pub bytes: u64,
}

/// Whether another PC has received anything. Only one answer exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PeerReceipt {
    /// Not tracked: there is no acknowledgement protocol.
    Unknown,
}

/// Separate delivery facts of one mount.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct DeliveryTruth {
    /// Currency of the two figures below.
    pub sampling: Sampling,
    /// `None`: unknown (no status).
    pub pending_file_data: Option<FileData>,
    /// `None`: unknown (no status, or an older mount without the counts).
    pub unpublished_events: Option<Backlog>,
    /// Always unknown.
    pub peer_receipt: PeerReceipt,
    /// What neither figure covers.
    pub not_observed: &'static [&'static str],
}

impl DeliveryTruth {
    /// `status` must already match the mount (`read_status`); `busy` is its
    /// run's live note. A note is ignored once a newer status exists.
    pub(crate) fn new(status: Option<&NetStatus>, busy: Option<&NamespaceBusy>, now: u64) -> Self {
        let busy = busy.filter(|note| {
            status.is_none_or(|s| {
                note.held_status_unix
                    .is_none_or(|held| held == s.updated_unix)
            })
        });
        let sampling = match (busy, status) {
            (Some(note), _) => Sampling::Busy {
                busy_since_unix: note.busy_since_unix,
                busy_seconds: now.saturating_sub(note.busy_since_unix),
                held_age_seconds: status.map(|s| now.saturating_sub(s.updated_unix)),
            },
            (None, Some(s)) => Sampling::Sampled {
                age_seconds: now.saturating_sub(s.updated_unix),
            },
            (None, None) => Sampling::Unavailable,
        };
        Self {
            sampling,
            pending_file_data: status.map(|s| FileData {
                changes: s.queue.pending_files,
                bytes: s.queue.pending_bytes,
            }),
            unpublished_events: status
                .and_then(|s| s.publication.as_ref())
                .map(|p| p.unpublished),
            peer_receipt: PeerReceipt::Unknown,
            not_observed: &["open_writes", "os_webdav_cache"],
        }
    }

    /// Indented CLI lines, each ending in a newline.
    pub(crate) fn cli_lines(&self) -> String {
        let mut out = String::new();
        out.push_str(&match &self.sampling {
            Sampling::Sampled { age_seconds } => {
                format!(
                    "  delivery view: namespace sampled {} ago\n",
                    duration(*age_seconds)
                )
            }
            Sampling::Busy {
                busy_seconds,
                held_age_seconds,
                ..
            } => format!(
                "  delivery view: NAMESPACE BUSY for {}; {}\n",
                duration(*busy_seconds),
                match held_age_seconds {
                    Some(age) => format!(
                        "figures below are held from {} ago, not current",
                        duration(*age)
                    ),
                    None => "no earlier figures exist within the freshness window".to_owned(),
                }
            ),
            Sampling::Unavailable => "  delivery view: no current namespace sample\n".to_owned(),
        });
        out.push_str(&match self.pending_file_data {
            Some(data) => format!(
                "  file data awaiting upload: {} change(s) / {} (sealed writes and deletions only; open writes and OS/WebDAV caches not counted)\n",
                data.changes,
                format_bytes(data.bytes)
            ),
            None => "  file data awaiting upload: unknown\n".to_owned(),
        });
        out.push_str(&match self.unpublished_events {
            Some(b) => format!(
                "  events awaiting publication: {} file, {} folder (counted apart from file data; a metadata-only move needs no file upload)\n",
                b.file_changes, b.folder_changes
            ),
            None => "  events awaiting publication: unknown\n".to_owned(),
        });
        out.push_str("  peer receipt: unknown (RPool has no acknowledgement from other PCs)\n");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::model::{Publication, QueueStatus, STATUS_VERSION};

    fn status(updated: u64, pending: u64, unpublished: Option<Backlog>) -> NetStatus {
        NetStatus {
            version: STATUS_VERSION,
            pool: "p".into(),
            updated_unix: updated,
            uptime_seconds: 1,
            remotes: vec![],
            queue: QueueStatus {
                pending_files: pending,
                pending_bytes: pending * 10,
                oldest_pending_unix: None,
                items: None,
            },
            publication: unpublished.map(|unpublished| Publication {
                mount_id: "run-1".into(),
                control_key: None,
                unpublished,
            }),
            reception: None,
            phase_timing: None,
            performance: None,
            last_sync_unix: None,
            alerts: vec![],
        }
    }

    fn note(since: u64, updated: u64, held: Option<u64>) -> NamespaceBusy {
        NamespaceBusy {
            version: super::super::observation::BUSY_VERSION,
            mount_id: "run-1".into(),
            updated_unix: updated,
            busy_since_unix: since,
            held_status_unix: held,
        }
    }

    #[test]
    fn empty_file_queue_with_unpublished_folder_move_and_peer_receipt_unknown() {
        let moved = Backlog {
            file_changes: 0,
            folder_changes: 1,
        };
        let truth = DeliveryTruth::new(Some(&status(100, 0, Some(moved))), None, 102);
        assert_eq!(truth.sampling, Sampling::Sampled { age_seconds: 2 });
        assert_eq!(
            truth.pending_file_data,
            Some(FileData {
                changes: 0,
                bytes: 0
            })
        );
        assert_eq!(truth.unpublished_events, Some(moved));
        let json = serde_json::to_value(&truth).unwrap();
        assert_eq!(json["peer_receipt"], "unknown");
        assert_eq!(json["sampling"]["state"], "sampled");
        assert_eq!(json["pending_file_data"]["changes"], 0);
        assert_eq!(json["unpublished_events"]["folder_changes"], 1);
        assert_eq!(json["not_observed"][0], "open_writes");
        let text = truth.cli_lines();
        assert!(
            text.contains("file data awaiting upload: 0 change(s)"),
            "{text}"
        );
        assert!(
            text.contains("events awaiting publication: 0 file, 1 folder"),
            "{text}"
        );
        assert!(text.contains("peer receipt: unknown"), "{text}");
    }

    #[test]
    fn all_zero_counts_never_claim_peer_delivery() {
        let truth = DeliveryTruth::new(Some(&status(100, 0, Some(Backlog::default()))), None, 100);
        assert_eq!(truth.peer_receipt, PeerReceipt::Unknown);
        let text = truth.cli_lines();
        assert!(text.contains("peer receipt: unknown"), "{text}");
        assert!(!text.to_lowercase().contains("delivered"), "{text}");
    }

    #[test]
    fn legacy_status_has_unknown_events_not_zero() {
        let truth = DeliveryTruth::new(Some(&status(100, 2, None)), None, 100);
        assert_eq!(truth.unpublished_events, None);
        assert!(truth
            .cli_lines()
            .contains("events awaiting publication: unknown"));
        assert_eq!(
            serde_json::to_value(&truth).unwrap()["unpublished_events"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn busy_marks_held_figures_as_not_current_and_ends_with_a_newer_status() {
        let held = status(100, 0, Some(Backlog::default()));
        let busy = note(101, 106, Some(100));
        let truth = DeliveryTruth::new(Some(&held), Some(&busy), 107);
        assert_eq!(
            truth.sampling,
            Sampling::Busy {
                busy_since_unix: 101,
                busy_seconds: 6,
                held_age_seconds: Some(7)
            }
        );
        let text = truth.cli_lines();
        assert!(text.contains("NAMESPACE BUSY for 6s"), "{text}");
        assert!(text.contains("held from 7s ago, not current"), "{text}");
        // Recovery wrote a newer status; the leftover note must not mask it.
        let recovered = status(108, 0, Some(Backlog::default()));
        assert_eq!(
            DeliveryTruth::new(Some(&recovered), Some(&busy), 108).sampling,
            Sampling::Sampled { age_seconds: 0 }
        );
    }

    #[test]
    fn busy_without_any_status_has_no_figures_and_no_status_is_unavailable() {
        let truth = DeliveryTruth::new(None, Some(&note(100, 100, None)), 101);
        assert!(matches!(
            truth.sampling,
            Sampling::Busy {
                held_age_seconds: None,
                ..
            }
        ));
        assert_eq!(truth.pending_file_data, None);
        assert_eq!(truth.unpublished_events, None);
        assert!(truth.cli_lines().contains("no earlier figures exist"));
        let none = DeliveryTruth::new(None, None, 101);
        assert_eq!(none.sampling, Sampling::Unavailable);
        assert!(none
            .cli_lines()
            .contains("file data awaiting upload: unknown"));
        assert!(none.cli_lines().contains("peer receipt: unknown"));
    }
}
