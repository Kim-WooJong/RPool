//! Summary pane of the overview page: reported capacity, health and file count.
use crate::gui::i18n::{tr, trf};
use crate::gui::screens::dashboard::health::pools_needing_attention;
use crate::gui::screens::dashboard::DashboardData;
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use crate::models::QuotaReport;
use crate::presentation::format_bytes;
use eframe::egui;

/// Draw the capacity, health and files cards.
pub(crate) fn show(
    ui: &mut egui::Ui,
    data: &DashboardData,
    reports: &[QuotaReport],
    usage_error: Option<&str>,
    crypt_remotes: &[String],
    refreshing: bool,
) {
    let (known_used, known_total) = aggregate_capacity(reports);
    let unavailable = reports
        .iter()
        .filter(|report| report.error.is_some())
        .count();
    let pool_attention = pools_needing_attention(&data.pools, crypt_remotes);

    let wide = ui.available_width() >= 790.0;
    ui.columns(if wide { 3 } else { 2 }, |columns| {
        metric(
            &mut columns[0],
            tr("Reported capacity"),
            if known_total > 0 {
                format!(
                    "{} / {}",
                    format_bytes(known_used),
                    format_bytes(known_total)
                )
            } else {
                tr("Unavailable").to_string()
            },
            if known_total > 0 {
                Some(trf(
                    "{percent}% used",
                    &[(
                        "percent",
                        &format!("{:.1}", known_used as f64 / known_total as f64 * 100.0),
                    )],
                ))
            } else {
                None
            },
        );
        health_card(
            &mut columns[1],
            reports,
            refreshing,
            usage_error,
            unavailable,
            pool_attention,
            data,
        );
        if wide { inventory(&mut columns[2], data); }
    });
    if !wide { inventory(ui, data); }
    theme::hint(ui, tr("Reported totals may include shared quotas. These are not usable pool space or recovery guarantees."));
    ui.add_space(6.0);
}

fn inventory(ui: &mut egui::Ui, data: &DashboardData) {
    metric(
        ui,
        tr("Stored archives"),
        data.file_count.to_string(),
        Some(trf(
            "{size} logical data",
            &[("size", &format_bytes(data.logical_bytes))],
        )),
    );

}

/// Health card: Refreshing, Attention (any error or pool needing attention),
/// Unknown (no reports) or Healthy, plus the number of reporting providers.
fn health_card(
    ui: &mut egui::Ui,
    reports: &[QuotaReport],
    refreshing: bool,
    usage_error: Option<&str>,
    unavailable: usize,
    pool_attention: usize,
    data: &DashboardData,
) {
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.set_min_height(92.0);
        ui.label(egui::RichText::new(tr("Capacity reports")).weak());
        ui.add_space(4.0);
        if refreshing && reports.is_empty() {
            status_badge(ui, tr("Refreshing"), StatusTone::Neutral);
        } else if usage_error.is_some()
            || unavailable > 0
            || pool_attention > 0
            || !data.warnings.is_empty()
        {
            status_badge(ui, tr("Attention"), StatusTone::Warning);
        } else if reports.is_empty() {
            status_badge(ui, tr("Unknown"), StatusTone::Neutral);
        } else {
            status_badge(ui, tr("Reports available"), StatusTone::Info);
        }
        ui.add_space(4.0);
        let reporting = reports.len().saturating_sub(unavailable);
        ui.small(if reporting == 1 {
            trf("{n} provider reporting", &[("n", &reporting)])
        } else {
            trf("{n} providers reporting", &[("n", &reporting)])
        });
    });
}

/// A card with a label, a large value and an optional detail line.
fn metric(ui: &mut egui::Ui, label: &str, value: String, detail: Option<String>) {
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.set_min_height(92.0);
        ui.label(egui::RichText::new(label).weak());
        ui.add_space(2.0);
        let size = if ui.available_width() < 245.0 { 15.0 } else { 19.0 };
        ui.add(egui::Label::new(egui::RichText::new(&value).size(size).strong()).truncate()).on_hover_text(value);
        if let Some(detail) = detail {
            ui.small(detail);
        }
    });
}

/// Sum of used and total bytes over providers that reported both without error.
fn aggregate_capacity(reports: &[QuotaReport]) -> (u64, u64) {
    reports
        .iter()
        .filter_map(
            |report| match (report.used, report.total, report.error.as_ref()) {
                (Some(used), Some(total), None) => Some((used, total)),
                _ => None,
            },
        )
        .fold((0_u64, 0_u64), |(used_acc, total_acc), (used, total)| {
            (
                used_acc.saturating_add(used),
                total_acc.saturating_add(total),
            )
        })
}
