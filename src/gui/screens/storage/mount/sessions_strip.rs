//! Selection only. No process control is attached to an unselected row.
use super::session::{MountSession, MountSessionId};
use crate::gui::i18n::{tr, trf};
use crate::gui::state::{DriveTab, GuiState};
use crate::gui::task::JobStatus;
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use eframe::egui;

enum Action {
    Show(MountSessionId),
    Add,
    Saved,
}

pub(super) fn outcome(ui: &mut egui::Ui, session: &MountSession) {
    match session.runner.last_task().map(|task| task.status) {
        Some(JobStatus::Failed) => status_badge(ui, tr("Failed"), StatusTone::Error),
        Some(JobStatus::Cancelled) => status_badge(ui, tr("Cancelled"), StatusTone::Warning),
        _ => status_badge(ui, tr("Process ended"), StatusTone::Neutral),
    }
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut GuiState) {
    let sessions = state.mount.mounted_sessions();
    let finished = state.mount.finished_background();
    if sessions.is_empty() && finished.is_empty() && !state.mount.additional {
        return;
    }
    let mut action = None;
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let mounts = sessions.iter().filter(|s| s.mounted).count();
        let other = sessions.len() - mounts;
        ui.horizontal_wrapped(|ui| {
            ui.strong(trf(
                "Mount processes: {mounts} · Other tasks: {other}",
                &[("mounts", &mounts), ("other", &other)],
            ));
            if state.mount.can_add_mount() && ui.button(tr("New connection")).clicked() {
                action = Some(Action::Add);
            }
            if state.mount.additional && ui.button(tr("Saved connection")).clicked() {
                action = Some(Action::Saved);
            }
        });
        let now = crate::utils::now_unix();
        for session in &sessions {
            ui.separator();
            ui.push_id(session.id, |ui| {
                let view = state.mount.delivery(session.id, &state.monitoring, now);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(
                            session.selected,
                            if session.selected {
                                tr("Selected")
                            } else {
                                tr("Show")
                            },
                        )
                        .clicked()
                    {
                        action = Some(Action::Show(session.id));
                    }
                    ui.strong(&session.pool);
                    if session.mounted {
                        ui.strong(&session.mountpoint);
                    } else {
                        ui.label(tr("sync or maintenance"));
                    }
                    if session.stopping {
                        status_badge(ui, tr("Stopping"), StatusTone::Warning);
                    } else {
                        status_badge(ui, tr("Running"), StatusTone::Info);
                    }
                    if session.mounted {
                        if let Some(live) = &view {
                            ui.label(&live.frontend);
                        } else {
                            ui.label(trf(
                                "Expected: {frontend}",
                                &[("frontend", &session.frontend)],
                            ));
                        }
                        match view.as_ref().and_then(|v| v.waiting) {
                            Some(true) => status_badge(
                                ui,
                                tr("Transfer or publication pending"),
                                StatusTone::Warning,
                            ),
                            None => {
                                status_badge(ui, tr("Delivery unverified"), StatusTone::Warning)
                            }
                            Some(false) => theme::hint(ui, tr("No backlog in sample")),
                        }
                    }
                });
                ui.add(egui::Label::new(session.workspace.display().to_string()).wrap());
                if session.mounted && !session.selected {
                    if view.as_ref().and_then(|v| v.waiting) != Some(false) {
                        theme::hint(ui, super::status_bar::unmount_hint(view.as_ref()));
                    }
                    ui.collapsing(
                        tr("Transfer queue · Remote publication · Incoming metadata"),
                        |ui| {
                            crate::gui::screens::monitoring::delivery::show(ui, view.as_ref());
                            if view.is_none() {
                                theme::hint(ui, tr("Incoming metadata status unavailable"));
                            }
                        },
                    );
                }
            });
        }
        for (id, spec) in &finished {
            let Some(run) = state.mount.background.get(id) else {
                continue;
            };
            ui.separator();
            ui.push_id(id, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button(tr("Show")).clicked() {
                        action = Some(Action::Show(*id));
                    }
                    ui.strong(&spec.pool);
                    ui.label(if spec.mountpoint.is_empty() {
                        tr("sync or maintenance")
                    } else {
                        &spec.mountpoint
                    });
                    outcome(ui, run);
                });
                ui.add(egui::Label::new(&spec.workspace).wrap());
                if let Some(notice) = &run.notice {
                    theme::hint(ui, notice);
                }
            });
        }
    });
    match action {
        Some(Action::Show(id)) => state.mount.select_session(id, &mut state.settings),
        Some(Action::Add) => {
            state.mount.add_mount_draft(&mut state.settings);
            state.mount.tab = DriveTab::Options;
        }
        Some(Action::Saved) => state
            .mount
            .select_primary(state.mount.pool.clone(), &mut state.settings),
        None => {}
    }
    ui.add_space(theme::SUBSECTION_GAP);
}
