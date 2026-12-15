//! Connection selection, per-run controls and separate configuration / offline tools.
use crate::gui::i18n::tr;
use crate::gui::state::{DriveTab, GuiState};
use crate::gui::theme;
use eframe::egui;

fn inputs(state: &GuiState) -> impl PartialEq {
    let f = &state.mount;
    (f.pool.clone(), f.workspace.clone(), f.manifests.clone())
}

pub(crate) fn show(ui: &mut egui::Ui, state: &mut GuiState) {
    let before = inputs(state);
    let before_pool = state.mount.pool.clone();
    let before_session = state.mount.session.id;
    theme::tabs(
        ui,
        &mut state.mount.tab,
        &[
            (DriveTab::Drive, tr("Connections")),
            (DriveTab::Options, tr("Connection settings")),
            (DriveTab::Import, tr("Import")),
            (DriveTab::Maintenance, tr("Maintenance")),
        ],
    );
    match state.mount.tab {
        DriveTab::Drive => theme::page_body(ui, "drive", |ui| overview(ui, state)),
        DriveTab::Options => theme::page_body(ui, "drive-settings", |ui| {
            super::drive_section::show(ui, state);
            ui.add_space(theme::SUBSECTION_GAP);
            ui.push_id(state.mount.session.id, |ui| {
                super::options::show(ui, state);
                super::login::show(ui, state);
            });
        }),
        tab => {
            let import = tab == DriveTab::Import;
            let page = if import {
                "drive-import"
            } else {
                "drive-maintenance"
            };
            ui.push_id(state.mount.session.id, |ui| {
                theme::page_body(ui, page, |ui| {
                    theme::card(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        super::status_bar::target(ui, &state.mount);
                        if let Some(notice) = &state.mount.session.notice {
                            ui.label(notice);
                        }
                    });
                    ui.add_space(theme::SUBSECTION_GAP);
                    if import {
                        super::import::show(ui, state);
                    } else {
                        super::maintenance::show(ui, state);
                    }
                });
            });
        }
    }
    // Never wipe snapshots restored by selecting another run of the same pool.
    if inputs(state) != before
        && state.mount.pool == before_pool
        && state.mount.session.id == before_session
    {
        state.mount.session.capacity = None;
        state.mount.session.pool_status = None;
        state.mount.session.layout_status = None;
    }
}

fn overview(ui: &mut egui::Ui, state: &mut GuiState) {
    super::sessions_strip::show(ui, state);
    if state.mount.tab != DriveTab::Drive {
        return;
    }
    for notice in &state.login_notices {
        theme::hint(ui, notice);
    }
    ui.push_id(state.mount.session.id, |ui| {
        super::status_bar::show(ui, state);
        super::layout_notice::show(ui, &state.mount);
        super::cache_recovery::show(ui, &mut state.mount);
        super::conflicts::show(ui, &state.mount);
        ui.add_space(theme::SUBSECTION_GAP);
        super::capacity_panel::show(ui, state);
        super::identity_summary::show(ui, state);
        super::log::show(ui, &state.mount);
    });
}
