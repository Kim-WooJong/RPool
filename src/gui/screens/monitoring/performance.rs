//! Current numeric-only read telemetry. The parent card checks status freshness
//! and mount identity before calling this view.
use super::{caption, chart, format, view_model::NetworkTotals, wrapped};
use crate::gui::i18n::{tr, trf};
use crate::gui::widgets::{status_badge, StatusTone};
use crate::monitor::model::NetStatus;
use crate::monitor::performance::{Latency, Reason, Route, Snapshot, Store};
use eframe::egui;

pub(super) fn show(
    ui: &mut egui::Ui,
    status: &NetStatus,
    now_unix: u64,
    trend: &super::ring::Ring,
) {
    network(ui, status);
    if trend.len() > 1 && !status.remotes.is_empty() {
        chart::sparkline(ui, Some(trend), now_unix);
        caption(ui, tr("10 s average · last 10 minutes"));
    }
    ui.separator();
    let Some(snapshot) = &status.performance else {
        caption(ui, tr("Read performance is not supported by this mount."));
        return;
    };
    cloud_reads(ui, snapshot);
    ui.separator();
    cache_and_recovery(ui, snapshot);
    ui.separator();
    selection(ui, snapshot, now_unix.saturating_sub(status.updated_unix));
    ui.separator();
    verification(ui, snapshot, now_unix.saturating_sub(status.updated_unix));
}

fn network(ui: &mut egui::Ui, status: &NetStatus) {
    ui.strong(tr("Network transfers"));
    if status.remotes.is_empty() {
        caption(ui, tr("Not measured yet"));
        return;
    }
    let totals = NetworkTotals::from_remotes(&status.remotes);
    let (up, down) = chart::colors(ui);
    for (label, sent, received) in [
        (tr("1 s average"), totals.upload_1s, totals.download_1s),
        (tr("10 s average"), totals.upload_10s, totals.download_10s),
    ] {
        ui.horizontal_wrapped(|ui| {
            ui.label(label);
            ui.colored_label(up, format!("↑ {}", format::rate(sent)))
                .on_hover_text(tr("Upload rate"));
            ui.colored_label(down, format!("↓ {}", format::rate(received)))
                .on_hover_text(tr("Download rate"));
        });
    }
    caption(
        ui,
        trf(
            "{up} uploads and {down} downloads running",
            &[
                ("up", &totals.active_uploads),
                ("down", &totals.active_downloads),
            ],
        ),
    );
    caption(
        ui,
        trf(
            "{failed} network operations failed · {retries} retries",
            &[("failed", &totals.failed), ("retries", &totals.retries)],
        ),
    );
}

fn cloud_reads(ui: &mut egui::Ui, snapshot: &Snapshot) {
    ui.strong(tr("Successful cloud reads"));
    ui.horizontal_wrapped(|ui| {
        ui.strong(latency(&snapshot.read_latency));
        let iops = measured(snapshot.reads_per_second, |v| format!("{v:.1}"));
        let throughput = measured(snapshot.bytes_per_second, format::rate);
        ui.label(trf("Read IOPS: {iops}", &[("iops", &iops)]));
        ui.label(trf("Read throughput: {rate}", &[("rate", &throughput)]));
    });
    caption(
        ui,
        tr("Latency uses up to 128 successful samples from the last 60 seconds. Read metrics are not network transfer rates."),
    );
    caption(
        ui,
        trf(
            "{ok} successful reads ({bytes}) · {failed} failed reads",
            &[
                ("ok", &snapshot.reads),
                ("bytes", &format::bytes(snapshot.read_bytes)),
                ("failed", &snapshot.read_errors),
            ],
        ),
    );
}

fn cache_and_recovery(ui: &mut egui::Ui, snapshot: &Snapshot) {
    ui.strong(tr("Cache, prefetch and recovery"));
    wrapped(
        ui,
        trf(
            "Shard cache: {hits} hits · {misses} misses",
            &[
                ("hits", &snapshot.cache_hits),
                ("misses", &snapshot.cache_misses),
            ],
        ),
    );
    let lookups = snapshot.cache_hits as f64 + snapshot.cache_misses as f64;
    if lookups > 0.0 {
        let fraction = (snapshot.cache_hits as f64 / lookups) as f32;
        ui.add(
            egui::ProgressBar::new(fraction)
                .desired_width(ui.available_width().min(136.0))
                .show_percentage(),
        )
        .on_hover_text(tr("Shard cache hit rate"));
    }
    wrapped(
        ui,
        trf(
            "Prefetch: {started} started · {used} whole shards first used · {failed} failed",
            &[
                ("started", &snapshot.prefetch_started),
                ("used", &snapshot.prefetch_used),
                ("failed", &snapshot.prefetch_failed),
            ],
        ),
    );
    caption(
        ui,
        trf(
            "Successfully prefetched shards: {bytes} total · lookahead: {shards} shards / {chunks} chunks",
            &[
                ("bytes", &format::bytes(snapshot.prefetch_bytes)),
                ("shards", &snapshot.ahead_shards),
                ("chunks", &snapshot.ahead_chunks),
            ],
        ),
    );
    wrapped(
        ui,
        trf(
            "Recovery: {ok} completed · {failed} failed",
            &[
                ("ok", &snapshot.recoveries),
                ("failed", &snapshot.recovery_errors),
            ],
        ),
    );
}

fn selection(ui: &mut egui::Ui, snapshot: &Snapshot, sample_age: u64) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(tr("Read source selection"));
        if snapshot.smart {
            status_badge(ui, tr("Smart read on"), StatusTone::Info);
        } else {
            ui.label(tr("Smart read off"));
        }
    });
    caption(
        ui,
        trf(
            "{choices} selections · {switches} source switches (not successful reads)",
            &[
                ("choices", &snapshot.choices),
                ("switches", &snapshot.switches),
            ],
        ),
    );
    if let Some(choice) = snapshot.last_choice {
        let reason = match choice.reason {
            Reason::Original => tr("Original source"),
            Reason::Faster => tr("Faster source"),
            Reason::LessBusy => tr("Less busy source"),
            Reason::Cooling => tr("Avoiding a source in cooldown"),
            Reason::Retry => tr("Retry source"),
            Reason::Parity => tr("Parity source"),
        };
        let kind = if choice.parity {
            tr("Parity shard")
        } else {
            tr("Data shard")
        };
        let age = format::duration(choice.age_secs.saturating_add(sample_age));
        wrapped(
            ui,
            trf(
                "Last selection: storage {storage} · {kind} · {reason} · {count} candidates · {age} ago",
                &[
                    ("storage", &choice.storage),
                    ("kind", &kind),
                    ("reason", &reason),
                    ("count", &choice.candidates),
                    ("age", &age),
                ],
            ),
        );
    } else {
        caption(ui, tr("No read source selected yet"));
    }
}

fn verification(ui: &mut egui::Ui, snapshot: &Snapshot, sample_age: u64) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(tr("Whole-shard read and verification"));
        if snapshot.direct {
            caption(ui, tr("Direct read enabled; observed routes below"));
        }
    });
    caption(
        ui,
        tr("Whole-shard times include verification and writes to the destination."),
    );
    if snapshot.stores.is_empty() {
        caption(ui, tr("Not measured yet"));
    }
    for store in &snapshot.stores {
        storage(ui, store, sample_age);
    }
    if snapshot.untracked > 0 {
        caption(
            ui,
            trf(
                "Untracked storage observations: {count}",
                &[("count", &snapshot.untracked)],
            ),
        );
    }
}

fn storage(ui: &mut egui::Ui, store: &Store, sample_age: u64) {
    let route = match store.route {
        Some(Route::Rclone) => tr("rclone"),
        Some(Route::Local) => tr("Direct local"),
        Some(Route::Https) => tr("Direct HTTPS"),
        None => tr("Route not observed yet"),
    };
    ui.horizontal_wrapped(|ui| {
        ui.strong(trf("Storage {number}", &[("number", &store.storage)]));
        ui.label(route);
        ui.label(latency(&store.latency));
    });
    caption(
        ui,
        trf(
            "{active} active · {ok} verified · {failed} failed",
            &[
                ("active", &store.active),
                ("ok", &store.verified),
                ("failed", &store.failed),
            ],
        ),
    );
    if let Some(age) = store.last_sample_secs {
        caption(
            ui,
            trf(
                "Verified {bytes} · last result {age} ago",
                &[
                    ("bytes", &format::bytes(store.verified_bytes)),
                    ("age", &format::duration(age.saturating_add(sample_age))),
                ],
            ),
        );
    }
    if store.cooldown_secs > 0 {
        caption(
            ui,
            trf(
                "Cooldown in sample: {time}",
                &[("time", &format::duration(store.cooldown_secs))],
            ),
        );
    }
}

fn measured(value: Option<f64>, format_value: impl FnOnce(f64) -> String) -> String {
    value
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(format_value)
        .unwrap_or_else(|| tr("Not measured yet").into())
}

fn latency(latency: &Latency) -> String {
    let time = |us: Option<u64>| match us {
        Some(us) if us >= 1_000_000 => format!("{:.2} s", us as f64 / 1_000_000.0),
        Some(us) if us >= 1_000 => format!("{:.2} ms", us as f64 / 1_000.0),
        Some(us) => format!("{us} µs"),
        None => tr("Not measured yet").into(),
    };
    if latency.samples == 0 {
        return tr("Latency not measured yet").into();
    }
    trf(
        "p50 {median} · p95 {tail} · {count} samples",
        &[
            ("median", &time(latency.p50_us)),
            ("tail", &time(latency.p95_us)),
            ("count", &latency.samples),
        ],
    )
}
