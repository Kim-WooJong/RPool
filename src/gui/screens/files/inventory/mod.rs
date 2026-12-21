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
mod explorer_delete;
mod explorer_move;
/// Search and coding filter of the archives table.
mod filters;
mod folder_checkpoints;
pub(crate) mod history;
/// Named, shared references outside the original drive namespace.
mod links;
/// One-use metadata comparison; never a source for normal Explorer actions.
mod matched;
/// Exact-version, local-first pinning for one selected Explorer item.
mod offline;
mod open_file;
mod organize;
mod workspace;
/// The "Rebuild inventory" panel.
mod rebuild;
mod shared_collections;
mod query;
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
    // Before the normal toolbar: it can start a listing, even without a click.
    if matched::show(ui, state, task.is_running()) {
        return;
    }
    let form = &mut state.inventory.drive;
    if form.explorer_delete.running() {
        // No other Explorer commands or workspace close while the confirmed
        // transaction is in flight. The app still owns page navigation.
        form.explorer_delete.show_status(ui, &form.pool);
        return;
    }
    if form.links.active() {
        if state.mount.has_multiple_workspaces(&form.pool) {
            form.suspend_ambiguous_mount_view();
            return;
        }
        let blocked = deletion_blocked(form, task.is_running() || state.protection.busy());
        show_links(ui, form, &state.settings.rclone, blocked);
        return;
    }
    if form.links.busy() {
        ui.spinner();
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        return;
    }
    if form.organize.active() {
        let blocked = deletion_blocked(form, task.is_running() || state.protection.busy());
        organize::show(ui, form, &state.mount, &state.settings.rclone, &state.pool_names, blocked);
        return;
    }
    let mut open_drive = false;
    let mut open_checkpoints = false;
    let mut open_collections = false;
    let mut open_links = false;
    let mut ambiguous = false;
    let mut matching = false;
    toolbar(ui, |ui| {
        pool_picker(ui, &state.pool_names, &mut state.inventory.drive);
        matching = matched::button(ui, state, task.is_running());
        if matching {
            return;
        }
        let form = &mut state.inventory.drive;
        ambiguous = state.mount.has_multiple_workspaces(&form.pool);
        if ambiguous {
            return;
        }
        if !form.workspace.owns(&form.pool) || crate::drive_history::app_session::session_id(&form.pool).is_some() {
            drive::toolbar(ui, form, &state.settings.rclone);
        }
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
                "Open a writable workspace to manage files.",
            ))
            .clicked();
        open_collections = ui
            .add_enabled(
                !form.pool.is_empty() && !form.shared_collections.is_open(&form.pool),
                egui::Button::new(tr("Shared collections…")),
            )
            .clicked();
        let links_allowed = !form.pool.is_empty() && !form.is_loading()
            && !form.explorer_delete_probe_pending() && !form.organize.busy()
            && form.explorer.open_request.is_none()
            && !deletion_blocked(form, task.is_running() || state.protection.busy());
        open_links = ui.add_enabled(links_allowed, egui::Button::new(tr("File links…"))).clicked();
        open_drive = ui
            .add_enabled(!form.pool.is_empty(), egui::Button::new(tr("Open Drive")))
            .clicked();
    });
    if matching {
        return;
    }
    let form = &mut state.inventory.drive;
    let mounted = state.mount.mounted_sessions().iter().any(|s| s.pool == form.pool)
        || form.current().is_some_and(|v| matches!(v, drive_state::DriveLoad::Ready(t) if t.mode == "v6-mounted"));
    let busy = task.is_running() || form.offline.busy() || form.folder_checkpoints.busy()
        || form.drive_drop.running() || form.new_folder.running() || form.explorer_move.reviewing()
        || form.opening.busy();
    if form.workspace.show(ui, &form.pool, &mut state.mount, &mut state.settings, mounted, busy) {
        form.suspend_ambiguous_mount_view();
        return;
    }
    if ambiguous {
        form.suspend_ambiguous_mount_view();
        theme::hint(ui, tr("Multiple workspaces for this pool are mounted; unmount the others before browsing this view"));
        return;
    }
    if open_links {
        form.explorer_delete.cancel();
        form.workspace.cancel_review();
        form.offline.leave();
        form.links.open(ui.ctx(), &form.pool, &state.settings.rclone);
        return;
    }
    if open_drive {
        form.explorer_delete.cancel();
        form.offline.leave();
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
    if open_collections {
        form.explorer_delete.cancel();
        form.shared_collections.open(ui.ctx(), &form.pool, &state.settings.rclone);
    }
    if open_checkpoints {
        form.explorer_delete.cancel();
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
        form.explorer_delete.cancel();
        form.offline.leave();
        return;
    }
    form.explorer_delete.show_status(ui, &form.pool);
    if state.pool_names.is_empty() {
        form.explorer_delete.cancel();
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
            form.refresh_after_change(ui.ctx());
        }
        let can_drop = can_drop && !form.explorer_move.reviewing();
        if can_drop && !form.archive_drop.reviewing() && !form.drive_drop.reviewing() {
            let stamp = form.mounted_stamp();
            if form
                .new_folder
                .show(ui, &form.pool, form.explorer.nav.current(), stamp)
            {
                form.refresh_after_change(ui.ctx());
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
                form.refresh_after_change(ui.ctx());
            }
        } else {
            form.drive_drop.cancel_review();
        }
        if can_drop
            && !form.drive_drop.reviewing()
            && !form.new_folder.reviewing()
            && archive_drop::show(ui, &mut form.archive_drop, &form.pool, &mut state.upload)
        {
            form.explorer_delete.cancel();
            form.offline.leave();
            state.files_section = FilesSection::Upload;
            state.page = crate::gui::state::Page::Files;
            return;
        }
        shared_collections_panel(ui, form, &state.settings.rclone);
        let blocked = deletion_blocked(form, task.is_running() || state.protection.busy());
        if organize::button(ui, form, &state.mount, &state.settings.rclone, &state.pool_names, blocked) {
            form.explorer_delete.cancel();
            return;
        }
        explorer_delete::button(ui, form, blocked);
        let active = mounted || form.workspace.owns(&form.pool);
        if !offline::show(ui, form, &state.settings.rclone, active, task.is_running()) {
            drive::body(ui, form, task, &state.settings.rclone);
            open_file::show(ui, form, &state.settings.rclone);
            let blocked = deletion_blocked(form, task.is_running() || state.protection.busy());
            explorer_delete::review(ui, form, blocked);
        } else {
            form.explorer_delete.cancel();
        }
    }
}

/// Only a fresh backend resolution plus this PC's exact published selection
/// may reach the ordinary open review. Neither navigation nor a response
/// dispatches an OS viewer or opens a path supplied by link metadata.
fn show_links(ui: &mut egui::Ui, form: &mut drive_state::DriveForm, rclone: &str, blocked: bool) {
    let selection = form.explorer.single_selection().and_then(|path| {
        form.published_revision(path).map(|revision| (path.to_owned(), revision))
    });
    let Some(intent) = form.links.show(ui, &form.pool, rclone, selection, blocked) else { return };
    if blocked || form.published_revision(&intent.original).as_deref() != Some(&intent.revision)
        || !form.reveal_file(&intent.original)
    {
        form.links.report(tr("The file changed or its listing is not current; it was not revealed."));
        return;
    }
    form.links.leave();
    if intent.open {
        open_file::review_link(form, &intent.original, &intent.revision, rclone);
    }
    ui.ctx().request_repaint();
}

fn deletion_blocked(form: &mut drive_state::DriveForm, busy: bool) -> bool {
    busy || form.history.trash_open
        || form.history.versions.is_some()
        || form.history.rollback.is_some()
        || form.history.dialog.is_some()
        || form.history.running.is_some()
        || form.history.export.is_some()
        || form.history.batch.poll()
        || form.history.refresh_drive.contains(&form.pool)
        || form.archive_drop.reviewing()
        || form.drive_drop.reviewing()
        || form.drive_drop.running()
        || form.new_folder.reviewing()
        || form.new_folder.running()
        || form.explorer_move.reviewing()
        || form.folder_checkpoints.busy()
        || form.offline.reviewing()
        || form.offline.busy()
        || form.opening.busy()
        || form.shared_collections.is_open(&form.pool)
}

/// The shared collections panel of the Explorer's pool. Add uses the single
/// selection only while the latest listing shows one published revision of it;
/// preview and reveal only while it still shows the registered revision.
fn shared_collections_panel(ui: &mut egui::Ui, form: &mut drive_state::DriveForm, rclone: &str) {
    use shared_collections::{Intent, Selection};
    let selection = match form.explorer.single_selection() {
        None => Selection::None,
        Some(path) => match form.published_revision(path) {
            Some(revision) => Selection::Ready {
                path: path.to_owned(),
                revision,
            },
            None if form
                .current()
                .is_some_and(|load| matches!(load, drive_state::DriveLoad::Ready(tree) if tree.find(path).is_some_and(|id| !tree.nodes[id].is_dir))) =>
            {
                Selection::Unpublished(path.to_owned())
            }
            None => Selection::None,
        },
    };
    let current: std::collections::BTreeMap<String, String> = form
        .shared_collections
        .watched_paths()
        .into_iter()
        .filter_map(|path| {
            form.published_revision(&path)
                .map(|revision| (path, revision))
        })
        .collect();
    let reveal_allowed = !form.history.trash_open
        && form.history.versions.is_none()
        && form.history.rollback.is_none()
        && form.history.dialog.is_none();
    let pool = form.pool.clone();
    let intent =
        form.shared_collections
            .show(ui, &pool, rclone, &selection, &current, reveal_allowed);
    if let Some(Intent::Reveal { path, revision }) = intent {
        // Re-checked against the listing shown now, not the one drawn above.
        let matches = form.published_revision(&path).as_deref() == Some(revision.as_str());
        if !(matches && form.reveal_file(&path)) {
            form.shared_collections.report(
                &pool,
                tr("The file changed or its listing is not current; it was not revealed."),
            );
        }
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
