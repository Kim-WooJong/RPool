//! "Monitoring" page: live and historical network traffic of every mounted
//! pool, per cloud account. Lists exactly the mounts `crate::monitor`
//! finds running (also ones started from the CLI); nothing for unmounted
//! pools.
mod chart;
pub(crate) mod delivery;
mod format;
mod history;
mod history_view;
mod live_view;
mod peer;
mod performance;
mod phase_view;
mod routes;
mod queue_view;
pub(crate) mod reception;
mod ring;
#[cfg(any(test, debug_assertions))]
pub(crate) mod sample;
mod source;
mod state;
mod view_model;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod m7_live_tests;

pub(crate) use format::rate as format_rate;
pub(crate) use state::{CardTab, MonitoringState};

use crate::gui::i18n::{tr, trf};
use crate::gui::state::{GuiState, Page};
use crate::gui::task::TaskRunner;
use crate::gui::theme;
use crate::gui::widgets::{StatusTone, status_badge};
use eframe::egui;
use std::time::{Duration, Instant};

/// How often the app should wake while a pool is mounted, so the live
/// samples keep coming in on other pages too.
pub(crate) fn state_poll_interval() -> Duration {
    state::STATUS_EVERY
}

/// Draws the Monitoring page: polls `state.monitoring`, keeps repainting
/// while traffic moves, and shows one card per running mount (or a hint with
/// an Open Drive button when none). Called by the app for the Monitoring page.
pub(crate) fn show(ui: &mut egui::Ui, state: &mut GuiState, task: &TaskRunner) {
    let now = Instant::now();
    let monitoring = &mut state.monitoring;
    monitoring.poll(now);
    let now_unix = crate::utils::now_unix();
    // Statuses change every second; the "Uploading" dot pulses.
    ui.ctx().request_repaint_after(if monitoring.busy() {
        Duration::from_millis(100)
    } else {
        state::STATUS_EVERY
    });
    let mut open_drive = false;
    let mut manage_pending = None;
    theme::page_body(ui, "monitoring", |ui| {
        theme::page_header(
            ui,
            tr("Monitoring"),
            Some(tr(
                "Check pending changes, phase timings, and account traffic for mounted pools.",
            )),
        );
        // Optional and collapsed; usable also when nothing is mounted.
        let workspaces: Vec<&str> = monitoring
            .mounts
            .iter()
            .map(|mount| mount.entry.workspace.as_str())
            .collect();
        peer::show(ui, &mut monitoring.peer, &workspaces);
        if monitoring.mounts.is_empty() {
            let has_task_traffic = task_traffic(ui, task);
            if has_task_traffic {
                return;
            }
            theme::card_section(
                ui,
                tr("Nothing to monitor"),
                None,
                |_| {},
                |ui| {
                    ui.add(
                    egui::Label::new(tr(
                        "No pool is mounted. Mount a pool on the Drive page to monitor its traffic.",
                    ))
                    .wrap(),
                );
                    ui.add_space(theme::SUBSECTION_GAP);
                    open_drive = theme::primary_button(ui, true, tr("Open Drive")).clicked();
                },
            );
            return;
        }
        let selected = select_mount(ui, monitoring);
        for index in 0..monitoring.mounts.len() {
            if selected
                .as_ref()
                .is_some_and(|id| id != &monitoring.mounts[index].entry.id)
            {
                continue;
            }
            if mount_card(ui, monitoring, index, now, now_unix) {
                let entry = &monitoring.mounts[index].entry;
                manage_pending = Some((entry.pool.clone(), entry.workspace.clone()));
            }
        }
        task_traffic(ui, task);
    });
    if open_drive {
        state.page = Page::Drive;
    }
    if let Some((pool, workspace)) = manage_pending {
        state
            .mount
            .manage_pending_workspace(pool, workspace, &mut state.settings);
        state.page = Page::Drive;
    }
}

/// The GUI's current (or last completed) CLI upload/migration task is a
/// separate process from a mounted drive and has no mount status file.
fn task_traffic(ui: &mut egui::Ui, runner: &TaskRunner) -> bool {
    let task = runner.current_task().or_else(|| runner.last_task());
    let Some(task) = task.filter(|task| !task.progress.storage_traffic.is_empty()) else {
        return false;
    };
    theme::card_section(
        ui,
        tr("Task storage traffic"),
        Some(&task.name),
        |_| {},
        |ui| {
            for remote in &task.progress.storage_traffic {
                ui.horizontal_wrapped(|ui| {
                    wrapped(ui, egui::RichText::new(&remote.remote).strong());
                    if remote.last_upload_storage_full {
                        status_badge(ui, tr("Storage full"), StatusTone::Error);
                    } else if remote.capacity_no_space {
                        status_badge(ui, tr("No upload space"), StatusTone::Error);
                    }
                    if remote.last_upload_error.is_some() {
                        status_badge(ui, tr("Upload error"), StatusTone::Warning);
                    }
                });
                if let Some(error) = &remote.last_upload_error {
                    wrapped(
                        ui,
                        egui::RichText::new(error)
                            .small()
                            .color(theme::pal(ui).danger),
                    );
                }
                ui.label(format!(
                    "↑ {} · ↓ {}",
                    format::rate(remote.upload_rate_10s),
                    format::rate(remote.download_rate_10s)
                ));
                ui.separator();
            }
        },
    );
    ui.add_space(theme::SUBSECTION_GAP);
    true
}

/// The selection belongs to the page session, not a workspace setting.
fn select_mount(ui: &mut egui::Ui, monitoring: &MonitoringState) -> Option<String> {
    let key = egui::Id::new("performance-mount-filter");
    let mut selected = ui.ctx().data_mut(|data| data.get_temp::<String>(key));
    if monitoring.mounts.len() < 2
        || selected
            .as_ref()
            .is_some_and(|id| !monitoring.mounts.iter().any(|mount| &mount.entry.id == id))
    {
        selected = None;
    }
    if monitoring.mounts.len() >= 2 {
        theme::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            wrapped(ui, egui::RichText::new(tr("Show mounts")).strong());
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(selected.is_none(), tr("All mounts"))
                    .clicked()
                {
                    selected = None;
                }
                for mount in &monitoring.mounts {
                    let label = trf(
                        "{pool} · {mount}",
                        &[
                            ("pool", &mount.entry.pool),
                            ("mount", &mount.entry.mountpoint),
                        ],
                    );
                    if ui
                        .add(
                            egui::Button::new(label)
                                .selected(selected.as_ref() == Some(&mount.entry.id))
                                .wrap(),
                        )
                        .clicked()
                    {
                        selected = Some(mount.entry.id.clone());
                    }
                }
            });
        });
        ui.add_space(theme::SUBSECTION_GAP);
    }
    ui.ctx().data_mut(|data| {
        if let Some(id) = &selected {
            data.insert_temp(key, id.clone());
        } else {
            data.remove::<String>(key);
        }
    });
    selected
}

/// The live snapshot gates live, queue, phase and performance data; history is independent.
fn mount_card(
    ui: &mut egui::Ui,
    monitoring: &mut MonitoringState,
    index: usize,
    now: Instant,
    now_unix: u64,
) -> bool {
    let mount = &monitoring.mounts[index];
    let view = view_model::mount_view(&mount.entry, mount.status.as_ref(), now_unix);
    let mut tab = mount.tab;
    let mut range = mount.range;
    let mut manage_pending = false;
    ui.push_id(("monitoring-card", &mount.entry.id), |ui| {
        theme::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            wrapped(
                ui,
                egui::RichText::new(&view.pool)
                    .size(theme::CARD_TITLE_SIZE)
                    .strong(),
            );
            caption(ui, &view.mountpoint);
            ui.horizontal_wrapped(|ui| {
                caption(ui, &view.frontend);
                if let Some(live) = &view.live {
                    live_view::activity_badge(ui, live.activity);
                    caption(ui, &live.delivery.sampled);
                }
            });
            ui.add_space(theme::SUBSECTION_GAP);
            let fresh = view.live.as_ref().zip(mount.status.as_ref());
            if let Some((live, status)) = fresh {
                if live_view::overview(ui, live, status, now_unix) {
                    tab = CardTab::Queue;
                }
            } else if let Some(seconds) = mount.busy_seconds(now_unix) {
                let color = theme::warning_colors(ui.visuals().dark_mode).1;
                wrapped(ui, egui::RichText::new(delivery::busy_message(seconds)).color(color));
            } else {
                wrapped(ui, tr("Waiting for live status from the mount…"));
                caption(ui, tr("Transfer and publication status unavailable"));
            }
            ui.add_space(theme::SUBSECTION_GAP);
            theme::tabs(
                ui,
                &mut tab,
                &[
                    (CardTab::Live, tr("Live")),
                    (CardTab::Performance, tr("Performance")),
                    (CardTab::Queue, tr("Queue")),
                    (CardTab::Phases, tr("Phase timings")),
                    (CardTab::History, tr("History")),
                ],
            );
            match (tab, fresh) {
                (CardTab::History, _) => range = history_view::show(ui, range, &mount.history),
                (CardTab::Live, Some((live, status))) => {
                    live_view::remotes(ui, live, status, &mount.rings, now_unix)
                }
                (CardTab::Performance, Some((_, status))) => {
                    performance::show(ui, status, now_unix, &mount.transfer_trend)
                }
                (CardTab::Queue, Some((_, status))) => {
                    manage_pending = queue_view::show(ui, &status.queue, now_unix)
                }
                (CardTab::Phases, Some((live, _))) => {
                    phase_view::show(ui, live.phase_timing.as_ref())
                }
                _ => caption(ui, tr("This view needs a current mount sample.")),
            }
        });
    });
    ui.add_space(theme::SUBSECTION_GAP + 4.0);
    let mount = &mut monitoring.mounts[index];
    mount.tab = tab;
    mount.range = range;
    if tab == CardTab::History {
        monitoring.ensure_history(index, now, now_unix);
    }
    manage_pending
}

fn wrapped(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) {
    ui.add(egui::Label::new(text).wrap());
}

fn caption(ui: &mut egui::Ui, text: impl Into<String>) {
    let color = theme::pal(ui).muted;
    wrapped(ui, egui::RichText::new(text).small().color(color));
}
