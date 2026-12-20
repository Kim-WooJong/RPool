//! Human text of `rpool mount monitor` (the GUI Monitoring page shows the
//! same fields).
use super::model::{Alert, AlertKind, MountEntry, NetStatus};
use crate::presentation::format_bytes;

/// Compact duration: `45s`, `3m05s`, `2h07m`, `1d03h`; also used by the GUI.
pub(crate) fn duration(seconds: u64) -> String {
    let (d, h, m, s) = (
        seconds / 86_400,
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
    );
    if d > 0 {
        format!("{d}d{h:02}h")
    } else if h > 0 {
        format!("{h}h{m:02}m")
    } else if m > 0 {
        format!("{m}m{s:02}s")
    } else {
        format!("{s}s")
    }
}

/// An absolute clock with an explicit zone, shared by CLI and GUI. No system
/// timezone subprocess or locale-dependent formatting on the UI thread.
pub(crate) fn retry_time(unix: u64) -> String {
    let (year, month, day) = super::history::civil_from_days((unix / 86_400) as i64);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        unix / 3600 % 24, unix / 60 % 60, unix % 60
    )
}

/// `<duration> ago`, or `never` for `None`.
fn ago(at: Option<u64>, now: u64) -> String {
    match at {
        Some(at) => format!("{} ago", duration(now.saturating_sub(at))),
        None => "never".into(),
    }
}

/// Bytes per second as `<size>/s` (negative clamps to 0).
pub(crate) fn rate(bytes_per_second: f64) -> String {
    format!(
        "{}/s",
        format_bytes(bytes_per_second.max(0.0).round() as u64)
    )
}

/// Upper-case tag of an alert kind.
fn alert_label(kind: AlertKind) -> &'static str {
    match kind {
        AlertKind::Stalled => "STALLED",
        AlertKind::Errors => "ERRORS",
        AlertKind::Unreachable => "UNREACHABLE",
        AlertKind::MetadataGrowing => "METADATA",
        AlertKind::UploadLimit => "UPLOAD LIMIT",
        AlertKind::StorageFull => "STORAGE FULL",
        AlertKind::NoUploadSpace => "NO UPLOAD SPACE",
    }
}

/// One indented alert line with its age.
fn alert_line(alert: &Alert, now: u64) -> String {
    format!(
        "  [{}] {} (since {})",
        alert_label(alert.kind),
        alert.message,
        ago(Some(alert.since_unix), now)
    )
}

/// One mount: header, queue, alerts and the per-remote table.
#[cfg(test)]
pub(crate) fn mount(entry: &MountEntry, status: Option<&NetStatus>, now: u64) -> String {
    mount_observed(entry, status, None, now)
}

/// [`mount`] plus the run's live namespace-busy note, if it has one.
pub(crate) fn mount_observed(
    entry: &MountEntry,
    status: Option<&NetStatus>,
    busy: Option<&super::observation::NamespaceBusy>,
    now: u64,
) -> String {
    let mut out = format!(
        "Pool {}  at {}  ({}, pid {})\n",
        entry.pool, entry.mountpoint, entry.frontend, entry.pid
    );
    let Some(status) = status else {
        out.push_str(&format!(
            "  started {}; no live status (starting, stale, unreadable or mismatched sample)\n",
            ago(Some(entry.started_unix), now)
        ));
        out.push_str(&super::truth::DeliveryTruth::new(None, busy, now).cli_lines());
        return out;
    };
    let queue = &status.queue;
    out.push_str(&format!(
        "  uptime {}  queue {} change(s) / {}{}  last uploader pass {}\n",
        duration(status.uptime_seconds),
        queue.pending_files,
        format_bytes(queue.pending_bytes),
        queue
            .oldest_pending_unix
            .map(|at| format!(" (oldest {})", ago(Some(at), now)))
            .unwrap_or_default(),
        ago(status.last_sync_unix, now),
    ));
    match &status.publication {
        Some(p) => out.push_str(&format!(
            "  local changes awaiting remote publication: {} file change(s), {} folder change(s); other PCs not checked\n",
            p.unpublished.file_changes, p.unpublished.folder_changes
        )),
        None => out.push_str("  remote publication status unavailable; other PCs not checked\n"),
    }
    out.push_str(&super::truth::DeliveryTruth::new(Some(status), busy, now).cli_lines());
    match &status.reception {
        None => out.push_str("  incoming metadata: unavailable\n"),
        Some(pull) => {
            let age = ago(pull.last_success_unix.filter(|t| *t <= now), now);
            out.push_str(&format!("  incoming metadata: last complete refresh {age}; interval {}s", pull.interval_seconds));
            if let Some(start) = pull.in_progress_since_unix {
                out.push_str(&format!("; checking since {}", ago(Some(start), now)));
            }
            if pull.stale(now) {
                out.push_str("; WARNING: file list may be out of date");
            }
            out.push('\n');
            if let Some(failure) = &pull.failure {
                let latest = if failure.partial { "partial" } else { "failed" };
                out.push_str(&format!("  {} incomplete refresh(es) since {}; latest {latest}\n", failure.consecutive, ago(Some(failure.since_unix), now)));
                for issue in &failure.issues {
                    if !pull.read_waits.iter().any(|w| w.issue == *issue && w.not_before_unix > now) {
                        let location = issue.location(&status.remotes).unwrap_or_else(|| "unassigned".into());
                        out.push_str(&format!("    {location}: {}\n", issue.cause.description()));
                    }
                }
            }
            for wait in pull.read_waits.iter().filter(|w| w.not_before_unix > now) {
                let location = wait.issue.location(&status.remotes).unwrap_or_else(|| "unassigned".into());
                out.push_str(&format!("    {location}: {}; automatic read paused until {}\n",
                    wait.issue.cause.description(), retry_time(wait.not_before_unix)));
            }
            if let Some(t) = pull.next_retry_unix.filter(|&t| t > now) {
                out.push_str(&format!("  earliest automatic refresh retry: {} (in {})\n",
                    retry_time(t), duration(t - now)));
            }
        }
    }
    out.push_str(&super::phase::cli_text(status.phase_timing.as_ref()));
    if let Some(p) = &status.performance {
        let ms = |v: Option<u64>| v.map_or_else(|| "-".to_string(), |us| format!("{:.2}ms", us as f64 / 1_000.0));
        out.push_str(&format!(
            "  cloud reads ok/failed {}/{}  {}  p50/p95 {}/{} (n={}, last 60s)\n",
            p.reads, p.read_errors, p.bytes_per_second.map_or_else(|| "-".into(), rate),
            ms(p.read_latency.p50_us), ms(p.read_latency.p95_us), p.read_latency.samples,
        ));
        out.push_str(&format!(
            "  shard cache hits/misses {}/{}  prefetch started/used/failed {}/{}/{}  recovery ok/failed {}/{}  smart={} direct={}\n",
            p.cache_hits, p.cache_misses, p.prefetch_started, p.prefetch_used, p.prefetch_failed,
            p.recoveries, p.recovery_errors, p.smart, p.direct,
        ));
        if let Some(choice) = p.last_choice {
            out.push_str(&format!(
                "  last selection: storage {} of {} candidates ({:?}, {} ago; not a receipt)\n",
                choice.storage, choice.candidates, choice.reason,
                duration(choice.age_secs.saturating_add(now.saturating_sub(status.updated_unix))),
            ));
        }
        for row in p.stores.iter().filter(|row| row.route.is_some()) {
            out.push_str(&format!(
                "  storage {}  {:?}  verified/failed {}/{}  full-shard p50/p95 {}/{} (n={})  active {}  cooldown {}s\n",
                row.storage, row.route.unwrap_or(super::performance::Route::Rclone), row.verified, row.failed,
                ms(row.latency.p50_us), ms(row.latency.p95_us), row.latency.samples, row.active, row.cooldown_secs,
            ));
        }
    }
    out.push_str("  open writes and OS/WebDAV caches not checked\n");
    if status.alerts.is_empty() {
        out.push_str("  other alerts: none\n");
    } else {
        for alert in &status.alerts {
            out.push_str(&alert_line(alert, now));
            out.push('\n');
        }
    }
    let header = [
        "REMOTE",
        "BACKEND",
        "UP 10s",
        "DOWN 10s",
        "SENT",
        "ACKED",
        "VERIFIED",
        "RECEIVED",
        "ACTIVE",
        "OK/FAIL/RETRY",
        "LAST ERROR",
    ];
    let mut rows: Vec<Vec<String>> = vec![header.iter().map(|h| (*h).to_owned()).collect()];
    for r in &status.remotes {
        rows.push(vec![
            r.remote.clone(),
            r.backend.clone().unwrap_or_else(|| "-".into()),
            rate(r.upload_rate_10s),
            rate(r.download_rate_10s),
            format_bytes(r.sent_bytes),
            format_bytes(r.acked_bytes),
            format_bytes(r.verified_bytes),
            format_bytes(r.received_bytes),
            format!("{}↑ {}↓", r.active_uploads, r.active_downloads),
            format!("{}/{}/{}", r.ok_ops, r.failed_ops, r.retries),
            match (&r.last_error, r.last_error_unix) {
                (Some(error), at) => format!("{error} ({})", ago(at, now)),
                (None, _) => "-".into(),
            },
        ]);
    }
    let columns = header.len();
    let widths: Vec<usize> = (0..columns)
        .map(|c| {
            rows.iter()
                .map(|row| row[c].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for row in rows {
        let mut line = String::from(" ");
        for (c, cell) in row.iter().enumerate() {
            line.push_str(if c == 0 { " " } else { "  " });
            if c + 1 == columns {
                line.push_str(cell);
            } else {
                line.push_str(cell);
                line.push_str(&" ".repeat(widths[c] - cell.chars().count()));
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::model::{QueueStatus, RemoteTraffic, STATUS_VERSION};

    #[test]
    fn durations_and_rates_are_compact() {
        assert_eq!(duration(5), "5s");
        assert_eq!(duration(65), "1m05s");
        assert_eq!(duration(3_725), "1h02m");
        assert_eq!(duration(90_000), "1d01h");
        assert_eq!(rate(1536.0), "1.50 KiB/s");
        assert_eq!(rate(-1.0), "0 B/s");
    }

    #[test]
    fn mount_text_shows_header_queue_alerts_and_remote_table() {
        let entry = MountEntry {
            id: "ab".into(),
            pool: "main".into(),
            workspace: "/w".into(),
            mountpoint: "/mnt/main".into(),
            frontend: "dav".into(),
            pid: 42,
            started_unix: 900,
            process_identity: None,
        };
        assert!(mount(&entry, None, 1000).contains("no live status"));
        let status = NetStatus {
            version: STATUS_VERSION,
            pool: "main".into(),
            updated_unix: 1000,
            uptime_seconds: 3_725,
            remotes: vec![RemoteTraffic {
                remote: "dropbox_1_crypt:".into(),
                backend: Some("dropbox".into()),
                sent_bytes: 2 * 1024 * 1024,
                acked_bytes: 1024 * 1024,
                verified_bytes: 1024 * 1024,
                received_bytes: 10,
                upload_rate_1s: 0.0,
                upload_rate_10s: 2048.0,
                download_rate_1s: 0.0,
                download_rate_10s: 0.0,
                active_uploads: 1,
                active_downloads: 0,
                ok_ops: 7,
                failed_ops: 2,
                retries: 1,
                last_ok_unix: Some(990),
                last_error: Some("rclone timed out".into()),
                last_error_unix: Some(970),
                last_upload_error: None,
                last_upload_error_unix: None,
                last_upload_storage_full: false,
                capacity_no_space_unix: None,
            }],
            queue: QueueStatus {
                pending_files: 3,
                pending_bytes: 2048,
                oldest_pending_unix: Some(700),
                items: None,
            },
            publication: None,
            reception: None,
            phase_timing: None,
            performance: None,
            last_sync_unix: Some(940),
            alerts: vec![Alert {
                kind: AlertKind::Errors,
                remote: Some("dropbox_1_crypt:".into()),
                since_unix: 970,
                message: "dropbox_1_crypt: operations failed recently".into(),
            }],
        };
        let text = mount(&entry, Some(&status), 1000);
        let expected = [
            "Pool main  at /mnt/main  (dav, pid 42)",
            "uptime 1h02m  queue 3 change(s) / 2.00 KiB (oldest 5m00s ago)  last uploader pass 1m00s ago",
            "remote publication status unavailable; other PCs not checked",
            "open writes and OS/WebDAV caches not checked",
            "[ERRORS] dropbox_1_crypt: operations failed recently (since 30s ago)",
            "REMOTE",
            "dropbox_1_crypt:  dropbox  2.00 KiB/s  0 B/s     2.00 MiB  1.00 MiB  1.00 MiB  10 B",
            "1↑ 0↓   7/2/1          rclone timed out (30s ago)",
        ];
        for part in expected {
            assert!(text.contains(part), "missing {part:?} in\n{text}");
        }
        let mut modern = status;
        modern.queue = QueueStatus::default();
        modern.publication = Some(crate::monitor::model::Publication {
            mount_id: entry.id.clone(),
            control_key: None,
            unpublished: crate::monitor::model::Backlog {
                file_changes: 1,
                folder_changes: 2,
            },
        });
        let text = mount(&entry, Some(&modern), 1000);
        assert!(text.contains("queue 0 change(s) / 0 B"));
        assert!(text.contains("awaiting remote publication: 1 file change(s), 2 folder change(s); other PCs not checked"));
    }
}
