//! Library › Drive files: a read-only explorer of the selected pool's
//! drive, listed from the pool's cloud metadata on a background thread.

use super::drive_state::{DriveForm, DriveLoad, DriveTree};
use super::explorer::{self, files_label, folders_label, ExplorerState, ViewMode};
use super::history::{self, HistoryForm};
use crate::gui::i18n::{tr, trf};
use crate::gui::task::TaskRunner;
use crate::gui::theme;
use crate::gui::widgets::{status_badge, StatusTone};
use crate::presentation::format_bytes;
use eframe::egui;

/// Toolbar items after the pool picker: Files/Trash, Refresh, search and
/// status.
pub(crate) fn toolbar(ui: &mut egui::Ui, form: &mut DriveForm, rclone: &str) {
    // Keep a mounted pool's listing current while the page is shown.
    ui.ctx()
        .request_repaint_after(super::drive_state::MOUNTED_REFRESH);
    if form.poll() | history::poll(&mut form.history, &form.pool, rclone) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }
    if !form.is_loading() && (form.history.refresh_drive.remove(&form.pool) || form.needs_load()) {
        form.start(rclone);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }
    let loading = form.is_loading();
    let trash = &mut form.history.trash_open;
    ui.selectable_value(trash, false, format!("📁 {}", tr("Files")))
        .on_hover_text(tr("The folders and files on the drive."));
    ui.selectable_value(trash, true, format!("🗑 {}", tr("Trash")))
        .on_hover_text(tr("Deleted files and folders, to restore them."));
    let trash = *trash;
    if trash {
        let reading = form
            .history
            .get(&form.pool)
            .is_some_and(|s| s.trash.is_loading());
        if ui
            .add_enabled(
                !form.pool.is_empty() && !reading,
                egui::Button::new(tr("Refresh")),
            )
            .on_hover_text(tr("Read the trash again."))
            .clicked()
        {
            form.history.pool(&form.pool).trash.stale = true;
        }
        ui.add(
            egui::TextEdit::singleline(&mut form.query)
                .hint_text(tr("Search the trash…"))
                .desired_width(200.0),
        );
        if !form.query.is_empty() && ui.button(tr("Clear")).clicked() {
            form.query.clear();
        }
        return;
    }
    if ui
        .add_enabled(
            !form.pool.is_empty() && !loading,
            egui::Button::new(tr("Refresh")),
        )
        .on_hover_text(tr("List the drive again from the pool's cloud metadata."))
        .clicked()
    {
        form.start(rclone);
    }
    if form.needs_refresh() {
        form.refresh_mounted();
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    } else if form.needs_cloud_refresh() {
        form.start(rclone);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }
    let hint = if form.explorer.search_all {
        tr("Search all folders…")
    } else {
        tr("Search this folder…")
    };
    let mut changed = ui
        .add(
            egui::TextEdit::singleline(&mut form.query)
                .hint_text(hint)
                .desired_width(200.0),
        )
        .changed();
    if !form.query.is_empty() && ui.button(tr("Clear")).clicked() {
        form.query.clear();
        changed = true;
    }
    changed |= ui
        .checkbox(&mut form.explorer.search_all, tr("Search all folders"))
        .on_hover_text(tr(
            "Search the whole drive by name instead of the current folder.",
        ))
        .changed();
    super::filters::search_help(ui, true);
    match super::query::Query::parse(&form.query) {
        None => {
            ui.label(tr("Invalid search filter or range. See Search tips."));
        }
        Some(q) if !q.duplicates => {
            if ui.button(tr("Find duplicates")).clicked() {
                if !form.query.is_empty() {
                    form.query.push(' ');
                }
                form.query.push_str("dup:yes");
                changed = true;
            }
        }
        Some(_) => {}
    }
    if changed {
        let parts = form.parts();
        if let Some(DriveLoad::Ready(tree)) = parts.load {
            parts.explorer.filter_selection(tree, parts.query);
        }
    }
    let view = &mut form.explorer.view;
    ui.selectable_value(view, ViewMode::List, format!("☰ {}", tr("List")));
    ui.selectable_value(view, ViewMode::Icons, format!("▦ {}", tr("Icons")));
    if loading {
        ui.spinner();
        // A listing already shown stays; the spinner says it is re-read.
        if !matches!(form.current(), Some(DriveLoad::Ready(_))) {
            ui.label(tr("Loading…"));
            return;
        }
    }
    // Frame-based badges do not reserve their padded width before wrapping.
    // Leave room for the longest localized state after a populated search box.
    if form.current().is_some() && ui.available_rect_before_wrap().width() < 128.0 {
        ui.end_row();
    }
    match form.current() {
        Some(DriveLoad::Ready(tree)) if tree.mode == "none" => {
            status_badge(ui, tr("No drive"), StatusTone::Neutral);
        }
        Some(DriveLoad::Ready(tree)) => {
            status_badge(ui, tr("Drive"), StatusTone::Success);
            // Kept on one line: it moves to the next row as a whole.
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!(
                        "{} · {} · {}",
                        folders_label(tree.dirs),
                        files_label(tree.files),
                        format_bytes(tree.bytes)
                    ))
                    .weak(),
                )
                .extend(),
            );
        }
        Some(DriveLoad::Failed(_)) => status_badge(ui, tr("Error"), StatusTone::Error),
        None => {}
    }
}

/// The explorer or the trash (or the loading / error / empty state) below
/// the toolbar, and the history dialogs.
pub(crate) fn body(ui: &mut egui::Ui, form: &mut DriveForm, task: &mut TaskRunner, rclone: &str) {
    if form.pool.is_empty() {
        theme::hint(
            ui,
            tr("Pick a pool to browse the folders and files on its drive."),
        );
        return;
    }
    let mut retry = false;
    let loading = form.is_loading();
    let freshness = form.freshness();
    let actions_ready = form.history_actions_ready();
    let resolve_ready = actions_ready
        && form
            .mounted_stamp()
            .is_some_and(|stamp| stamp.writable_native);
    let parts = form.parts();
    let tree = match parts.load {
        Some(DriveLoad::Ready(tree)) => Some(tree),
        _ => None,
    };
    if parts.history.trash_open {
        history::trash(ui, parts.history, parts.pool, parts.query, task, rclone);
    } else {
        match parts.load {
            None => theme::hint(ui, tr("Reading the pool's drive metadata…")),
            Some(DriveLoad::Failed(error)) => {
                let error = trf(
                    "The drive could not be listed: {error}",
                    &[("error", error)],
                );
                ui.colored_label(theme::error_colors(ui.visuals().dark_mode).1, error);
                retry = ui
                    .add_enabled(!loading, egui::Button::new(tr("Retry")))
                    .clicked();
            }
            Some(DriveLoad::Ready(tree)) => drive_view(
                ui,
                parts.pool,
                tree,
                freshness.as_deref(),
                actions_ready,
                resolve_ready,
                parts.explorer,
                parts.query,
                parts.history,
                task,
                rclone,
            ),
        }
    }
    history::dialogs(ui.ctx(), parts.history, parts.pool, tree, task, rclone);
    if retry {
        form.start(rclone);
    }
}

/// Width of the versions panel next to the explorer.
const VERSIONS_WIDTH: f32 = 340.0;
/// Below this width the versions panel replaces the explorer.
const VERSIONS_BESIDE_MIN: f32 = 860.0;

/// The drive explorer of a loaded pool: freshness line, history notices,
/// listing notes, then the explorer, the versions panel or both side by side
/// (by window width). Clicked history requests open the history views.
#[allow(clippy::too_many_arguments)]
fn drive_view(
    ui: &mut egui::Ui,
    pool: &str,
    tree: &DriveTree,
    freshness: Option<&str>,
    actions_ready: bool,
    resolve_ready: bool,
    explorer: &mut ExplorerState,
    query: &mut String,
    history: &mut HistoryForm,
    task: &mut TaskRunner,
    rclone: &str,
) {
    if let Some(freshness) = freshness {
        ui.add(egui::Label::new(egui::RichText::new(freshness).small().weak()).wrap());
    }
    if tree.mode == "none" {
        #[cfg(windows)]
        history.windows_drag.clear();
        theme::hint(
            ui,
            tr("This pool has no drive yet (mount it once from Drive)."),
        );
        return;
    }
    #[cfg(windows)]
    history.windows_drag.show(ui, pool, tree);
    if let Some((success, text)) = history
        .get(pool)
        .and_then(|state| state.notice.clone())
        .filter(|_| history.rollback.is_none())
    {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(&text).color(if success {
                theme::success_colors(ui.visuals().dark_mode).1
            } else {
                theme::error_colors(ui.visuals().dark_mode).1
            }));
            if ui.small_button("×").on_hover_text(tr("Close")).clicked() {
                history.pool(pool).notice = None;
            }
        });
    }
    if let Some(copy) = history
        .get(pool)
        .and_then(|state| state.exported_path.as_ref())
    {
        if ui
            .small_button(tr("Copy saved file location"))
            .on_hover_text(copy.display().to_string())
            .clicked()
        {
            ui.ctx().copy_text(copy.display().to_string());
        }
    }
    if !tree.notes.is_empty() {
        egui::CollapsingHeader::new(trf("Notes ({n})", &[("n", &tree.notes.len())]))
            .id_salt(("library-drive-notes", pool))
            .show(ui, |ui| {
                for note in &tree.notes {
                    ui.label(egui::RichText::new(note).weak());
                }
            });
    }
    if tree.nodes.is_empty() && history.versions.is_none() {
        theme::card(ui).show(ui, |ui| {
            ui.strong(tr("The drive is empty."));
            theme::hint(ui, tr("Add files in the mounted drive, finish syncing, then refresh this list."));
        });
        return;
    }
    let width = ui.available_width();
    let observed = history
        .versions
        .as_ref()
        .and_then(|panel| tree.versions.get(panel.path.trim_start_matches('/')));
    let request = if history.versions.is_none() {
        explorer::show(ui, pool, tree, explorer, query)
    } else if width < VERSIONS_BESIDE_MIN {
        history::versions(
            ui,
            history,
            task,
            rclone,
            true,
            observed,
            actions_ready,
            resolve_ready,
        );
        None
    } else {
        let height = ui.available_height();
        let gap = theme::SUBSECTION_GAP;
        let side = VERSIONS_WIDTH.min(width * 0.4);
        let mut request = None;
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(width - side - gap, height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(width - side - gap);
                    request = explorer::show(ui, pool, tree, explorer, query);
                },
            );
            ui.allocate_ui_with_layout(
                egui::vec2(side, height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(side);
                    history::versions(
                        ui,
                        history,
                        task,
                        rclone,
                        false,
                        observed,
                        actions_ready,
                        resolve_ready,
                    );
                },
            );
        });
        request
    };
    history.batch.show(ui, pool);
    if let Some(request) = request {
        if matches!(request, explorer::HistoryRequest::CopyBatch(_)) && !actions_ready {
            history.pool(pool).notice = Some((
                false,
                tr("Refresh the drive before saving selected copies.").into(),
            ));
        } else {
            history::open(history, pool, request, tree, rclone);
        }
    }
}
