//! Files › Library: browse a pool's drive (read-only explorer) or the archives
//! uploaded to it (local inventory with restore / verify / status actions).
//! Entry point `show`, called from `files::show` for the Library tab.

/// Loading inventory rows and matching each archive to a pool.
mod archive_drop;
mod data;
/// Details panel of the selected archive and its actions.
mod details;
mod drive;
mod drive_drop;
mod drive_state;
mod explorer;
mod explorer_move;
/// Search and coding filter of the archives table.
mod filters;
mod folder_checkpoints;
pub(crate) mod history;
/// The "Rebuild inventory" panel.
mod rebuild;
/// `InventoryForm`: Library state, filtering and sorting.
mod state;
/// The archives table.
mod table;

use crate::gui::i18n::{tr, trf};
#[cfg(any(test, debug_assertions))]
pub(crate) use explorer::sample as drive_sample;
pub(crate) use state::InventoryForm;

use crate::gui::state::{FilesSection, GuiState};
use crate::gui::task::TaskRunner;
use crate::gui::theme;
use crate::gui::widgets::{section_header, toolbar};
use crate::presentation::format_bytes;
use details::InventoryAction;
use eframe::egui;

/// Top-level Explorer, sharing the existing navigation and history state.
pub(crate) fn show_explorer(ui: &mut egui::Ui, state: &mut GuiState, task: &mut TaskRunner) {
    state.inventory.drive.sync_pools(&state.pool_names);
    let form = &mut state.inventory.drive;
    let mut open_drive = false;
    let mut open_checkpoints = false;
    toolbar(ui, |ui| {
        pool_picker(ui, &state.pool_names, form);
        drive::toolbar(ui, form, &state.settings.rclone);
        open_checkpoints = ui
            .add_enabled(
                !form.history.trash_open
                    && form
                        .mounted_stamp()
                        .is_some_and(|stamp| stamp.writable_native)
                    && form.history.dialog.is_none()
                    && form.history.rollback.is_none(),
                egui::Button::new(tr("Named checkpoints…")),
            )
            .on_disabled_hover_text(tr(
                "Folder versions require a current writable native mount.",
            ))
            .clicked();
        open_drive = ui
            .add_enabled(!form.pool.is_empty(), egui::Button::new(tr("Open Drive")))
            .clicked();
    });
    if open_drive {
        form.drive_drop.cancel_review();
        form.explorer_move.cancel();
        form.folder_checkpoints.close();
        let pool = form.pool.clone();
        state.mount.select_pool(pool, &mut state.settings);
        state.mount.tab = crate::gui::state::DriveTab::Drive;
        state.page = crate::gui::state::Page::Drive;
        return;
    }
    ui.add_space(theme::SUBSECTION_GAP);
    if open_checkpoints {
        form.drive_drop.cancel_review();
        form.explorer_move.cancel();
        form.archive_drop.reset();
        form.history.versions = None;
        form.folder_checkpoints
            .open(ui.ctx(), &form.pool, form.explorer.nav.current());
    }
    if form.history.trash_open {
        form.folder_checkpoints.close();
    }
    let stamp = form.mounted_stamp();
    form.folder_checkpoints.guard_mount(stamp.as_ref());
    if form.folder_checkpoints.show(ui, &form.pool) {
        return;
    }
    if state.pool_names.is_empty() {
        theme::hint(ui, tr("No pools yet: create one in Storage › Pools first."));
    } else {
        let can_drop = !form.history.trash_open
            && form.history.versions.is_none()
            && form.history.rollback.is_none()
            && form.history.dialog.is_none()
            && !form.pool.is_empty();
        let moves_enabled = can_drop
            && !form.archive_drop.reviewing()
            && !form.drive_drop.reviewing()
            && !form.new_folder.reviewing();
        if !moves_enabled {
            form.explorer_move.cancel();
        }
        let stamp = form.mounted_stamp();
        if form.explorer_move.show(
            ui,
            &form.pool,
            form.explorer.single_selection(),
            stamp,
            moves_enabled,
        ) {
            form.refresh_mounted();
        }
        let can_drop = can_drop && !form.explorer_move.reviewing();
        if can_drop && !form.archive_drop.reviewing() && !form.drive_drop.reviewing() {
            let stamp = form.mounted_stamp();
            if form
                .new_folder
                .show(ui, &form.pool, form.explorer.nav.current(), stamp)
            {
                form.refresh_mounted();
            }
        } else {
            form.new_folder.cancel();
        }
        if can_drop && !form.archive_drop.reviewing() && !form.new_folder.reviewing() {
            let stamp = form.mounted_stamp();
            if form
                .drive_drop
                .show(ui, &form.pool, form.explorer.nav.current(), stamp)
            {
                form.refresh_mounted();
            }
        } else {
            form.drive_drop.cancel_review();
        }
        if can_drop
            && !form.drive_drop.reviewing()
            && !form.new_folder.reviewing()
            && archive_drop::show(ui, &mut form.archive_drop, &form.pool, &mut state.upload)
        {
            state.files_section = FilesSection::Upload;
            state.page = crate::gui::state::Page::Files;
            return;
        }
        drive::body(ui, form, task, &state.settings.rclone);
    }
}

/// The archive-only page under Files. Its pool choice never retargets the Explorer.
pub(crate) fn show(ui: &mut egui::Ui, state: &mut GuiState, task: &mut TaskRunner) {
    section_header(ui, tr("Uploaded archives"), None);
    if !state.inventory.pool_filter.is_empty()
        && !state.pool_names.contains(&state.inventory.pool_filter)
    {
        state.inventory.pool_filter.clear();
    }
    let mut switch_to_upload = false;
    toolbar(ui, |ui| {
        let selected = &mut state.inventory.pool_filter;
        egui::ComboBox::from_id_salt("archives-pool-filter")
            .selected_text(if selected.is_empty() {
                tr("All pools")
            } else {
                selected.as_str()
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(selected, String::new(), tr("All pools"));
                for name in &state.pool_names {
                    ui.selectable_value(selected, name.clone(), name);
                }
            });
        if ui.button(tr("Refresh")).clicked() {
            state.inventory.refresh();
        }
        if ui.button(tr("Upload")).clicked() {
            switch_to_upload = true;
        }
        if ui.button(tr("Rebuild…")).clicked() {
            state.inventory.show_rebuild = !state.inventory.show_rebuild;
        }
    });
    if switch_to_upload {
        state.files_section = FilesSection::Upload;
        return;
    }
    ui.add_space(theme::SUBSECTION_GAP);
    archives(ui, state, task);
}

/// Required pool picker: no "All pools"; the only pool is preselected.
fn pool_picker(ui: &mut egui::Ui, pools: &[String], form: &mut drive_state::DriveForm) {
    let mut selected = form.pool.clone();
    egui::ComboBox::from_id_salt("library-pool")
        .selected_text(if selected.is_empty() {
            tr("Choose a pool…")
        } else {
            selected.as_str()
        })
        .show_ui(ui, |ui| {
            for pool in pools {
                ui.selectable_value(&mut selected, pool.clone(), pool);
            }
        });
    form.select(selected);
}

/// The uploaded-archives inventory of the selected pool.
fn archives(ui: &mut egui::Ui, state: &mut GuiState, task: &mut TaskRunner) {
    if !state.inventory.loaded {
        state.inventory.refresh();
    }
    if state.inventory.show_rebuild {
        rebuild::show(ui, &mut state.inventory, task, &state.settings.rclone);
        ui.add_space(theme::SUBSECTION_GAP);
    }
    filters::show(ui, &mut state.inventory);
    let outside = state.inventory.outside_pool();
    if outside > 0 {
        theme::hint(
            ui,
            &if outside == 1 {
                trf(
                    "{n} archive of other pools (or matching no pool) not shown.",
                    &[("n", &outside)],
                )
            } else {
                trf(
                    "{n} archives of other pools (or matching no pool) not shown.",
                    &[("n", &outside)],
                )
            },
        );
    }

    if let Some(error) = &state.inventory.error {
        ui.add_space(theme::SUBSECTION_GAP);
        ui.colored_label(theme::error_colors(ui.visuals().dark_mode).1, error);
    }

    let rows = state.inventory.visible_rows();
    let visible_bytes = rows.iter().fold(0_u64, |total, row| {
        total.saturating_add(row.entry.original_size)
    });
    ui.add_space(theme::SUBSECTION_GAP);
    ui.label(
        egui::RichText::new({
            let (n, size) = (rows.len(), format_bytes(visible_bytes));
            if n == 1 {
                trf("{n} file · {size}", &[("n", &n), ("size", &size)])
            } else {
                trf("{n} files · {size}", &[("n", &n), ("size", &size)])
            }
        })
        .weak(),
    );

    ui.add_space(theme::SUBSECTION_GAP);
    let selected = state
        .inventory
        .selected_archive_id
        .as_deref()
        .and_then(|selected| rows.iter().find(|row| row.entry.archive_id == selected))
        .cloned();
    let mut action = None;
    let total_width = ui.available_width();
    if total_width < 760.0 {
        // Narrow: the table on top in its own scroll, details below.
        let height = (ui.available_height() * 0.55).max(200.0);
        ui.allocate_ui(egui::vec2(total_width, height), |ui| {
            ui.set_max_height(height);
            table::show(ui, &rows, &mut state.inventory);
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .id_salt("inventory-details-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                action = details::show(ui, selected.as_ref());
            });
    } else {
        let detail_width = 300.0_f32.min((total_width * 0.38).max(250.0));
        let table_width = (total_width - detail_width - theme::SECTION_GAP).max(360.0);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width(table_width);
                table::show(ui, &rows, &mut state.inventory);
            });
            ui.separator();
            ui.vertical(|ui| {
                ui.set_width(detail_width);
                egui::ScrollArea::vertical()
                    .id_salt("inventory-details-scroll")
                    .show(ui, |ui| {
                        action = details::show(ui, selected.as_ref());
                    });
            });
        });
    }

    if let (Some(action), Some(row)) = (action, selected) {
        match action {
            InventoryAction::Restore => {
                state.restore.manifest = row.entry.manifest_source;
                state.files_section = FilesSection::Restore;
            }
            InventoryAction::Verify => {
                state.verify.manifest = row.entry.manifest_source;
                state.page = crate::gui::state::Page::Maintenance;
                state.maintenance_section = crate::gui::state::MaintenanceSection::Archive;
            }
            InventoryAction::Status => {
                state.status.manifest = row.entry.manifest_source;
                state.page = crate::gui::state::Page::Maintenance;
                state.maintenance_section = crate::gui::state::MaintenanceSection::Archive;
            }
        }
    }
}
