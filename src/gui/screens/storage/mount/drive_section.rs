//! Editable connection inputs live only in Connection settings.
use crate::gui::i18n::tr;
use crate::gui::state::{DriveTab, GuiState};
use crate::gui::theme;
use eframe::egui;

/// Also used by account transitions.
pub(super) fn directory_field(ui: &mut egui::Ui, value: &mut String, hint: &str) {
    ui.horizontal_wrapped(|ui| {
        let width = (ui.available_width() - 100.0).clamp(60.0, 480.0);
        ui.add(
            egui::TextEdit::singleline(value)
                .desired_width(width)
                .hint_text(hint),
        );
        if ui.button(tr("Choose…")).clicked() {
            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                *value = path.display().to_string();
            }
        }
    });
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut GuiState) {
    let form = &mut state.mount;
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.strong(if form.additional { tr("Additional connection") } else { tr("Connection") });
            if ui.button(tr("Back to connections")).clicked() {
                form.tab = DriveTab::Drive;
            }
        });
        ui.label(tr("Pool"));
        let mut selected = form.pool.clone();
        egui::ComboBox::from_id_salt("mount-pool")
            .width(ui.available_width().min(360.0))
            .selected_text(if form.pool.is_empty() { tr("Select pool") } else { &form.pool })
            .show_ui(ui, |ui| {
                for name in &state.pool_names {
                    ui.selectable_value(&mut selected, name.clone(), name);
                }
            });
        form.select_pool(selected, &mut state.settings);
        if form.additional {
            theme::hint(ui, tr("This extra connection does not replace the saved profile. Switching connections discards an unused draft."));
        }
        if form.session.is_running() {
            theme::hint(ui, tr("Connection settings are locked while this task runs."));
        }
        ui.push_id(form.session.id, |ui| {
            ui.add_enabled_ui(!form.session.is_running(), |ui| {
                ui.label(tr("Workspace"));
                directory_field(ui, &mut form.workspace, tr("Empty folder on this PC, e.g. C:\\RPool\\work"));
                ui.label(if cfg!(windows) { tr("Drive letter") } else { tr("Mount folder") });
                ui.add(egui::TextEdit::singleline(&mut form.mountpoint)
                    .desired_width(ui.available_width().min(if cfg!(windows) { 120.0 } else { 480.0 }))
                    .hint_text(if cfg!(windows) { "R:" } else { "/mnt/rpool" }))
                    .on_hover_text(if cfg!(windows) { tr("An unused drive letter. Requires WinFsp.") } else { tr("An existing empty directory. Requires FUSE.") });
                ui.label(tr("PC name"));
                ui.add(egui::TextEdit::singleline(&mut form.pc_name)
                    .desired_width(ui.available_width().min(260.0))
                    .hint_text(tr("optional; generated if empty")))
                    .on_hover_text(tr("Shown in conflict file names."));
            });
        });
    });
}
