//! Result view of the capacity trend report: current free space, the 7- and
//! 30-day windows, and per-account series, with the caveats of the measure.

use super::assess::{self, Projection};
use super::report::{TrendReport, Window};
use super::request::{self, Key};
use super::slot::{self, Slot};
use super::text;
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use eframe::egui;

/// Accounts listed before the rest is summarized.
const ACCOUNTS_SHOWN: usize = 12;

pub(super) fn show_slot(ui: &mut egui::Ui, slot: &Slot<TrendReport>, key: &Key, now: u64) {
    if let Some(err) = slot.err() {
        slot::show_failure(ui, err, now, slot.ok().is_some());
    }
    let Some(stored) = slot.ok() else {
        if slot.err().is_none() && !slot.running() {
            theme::hint(ui, tr("Nothing analyzed yet. Enter this pool's local history file and analyze it."));
        }
        return;
    };
    if stored.key != *key {
        let (_, color) = theme::warning_colors(ui.visuals().dark_mode);
        ui.label(
            egui::RichText::new(trf(
                "This result is for {reason}, not the current selection. It is not used in the summary.",
                &[("reason", &request::mismatch_reason(&stored.key, key))],
            ))
            .color(color),
        );
    }
    show_data(ui, &stored.data, stored.finished_unix, now);
}

fn show_data(ui: &mut egui::Ui, report: &TrendReport, finished: u64, now: u64) {
    let c = assess::capacity(report, now);
    ui.horizontal_wrapped(|ui| {
        if report.observation_appended {
            status_badge(ui, tr("Observation appended"), StatusTone::Info);
        }
        if c.stale && report.latest_observation_unix.is_some() {
            status_badge(ui, tr("Latest observation is old"), StatusTone::Warning);
        }
        ui.small(trf("Analyzed {age}", &[("age", &text::age(now, finished))]));
    });
    match (report.latest_free_bytes, report.latest_total_bytes, report.latest_observation_unix) {
        (Some(free), Some(total), Some(at)) => {
            let percent = text::percent(free, total).unwrap_or(0.0);
            ui.label(egui::RichText::new(trf(
                "Free {free} of {total} ({percent}%)",
                &[
                    ("free", &crate::presentation::format_bytes(free)),
                    ("total", &crate::presentation::format_bytes(total)),
                    ("percent", &format!("{percent:.1}")),
                ],
            ))
            .strong());
            ui.small(trf("Last observation {age}", &[("age", &text::age(now, at))]));
        }
        (_, _, Some(at)) => {
            ui.label(tr("The latest observation has no complete account quota, so no total is shown."));
            ui.small(trf("Last observation {age}", &[("age", &text::age(now, at))]));
        }
        _ => {
            ui.label(tr("The history file holds no observation yet."));
        }
    }
    for window in &report.windows {
        window_block(ui, window);
    }
    if !report.accounts.is_empty() {
        let mut accounts: Vec<_> = report.accounts.iter().collect();
        accounts.sort_by(|a, b| {
            let ratio = |x: &super::report::AccountTrend| {
                if x.total_bytes == 0 { 1.0 } else { x.free_bytes as f64 / x.total_bytes as f64 }
            };
            ratio(a).total_cmp(&ratio(b)).then_with(|| a.quota_id.cmp(&b.quota_id))
        });
        ui.collapsing(trf("Accounts ({n})", &[("n", &accounts.len())]), |ui| {
            theme::hint(ui, tr("Fullest first. Identifiers are pool-scoped hashes, not account names."));
            for account in accounts.iter().take(ACCOUNTS_SHOWN) {
                let percent = text::percent(account.free_bytes, account.total_bytes).unwrap_or(0.0);
                ui.horizontal_wrapped(|ui| {
                    if account.total_bytes > 0 && percent / 100.0 < assess::LOW_ACCOUNT_FREE {
                        status_badge(ui, tr("Low free quota"), StatusTone::Warning);
                    }
                    ui.label(egui::RichText::new(text::short(&account.quota_id, 10)).monospace());
                    ui.small(trf(
                        "Free {free} of {total} ({percent}%)",
                        &[
                            ("free", &crate::presentation::format_bytes(account.free_bytes)),
                            ("total", &crate::presentation::format_bytes(account.total_bytes)),
                            ("percent", &format!("{percent:.1}")),
                        ],
                    ));
                });
                for window in &account.windows {
                    let status = Projection::parse(&window.projection_status);
                    if let (true, Some(days)) = (status.has_eta(), window.estimated_days_to_zero_free) {
                        ui.small(trf(
                            "{window}-day window: about {days} left (estimate)",
                            &[("window", &window.window_days), ("days", &text::days(days))],
                        ));
                    }
                }
            }
            if accounts.len() > ACCOUNTS_SHOWN {
                ui.small(trf("… and {n} more accounts", &[("n", &(accounts.len() - ACCOUNTS_SHOWN))]));
            }
        });
    }
    theme::hint(
        ui,
        tr("Physical account quota after the metadata reserve, counted once per capacity group. It is not the namespace size and does not guarantee that a placement fits; other use of the accounts counts too. The estimate is linear, not a guarantee."),
    );
}

fn window_block(ui: &mut egui::Ui, window: &Window) {
    let status = Projection::parse(&window.projection_status);
    ui.separator();
    ui.label(egui::RichText::new(trf("{n}-day window", &[("n", &window.window_days)])).strong());
    ui.small(status.title());
    ui.small(trf(
        "Observed {o} days · missing {m} · comparable {c}",
        &[("o", &window.observed_days), ("m", &window.missing_days), ("c", &window.comparable_days)],
    ));
    if let Some(rate) = window.occupied_bytes_per_day {
        ui.small(trf("Occupied space change: {rate}", &[("rate", &text::rate(rate))]));
    }
    if let (Some(change), Some(span)) = (window.net_occupied_change_bytes, window.span_days) {
        ui.small(trf("{change} over {span} days", &[("change", &text::change(change)), ("span", &span)]));
    }
    if let (true, Some(days)) = (status.has_eta(), window.estimated_days_to_zero_free) {
        ui.small(trf("Estimated time to zero free quota: {days}", &[("days", &text::days(days))]));
    }
}
