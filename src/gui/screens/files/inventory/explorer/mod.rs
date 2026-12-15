//! Library › Drive files as a read-only file explorer: one folder at a
//! time with a path bar, history, sortable columns, a List or Icons view
//! and metadata search in the folder or the whole drive. Search is read-only: nothing
//! is opened, downloaded or changed.

mod action;
mod breadcrumb;
mod columns;
mod context;
mod details;
mod icons;
mod keys;
mod list;
mod nav;
mod navbar;
pub(crate) mod paint;
#[cfg(any(test, debug_assertions))]
pub(crate) mod sample;
mod scroll;
mod search;
mod sort;
mod state;
mod summary;
mod sync_badge;

pub(crate) use action::{BatchSource, HistoryRequest};
pub(crate) use state::{ExplorerState, ViewMode};
pub(crate) use summary::{files_label, folders_label};

use super::drive_state::DriveTree;
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use eframe::egui;
use summary::FolderSummary;

/// Room kept below the list for the details and summary lines.
const FOOTER: f32 = 64.0;

/// A file with one observed published revision can be downloaded directly.
/// Pending and conflicted paths have to use the explicit version panel.
pub(crate) fn copy_request(tree: &DriveTree, path: &str) -> Option<HistoryRequest> {
    let id = tree.find(path)?;
    let file = tree.versions.get(path)?;
    if tree.nodes[id].is_dir || file.conflict.is_some() || file.pending.is_some() {
        return None;
    }
    Some(HistoryRequest::CopyLocal {
        path: path.to_owned(),
        revision: file.visible.as_ref()?.id.clone(),
    })
}

#[derive(Clone)]
struct CopyDrag {
    pool: String,
    path: String,
    request: HistoryRequest,
}

fn start_drag(response: &egui::Response, pool: &str, tree: &DriveTree, path: &str) {
    if response.drag_started() {
        if let Some(request) = copy_request(tree, path) {
            response.dnd_set_drag_payload(CopyDrag {
                pool: pool.into(),
                path: path.into(),
                request,
            });
        }
    }
}

fn copy_drop(ui: &mut egui::Ui, pool: &str, tree: &DriveTree) -> Option<HistoryRequest> {
    let (_, drop) = ui.dnd_drop_zone::<CopyDrag, _>(egui::Frame::group(ui.style()), |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.strong(tr("Copy to this PC"));
            ui.weak(tr("Drag a file from this list here to save a local copy."));
        });
    });
    let drag = drop?;
    accept_copy_drag(pool, tree, &drag)
}

fn accept_copy_drag(pool: &str, tree: &DriveTree, drag: &CopyDrag) -> Option<HistoryRequest> {
    (drag.pool == pool && copy_request(tree, &drag.path).as_ref() == Some(&drag.request))
        .then(|| drag.request.clone())
}

/// Draws the explorer; returns a request for the versions panel or the
/// rollback dialog when the user asked for one.
pub(crate) fn show(
    ui: &mut egui::Ui,
    pool: &str,
    tree: &DriveTree,
    state: &mut ExplorerState,
    query: &mut String,
) -> Option<HistoryRequest> {
    state.sync(tree);
    let folder = tree.folder(state.nav.current()).unwrap_or(None);
    let global = search::is_global(query, state.search_all);
    let search::Results {
        mut rows,
        duplicate_groups,
        files_only,
    } = search::run(tree, folder, query, state.search_all);
    state.sort.apply(tree, &mut rows);
    state.prune_selection(tree, &rows);

    let mut action = navbar::show(ui, pool, &state.nav);
    if let Some(path) = address_entry(ui, state) {
        action = Some(action::Action::GoPath(path));
    }
    if let Some(request) = copy_drop(ui, pool, tree) {
        return Some(request);
    }
    let selected = state
        .selected
        .as_deref()
        .and_then(|path| tree.find(path))
        .filter(|id| rows.contains(id));
    if let Some(count) = duplicate_groups {
        ui.horizontal_wrapped(|ui| {
            ui.strong(trf("Duplicate groups: {n}", &[("n", &count)]));
            if let Some(id) = selected {
                ui.menu_button(tr("Paths with the same content"), |ui| {
                    ui.set_max_width(420.0);
                    egui::ScrollArea::vertical()
                        .max_height(250.0)
                        .show(ui, |ui| {
                            for path in search::matching_paths(tree, &rows, id) {
                                ui.add(egui::Label::new(path).wrap());
                            }
                        });
                });
            }
            ui.weak(tr("Logical sizes only, not reclaimable space."));
        });
    }
    ui.add_space(theme::SUBSECTION_GAP);
    let height = (ui.available_height() - FOOTER - 3.0 * list::ROW).max(100.0);
    let grid = state.view == ViewMode::Icons;
    theme::card(ui).inner_margin(8).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let vertical = if grid {
            icons::columns(ui.available_width())
        } else {
            1
        };
        if action.is_none() && state.address.is_none() {
            if let Some(key) = keys::read(ui, vertical, grid) {
                let hidden = matches!(key, action::Action::OpenSelected)
                    && !state
                        .selected
                        .as_deref()
                        .is_some_and(|path| rows.iter().any(|&id| path == tree.nodes[id].path));
                if !hidden {
                    action = Some(key);
                }
            }
        }
        if rows.is_empty() {
            let empty = if query.trim().is_empty() {
                tr("This folder is empty.")
            } else if files_only {
                tr("No files match these filters.")
            } else {
                tr("No names match the search.")
            };
            ui.label(egui::RichText::new(empty).weak());
            return;
        }
        let clicked = if grid {
            icons::show(ui, pool, tree, &rows, state, height)
        } else {
            list::show(ui, pool, tree, &rows, state, global, height)
        };
        if clicked.is_some() {
            action = clicked;
        }
    });

    let summary = if query.trim().is_empty() {
        FolderSummary::of(tree, folder).label()
    } else {
        let n = rows.len();
        let found = if n == 1 {
            trf("{n} match", &[("n", &n)])
        } else {
            trf("{n} matches", &[("n", &n)])
        };
        let size = crate::presentation::format_bytes(search::logical_bytes(tree, &rows));
        let total = trf("Logical total (files only): {size}", &[("size", &size)]);
        format!("{found} · {total}")
    };
    details::show(ui, tree, selected, &summary, global, &mut action);
    if state.selection.len() > 1 {
        use action::BatchSource;
        let items: Vec<_> = rows
            .iter()
            .filter_map(|&id| {
                let node = &tree.nodes[id];
                state.selection.contains(&node.path).then(|| {
                    let source = if node.is_dir {
                        BatchSource::Folder
                    } else {
                        match copy_request(tree, &node.path) {
                            Some(HistoryRequest::CopyLocal { revision, .. }) => {
                                BatchSource::Exact(revision)
                            }
                            _ => match sync_badge::Badge::of(tree.versions.get(&node.path)) {
                                sync_badge::Badge::Conflict => BatchSource::Conflict,
                                sync_badge::Badge::Local | sync_badge::Badge::Waiting => {
                                    BatchSource::Pending
                                }
                                _ => BatchSource::Unknown,
                            },
                        }
                    };
                    (node.path.clone(), source)
                })
            })
            .collect();
        let count = items
            .iter()
            .filter(|(_, item)| matches!(item, BatchSource::Exact(_)))
            .count();
        let button = ui
            .add_enabled(
                count != 0,
                egui::Button::new(trf("Save {n} selected local copies…", &[("n", &count)])),
            )
            .on_disabled_hover_text(tr("Selected items have no eligible version to save."));
        if button.clicked() {
            return Some(HistoryRequest::CopyBatch(items));
        }
    }

    match action {
        Some(action::Action::History(request)) => return Some(request),
        Some(action) => {
            state.apply(action, tree, &rows, query);
            ui.ctx().request_repaint();
        }
        None => {}
    }
    None
}

#[cfg(test)]
mod copy_tests {
    use super::*;
    use crate::pool::browse::{FileVersion, LocalChange, ObservedRevision};

    #[test]
    fn copy_drag_pins_the_pool_path_and_revision() {
        let mut browse = sample::browse();
        let selected = "notes.txt";
        browse.versions.insert(
            selected.into(),
            FileVersion {
                visible: Some(ObservedRevision {
                    id: "original-id".into(),
                    worker: "peer".into(),
                }),
                ..Default::default()
            },
        );
        let model = DriveTree::build(browse.clone());
        let request = copy_request(&model, selected).unwrap();
        let drag = CopyDrag {
            pool: "home".into(),
            path: selected.into(),
            request: request.clone(),
        };
        assert_eq!(accept_copy_drag("home", &model, &drag), Some(request));
        assert!(accept_copy_drag("other", &model, &drag).is_none());
        browse
            .versions
            .get_mut(selected)
            .unwrap()
            .visible
            .as_mut()
            .unwrap()
            .id = "new-id".into();
        assert!(accept_copy_drag("home", &DriveTree::build(browse.clone()), &drag).is_none());
        browse.versions.get_mut(selected).unwrap().pending = Some(LocalChange::Saved);
        assert!(copy_request(&DriveTree::build(browse), selected).is_none());
    }
}

fn address_entry(ui: &mut egui::Ui, state: &mut ExplorerState) -> Option<String> {
    let shortcut = ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::L));
    let opening = shortcut || ui.small_button(tr("Go to path…")).clicked();
    if opening {
        state.address = Some(format!("/{}", state.nav.current()));
        state.bad_address = false;
    }
    let address = state.address.as_mut()?;
    let mut cancel = false;
    let mut go = false;
    ui.horizontal_wrapped(|ui| {
        let response = ui.add(
            egui::TextEdit::singleline(address)
                .hint_text(tr("Drive path"))
                .desired_width(240.0),
        );
        if opening {
            response.request_focus();
        }
        go = ui.small_button(tr("Go to path")).clicked()
            || ((response.has_focus() || response.lost_focus())
                && ui.input(|i| i.key_pressed(egui::Key::Enter)));
        cancel = ui.small_button(tr("Cancel")).clicked()
            || (response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)));
    });
    if cancel {
        state.address = None;
        state.bad_address = false;
        return None;
    }
    if state.bad_address {
        ui.weak(tr("That path is not in this drive listing."));
    }
    go.then(|| address.clone())
}
