//! The live part of a mount card: summary line, queue, alert banners and one
//! block per account with rates, sparkline, totals and errors.
use super::ring::Ring;
use super::view_model::{Activity, LiveView, RemoteView, activity_label};
use super::{caption, chart, wrapped};
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::gui::widgets::{StatusTone, status_badge};
use crate::monitor::model::{AlertKind, NetStatus};
use eframe::egui;
use std::collections::BTreeMap;

/// "Uploading" (green, with a pulsing dot), "Downloading" (blue) or "Idle"
/// (grey).
pub(crate) fn activity_badge(ui: &mut egui::Ui, activity: Activity) {
    let tone = match activity {
        Activity::Uploading => StatusTone::Success,
        Activity::Downloading => StatusTone::Info,
        Activity::Idle => StatusTone::Neutral,
    };
    // The dot sits left of the badge also in right-to-left header rows.
    let right_to_left = ui.layout().prefer_right_to_left();
    if right_to_left {
        status_badge(ui, activity_label(activity), tone);
    }
    if activity == Activity::Uploading {
        let (_, color) = theme::success_colors(ui.visuals().dark_mode);
        let time = ui.input(|i| i.time) as f32;
        let alpha = 0.45 + 0.55 * (0.5 + 0.5 * (time * 4.0).sin());
        let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
        ui.painter()
            .circle_filled(rect.center(), 4.0, color.gamma_multiply(alpha));
    }
    if !right_to_left {
        status_badge(ui, activity_label(activity), tone);
    }
}

/// A coloured banner: warning for a stalled queue or an upload limit, error
/// otherwise.
fn alert_banner(ui: &mut egui::Ui, kind: AlertKind, text: &str) {
    let dark = ui.visuals().dark_mode;
    let (fill, foreground) = match kind {
        AlertKind::Stalled | AlertKind::MetadataGrowing | AlertKind::UploadLimit => {
            theme::warning_colors(dark)
        }
        AlertKind::Errors
        | AlertKind::Unreachable
        | AlertKind::StorageFull
        | AlertKind::NoUploadSpace => theme::error_colors(dark),
    };
    egui::Frame::new()
        .fill(fill)
        .corner_radius(egui::CornerRadius::same(theme::CORNER_RADIUS))
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            wrapped(
                ui,
                egui::RichText::new(format!("⚠ {text}")).color(foreground),
            );
        });
    ui.add_space(4.0);
}

/// Lead with what can be checked or awaited on this PC; do not infer causes from p95.
pub(super) fn overview(ui: &mut egui::Ui, live: &LiveView, status: &NetStatus, now: u64) -> bool {
    let has_alert = |kind| live.alerts.iter().any(|(k, _)| *k == kind);
    let reception = status.reception.as_ref();
    let receiving_wait = reception.is_some_and(|r| {
        r.next_retry_unix.is_some_and(|at| at > now)
            || r.read_waits.iter().any(|w| w.not_before_unix > now)
    });
    let receiving_issue = reception.is_some_and(|r| r.stale(now) || r.failure.is_some());
    let action = if has_alert(AlertKind::StorageFull) || has_alert(AlertKind::NoUploadSpace) {
        Some(tr(
            "Check the named account’s available storage. Pending data is kept locally.",
        ))
    } else if receiving_wait {
        Some(tr(
            "Wait until the automatic read retry shown below, then check this PC’s file list status.",
        ))
    } else if has_alert(AlertKind::UploadLimit) {
        Some(tr(
            "Leave the mount running for the automatic upload retry. See the wait reported in this sample below.",
        ))
    } else if receiving_issue {
        Some(tr(
            "Check the latest list refresh and any reported cause below.",
        ))
    } else if has_alert(AlertKind::Stalled)
        || has_alert(AlertKind::Unreachable)
        || has_alert(AlertKind::Errors)
    {
        Some(tr(
            "Check the affected account’s latest error and the pending changes below.",
        ))
    } else if live.delivery.waiting == Some(true)
        || status.queue.pending_files != 0
        || status.queue.pending_bytes != 0
    {
        Some(tr(
            "Keep the mount running and check the transfer queue and remote publication separately.",
        ))
    } else {
        None
    };
    if let Some(action) = action {
        wrapped(ui, egui::RichText::new(tr("Next step")).strong());
        wrapped(ui, action);
    }
    wrapped(
        ui,
        egui::RichText::new(tr("Waiting and publication")).strong(),
    );
    wrapped(ui, &live.delivery.queue);
    wrapped(ui, &live.delivery.publication);
    caption(ui, live.delivery.guidance);
    if let Some(age) = &live.queue_oldest {
        caption(ui, age);
    }
    let show_queue = (status.queue.pending_files != 0 || status.queue.pending_bytes != 0)
        && ui
            .add(egui::Button::new(tr("View pending changes")).wrap())
            .clicked();
    caption(
        ui,
        tr("Open writes, OS/WebDAV caches and other PCs are not checked."),
    );

    if receiving_issue
        || receiving_wait
        || reception.is_some_and(|r| r.in_progress_since_unix.is_some())
    {
        wrapped(ui, egui::RichText::new(tr("File list on this PC")).strong());
        live.delivery.reception.show(ui);
    } else {
        ui.collapsing(tr("File list on this PC"), |ui| {
            live.delivery.reception.show(ui)
        });
    }
    for (kind, text) in &live.alerts {
        alert_banner(ui, *kind, text);
    }
    for account in &live.remotes {
        if let Some(detail) = &account.upload_limit {
            // The model only has a producer message; do not recalculate from prose.
            caption(
                ui,
                trf(
                    "Upload wait reported at sample time: {detail}",
                    &[("detail", detail)],
                ),
            );
        }
    }
    ui.collapsing(tr("Mount activity details"), |ui| {
        caption(ui, &live.uptime);
        caption(ui, &live.last_uploader_pass);
    });
    show_queue
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum AccountFilter {
    #[default]
    All,
    Active,
    Issues,
}

pub(super) fn remotes(
    ui: &mut egui::Ui,
    live: &LiveView,
    status: &NetStatus,
    rings: &BTreeMap<String, Ring>,
    now: u64,
) {
    wrapped(ui, egui::RichText::new(tr("Account traffic")).strong());
    if live.remotes.is_empty() {
        caption(ui, tr("No account traffic was reported in this sample."));
        return;
    }
    caption(
        ui,
        tr("Rates: 10-second average. Charts: last 10 minutes, scaled per account."),
    );
    let id = ui.make_persistent_id("live-account-filter");
    let mut filter = ui
        .ctx()
        .data_mut(|d| d.get_temp::<AccountFilter>(id).unwrap_or_default());
    ui.horizontal_wrapped(|ui| {
        for (candidate, label) in [
            (AccountFilter::All, tr("All accounts")),
            (AccountFilter::Active, tr("Transferring")),
            (AccountFilter::Issues, tr("Alerts or recorded errors")),
        ] {
            if ui
                .add(
                    egui::Button::new(label)
                        .selected(filter == candidate)
                        .wrap(),
                )
                .clicked()
            {
                filter = candidate;
            }
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(id, filter));
    ui.add_space(4.0);
    let mut visible = live
        .remotes
        .iter()
        .filter(|remote| match filter {
            AccountFilter::All => true,
            AccountFilter::Active => remote.activity != Activity::Idle,
            AccountFilter::Issues => {
                remote.last_error.is_some()
                    || status
                        .alerts
                        .iter()
                        .any(|a| a.remote.as_deref() == Some(remote.remote.as_str()))
            }
        })
        .peekable();
    if visible.peek().is_none() {
        caption(ui, tr("No accounts match this filter."));
    }
    for remote in visible {
        ui.push_id(&remote.remote, |ui| {
            remote_block(ui, remote, rings.get(&remote.remote), now);
        });
        ui.add_space(theme::SUBSECTION_GAP);
    }
}

fn remote_block(ui: &mut egui::Ui, remote: &RemoteView, ring: Option<&Ring>, now: u64) {
    let p = theme::pal(ui);
    let (up_color, down_color) = chart::colors(ui);
    theme::card(ui)
        .inner_margin(egui::Margin::same(8))
        .shadow(egui::epaint::Shadow::NONE)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            wrapped(ui, egui::RichText::new(&remote.remote).strong());
            ui.horizontal_wrapped(|ui| {
                if let Some(backend) = &remote.backend {
                    caption(ui, backend);
                }
                activity_badge(ui, remote.activity);
                if remote.upload_limit.is_some() {
                    status_badge(ui, tr("Upload limit"), StatusTone::Warning);
                }
            });
            ui.horizontal_wrapped(|ui| {
                wrapped(
                    ui,
                    egui::RichText::new(format!("↑ {}", remote.upload_rate))
                        .monospace()
                        .strong()
                        .color(up_color),
                );
                wrapped(
                    ui,
                    egui::RichText::new(format!("↓ {}", remote.download_rate))
                        .monospace()
                        .strong()
                        .color(down_color),
                );
            });
            if let Some(error) = &remote.last_error {
                wrapped(
                    ui,
                    egui::RichText::new(trf("Last recorded error: {error}", &[("error", error)]))
                        .small()
                        .color(p.danger),
                );
            }
            if ring.is_some_and(|ring| ring.len() > 1) {
                chart::sparkline(ui, ring, now);
            } else {
                caption(ui, tr("Not enough samples to draw the chart."));
            }
            ui.collapsing(tr("Account totals and operations"), |ui| {
                caption(ui, &remote.totals);
                caption(ui, &remote.transfers);
                caption(ui, &remote.ops);
                caption(ui, &remote.last_ok);
            });
        });
}
