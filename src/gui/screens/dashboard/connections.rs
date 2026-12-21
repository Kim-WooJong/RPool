//! Live workspace summaries. Never use an account quota or an empty queue
//! as proof of remote durability, peer delivery, or a clean unmount.
use crate::gui::i18n::{relative_age_at, tr, trf};
use crate::gui::screens::monitoring::{delivery, CardTab};
use crate::gui::state::{GuiState, Page, StorageSection};
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use crate::monitor::model::{MountEntry, NetStatus};
use crate::presentation::format_bytes;
use eframe::egui;

/// `None` is intentionally not folded into a zero count.
fn live<'a>(entry: &MountEntry, status: Option<&'a NetStatus>, now: u64) -> Option<&'a NetStatus> {
    status.filter(|s| s.matches_mount(entry, now) && s.publication.is_some())
}

fn outstanding(s: &NetStatus) -> Option<u64> {
    let b = s.publication.as_ref()?.unpublished;
    Some(b.file_changes.saturating_add(b.folder_changes))
}

fn level(status: Option<&NetStatus>, now: u64) -> (&'static str, StatusTone) {
    let Some(s) = status else {
        return (tr("No live sample"), StatusTone::Neutral);
    };
    if s.reception.as_ref().is_some_and(|r| r.stale(now)) {
        (tr("Check incoming list"), StatusTone::Warning)
    } else if !s.alerts.is_empty() {
        (tr("Attention"), StatusTone::Warning)
    } else if s.queue.pending_files > 0
        || s.queue.pending_bytes > 0
        || outstanding(s).unwrap_or(0) > 0
    {
        (tr("Changes pending"), StatusTone::Info)
    } else if s.reception.is_none() {
        (tr("Incoming status unknown"), StatusTone::Neutral)
    } else {
        (tr("Recent sample"), StatusTone::Info)
    }
}

/// Render a single line with the full label on hover, never a clipped action.
fn line(ui: &mut egui::Ui, label: &str, strong: bool) {
    let text = if strong {
        egui::RichText::new(label).strong()
    } else {
        egui::RichText::new(label)
            .small()
            .color(theme::pal(ui).muted)
    };
    ui.add(egui::Label::new(text).truncate())
        .on_hover_text(label);
}

fn stat(ui: &mut egui::Ui, title: &str, value: &str, note: &str) {
    let p = theme::pal(ui);
    egui::Frame::new()
        .fill(p.surface_alt)
        .corner_radius(8)
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            line(ui, title, false);
            ui.add(
                egui::Label::new(egui::RichText::new(value).size(21.).color(p.text).strong())
                    .truncate(),
            )
            .on_hover_text(value);
            line(ui, note, false);
        });
}

fn stats(ui: &mut egui::Ui, state: &GuiState, now: u64) {
    let sessions = &state.monitoring.mounts;
    let valid = sessions
        .iter()
        .filter_map(|m| live(&m.entry, m.status.as_ref(), now));
    let observed = valid.clone().count();
    let pending = valid
        .clone()
        .fold(0u64, |n, s| n.saturating_add(s.queue.pending_files));
    let publishing = valid.clone().fold(0u64, |n, s| {
        n.saturating_add(outstanding(s).unwrap_or_default())
    });
    let delayed = valid
        .clone()
        .filter(|s| s.reception.as_ref().is_some_and(|r| r.stale(now)))
        .count();
    let receivers = valid.filter(|s| s.reception.is_some()).count();
    let value = |n: u64, count: usize| {
        if count == 0 {
            "—".to_owned()
        } else if count < sessions.len() {
            format!("{n} + ?")
        } else {
            n.to_string()
        }
    };
    let seen = |count: usize| {
        trf(
            "{seen}/{total} reporting",
            &[("seen", &count), ("total", &sessions.len())],
        )
    };
    let cards = [
        (
            tr("Mount sessions"),
            sessions.len().to_string(),
            seen(observed),
        ),
        (
            tr("Queued changes"),
            value(pending, observed),
            seen(observed),
        ),
        (
            tr("Awaiting publication"),
            value(publishing, observed),
            seen(observed),
        ),
        (
            tr("Stale lists"),
            value(delayed as u64, receivers),
            seen(receivers),
        ),
    ];
    let n = if ui.available_width() >= 760. { 4 } else { 2 };
    for group in cards.chunks(n) {
        ui.columns(n, |columns| {
            for (column, (title, value, note)) in columns.iter_mut().zip(group) {
                stat(column, title, value, note);
            }
        });
    }
}

/// One receipt-bound connection at a time. This view never issues a stop command.
pub(super) fn show(ui: &mut egui::Ui, state: &mut GuiState) {
    let now = crate::utils::now_unix();
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.strong(tr("On this computer"));
            if ui.link(tr("Open Drive")).clicked() { state.page = Page::Drive; }
        });
        if state.monitoring.mounts.is_empty() {
            ui.add_space(3.);
            if state.pool_names.is_empty() {
                ui.label(tr("Start with a storage account and a pool."));
                if theme::primary_button(ui,true,tr("Open Storage")).clicked() {
                    state.page=Page::Storage;
                    state.storage_section=StorageSection::Providers;
                }
            } else {
                ui.label(tr("No live workspace found. Choose a drive to connect, or browse the archive inventory."));
                if theme::primary_button(ui,true,tr("Choose a drive")).clicked() { state.page = Page::Drive; }
            }
            return;
        }
        stats(ui,state,now);
        ui.add_space(4.);
        for mount in &mut state.monitoring.mounts {
            let busy_seconds = mount.busy_seconds(now);
            ui.push_id(("home-run", &mount.entry.id), |ui| {
                let current = live(&mount.entry, mount.status.as_ref(), now);
                let (label,tone) = level(current, now);
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    status_badge(ui,label,tone);
                    ui.strong(&mount.entry.pool);
                    ui.monospace(&mount.entry.frontend);
                    if ui.link(tr("See performance")).clicked() {
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("performance-mount-filter"), mount.entry.id.clone()));
                        mount.tab = CardTab::Phases;
                        state.page = Page::Monitoring;
                    }
                    if current.is_some_and(|s| s.queue.pending_files != 0) && ui.link(tr("See queue")).clicked() {
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("performance-mount-filter"), mount.entry.id.clone()));
                        mount.tab = CardTab::Queue;
                        state.page = Page::Monitoring;
                    }
                });
                line(ui, &mount.entry.mountpoint, true);
                line(ui, &mount.entry.workspace, false);
                if let Some(seconds) = busy_seconds {
                    let color = theme::warning_colors(ui.visuals().dark_mode).1;
                    ui.colored_label(color, delivery::busy_message(seconds));
                    return;
                }
                let Some(s) = current else {
                    theme::hint(ui,tr("Waiting for a recent sample from this exact session."));
                    return;
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(trf("Transfer: {n} · {size}", &[("n", &s.queue.pending_files),("size", &format_bytes(s.queue.pending_bytes))]));
                    if let Some(p) = &s.publication {
                        ui.label(trf("To publish: {files} files · {folders} folders", &[("files",&p.unpublished.file_changes),("folders",&p.unpublished.folder_changes)]));
                    }
                    let incoming = s.reception.as_ref().and_then(|r|r.last_success_unix).filter(|&at|at<=now)
                        .map(|at|relative_age_at(now,at)).unwrap_or_else(||tr("Unknown").into());
                    ui.label(trf("List checked: {age}", &[("age",&incoming)]));
                });
                theme::hint(ui, delivery::guidance(s));
                if let Some(pull) = &s.reception {
                    if pull.stale(now) {
                        let color=theme::warning_colors(ui.visuals().dark_mode).1;
                        let message=if let Some(failure) = &pull.failure {
                            trf("Incomplete refreshes: {count}", &[("count", &failure.consecutive)])
                        } else { tr("The file list on this PC may be out of date.").into() };
                        ui.colored_label(color,message);
                    }
                }
            });
        }
        theme::hint(ui,tr("Counts are local changes, not peer receipts. Open writes and client caches are not included."));
    });
}
