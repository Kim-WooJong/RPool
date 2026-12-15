//! Home: start with workspaces and unresolved activity, then storage details.
mod connections;
mod data;
mod health;
mod pools;
mod providers;
mod recent_jobs;
mod summary;
mod warnings;

use crate::gui::i18n::tr;
use crate::gui::state::{GuiState, MaintenanceSection, Page, StorageSection};
use crate::gui::theme;
use crate::gui::usage_refresh::UsageRefresh;
use crate::gui::widgets::toolbar;
pub(crate) use data::{DashboardData, DashboardPool};
use eframe::egui;

/// Quick actions only change pages. No default pool, remote job or write is inferred.
fn actions(ui: &mut egui::Ui, state: &mut GuiState, usage: &mut UsageRefresh) {
    toolbar(ui, |ui| {
        if theme::primary_button(ui, true, tr("File Explorer")).clicked() {
            state.page = Page::Explorer;
        }
        if ui.button(tr("Protection center")).clicked() {
            state.page = Page::Maintenance;
            state.maintenance_section = MaintenanceSection::Protection;
        }
        if ui.button(tr("Disk changes")).clicked() {
            state.page = Page::Storage;
            state.storage_section = StorageSection::Changes;
        }
        if ui
            .add_enabled(!usage.is_running(), egui::Button::new(tr("Refresh")))
            .clicked()
        {
            state.dashboard.refresh();
            state.usage_error = None;
            state.providers.refresh_requested = true;
        }
        if usage.is_running() {
            ui.spinner();
            ui.label(tr("Refreshing"));
        }
    });
}

/// The page owns vertical scroll; tables scroll independently only across columns.
fn table(ui: &mut egui::Ui, id: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::horizontal()
        .id_salt(id)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            body(ui);
        });
}

pub(crate) fn show(ui: &mut egui::Ui, state: &mut GuiState, usage: &mut UsageRefresh) {
    theme::page_body(ui, "overview", |ui| {
        actions(ui, state, usage);
        ui.add_space(4.);
        connections::show(ui, state);
        ui.add_space(6.);
        warnings::show(
            ui,
            &state.dashboard,
            &state.usage_reports,
            state.usage_error.as_deref(),
            &state.crypt_remotes,
        );
        summary::show(
            ui,
            &state.dashboard,
            &state.usage_reports,
            state.usage_error.as_deref(),
            &state.crypt_remotes,
            usage.is_running(),
        );
        theme::split_cards(ui, |ui, side| {
            if side == 0 {
                table(ui, "overview-pools", |ui| pools::show(ui, state));
            } else {
                table(ui, "overview-providers", |ui| providers::show(ui, state));
            }
        });
        theme::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            table(ui, "overview-jobs", |ui| recent_jobs::show(ui, state));
        });
    });
}
