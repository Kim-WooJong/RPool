//! Project only validated aggregates and local evidence, never diagnostics or tokens.
use super::{theme, tr, Query, Selection, STRICT_ROUTES};
use crate::gui::i18n::trf;
use eframe::egui;
use serde_json::Value;

/// Safe, session-only projection of a successful query.
pub(super) enum Report {
    /// Estimates only, not approval material.
    Preview {
        /// Regular files including empty files.
        files: u64,
        /// Directory entries.
        dirs: u64,
        /// Total logical file size before deduplication.
        bytes: u64,
        /// Files reusing previously stored data.
        reused: u64,
        /// Distinct new archives.
        uploads: u64,
        /// Aggregate payload of new archives.
        size: u64,
    },
    /// Current local pointer, never a remote verification.
    Journal {
        /// Closed translation key.
        state: &'static str,
        /// Canonical ID bound to the requested set, if present.
        snapshot: Option<String>,
        /// Whether to show strict CLI guidance, not authorization.
        resumable: bool,
    },
    /// Evidence of a single CLI attempt.
    Receipt {
        /// Closed translation key.
        state: &'static str,
        /// Known write operation, absent for missing records.
        operation: Option<&'static str>,
    },
}

/// Canonical lower-case protocol identifier or digest.
pub(super) fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Match the private backup model ID grammar and the selected job.
fn snapshot(value: &Value, name: &str) -> Option<String> {
    let id = value.as_str()?;
    let (time, random) = id
        .strip_prefix(&format!("bki-v1-{name}-"))?
        .split_once('-')?;
    (hex(time, 16) && hex(random, 32)).then(|| id.to_owned())
}

/// Validate operation and envelope before projecting any data.
pub(super) fn parse(bytes: &[u8], query: Query, key: &Selection) -> Option<Report> {
    let root: Value = serde_json::from_slice(bytes).ok()?;
    let op = match query {
        Query::Preview => "backup.preview",
        Query::Journal => "backup.status",
        Query::Receipt => "status",
    };
    if root["schema"] != "rpool.assistant.v1"
        || root["operation"] != op
        || root["outcome"] != "ok"
        || root["exit_code"].as_u64()? != 0
        || root["code"] != "ok"
        || root["retry"] != "none"
        || !root.get("job_id")?.is_null()
    {
        return None;
    }
    let data = root.get("data")?;
    if query == Query::Preview {
        if data["strict"].as_bool()? != STRICT_ROUTES {
            return None;
        }
        let previous = data.get("previous_snapshot")?;
        if !previous.is_null() {
            snapshot(previous, &key.name)?;
        }
        let (issued, digest) = data["confirmation_token"].as_str()?.split_once('.')?;
        let time = issued.parse::<u64>().ok()?;
        if time == 0
            || time.to_string() != issued
            || !hex(digest, 64)
            || time.checked_add(900)? != data["expires_unix"].as_u64()?
        {
            return None;
        }
        let files = data["files"].as_u64()?;
        let dirs = data["directories"].as_u64()?;
        let bytes = data["logical_bytes"].as_u64()?;
        let reused = data["reused_files"].as_u64()?;
        let uploads = data["upload_files"].as_u64()?;
        let size = data["upload_bytes"].as_u64()?;
        if reused.checked_add(uploads)? > files || size > bytes {
            return None;
        }
        return Some(Report::Preview {
            files,
            dirs,
            bytes,
            reused,
            uploads,
            size,
        });
    }
    if data["remote_verified"].as_bool()? {
        return None;
    }
    let state = data["state"].as_str()?;
    if query == Query::Journal {
        if data["scope"] != "local_journal" {
            return None;
        }
        let id = data.get("snapshot")?;
        let version = data.get("journal_version")?;
        if state == "no_evidence" && id.is_null() && version.is_null() {
            return Some(Report::Journal {
                state: "No current journal evidence",
                snapshot: None,
                resumable: false,
            });
        }
        let version = version.as_u64()?;
        if !matches!(version, 1 | 2) {
            return None;
        }
        let label = match state {
            "completed" => "Local journal: completed",
            "unfinished" => "Local journal: unfinished",
            _ => return None,
        };
        return Some(Report::Journal {
            state: label,
            snapshot: Some(snapshot(id, &key.name)?),
            resumable: STRICT_ROUTES && version == 2 && state == "unfinished",
        });
    }
    if data["job_id"].as_str()? != key.id || !hex(&key.id, 32) {
        return None;
    }
    if state == "not_found" && data.as_object()?.len() == 3 {
        return Some(Report::Receipt {
            state: "No local receipt found",
            operation: None,
        });
    }
    let operation = [
        "backup.create",
        "backup.resume",
        "backup.restore",
        "organize.apply",
    ]
    .into_iter()
    .find(|op| data["operation"] == *op)?;
    if state != "finished"
        && ["outcome", "code", "retry"]
            .iter()
            .any(|key| data.get(*key).is_some())
    {
        return None;
    }
    let label = match state {
        "in_progress" => "Local job: in progress",
        "unknown" => "Local job: outcome unknown",
        "finished" => {
            let code = data["code"].as_str()?;
            let retry = data["retry"].as_str()?;
            match data["outcome"].as_str()? {
                "ok" if code == "ok" && retry == "none" => "Local receipt: success",
                "error" => "Local receipt: error",
                "approval_required" => "Local receipt: approval required",
                "partial" => "Local receipt: partial result",
                "unknown" => "Local job: outcome unknown",
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(Report::Receipt {
        state: label,
        operation: Some(operation),
    })
}

impl Report {
    /// Display only allowlisted labels, canonical IDs and counts.
    pub(super) fn show(&self, ui: &mut egui::Ui) {
        match self {
            Self::Preview {
                files,
                dirs,
                bytes,
                reused,
                uploads,
                size,
            } => {
                ui.label(trf(
                    "{files} files · {dirs} folders · {bytes} bytes",
                    &[("files", files), ("dirs", dirs), ("bytes", bytes)],
                ));
                ui.label(trf(
                    "Reused: {reused} files · Upload: {uploads} archives ({size} bytes)",
                    &[("reused", reused), ("uploads", uploads), ("size", size)],
                ));
                theme::hint(ui, tr("To create a backup, run a fresh CLI preview with the same settings. Review it and use its confirmation only once."));
                handoff(ui);
                ui.monospace("rpool assistant backup --help");
                ui.monospace("rpool assistant backup create --help");
                return;
            }
            Self::Journal {
                state,
                snapshot,
                resumable,
            } => {
                ui.label(tr(state));
                if let Some(id) = snapshot {
                    ui.monospace(id.as_str());
                }
                if *resumable {
                    theme::hint(ui, tr("For CLI resume, verify the original source and strict routes. Pin the snapshot above with --expect-snapshot."));
                    handoff(ui);
                    ui.monospace("rpool assistant backup resume --help");
                }
            }
            Self::Receipt { state, operation } => {
                if let Some(op) = operation {
                    ui.monospace(*op);
                }
                ui.label(tr(state));
            }
        }
        theme::hint(ui, tr("Local evidence does not verify remote data. If a write response was lost, keep the job ID and do not repeat the write."));
    }
}

/// Offer help only, without constructing a replayable command.
fn handoff(ui: &mut egui::Ui) {
    theme::hint(ui, tr("Before a CLI write, save a new ID and pass it with --job-id. If the response is lost, check that ID instead of retrying."));
    ui.monospace("rpool assistant new-id");
}
