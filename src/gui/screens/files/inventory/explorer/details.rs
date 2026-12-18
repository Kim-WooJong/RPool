//! The line under the list: the selected entry, then the folder summary.

use super::action::{Action, HistoryRequest};
use super::summary::{icon, items_label, type_label};
use crate::gui::i18n::tr;
use crate::gui::screens::files::inventory::drive_state::DriveTree;
use crate::presentation::format_bytes;
use eframe::egui;

/// Draws the details line: the selected entry's path, size/item count and type
/// (plus "Show in folder" for drive-wide search and a Versions… button for files),
/// then the `summary` text. Called by `explorer::show` below the list.
pub(crate) fn show(
    ui: &mut egui::Ui,
    tree: &DriveTree,
    selected: Option<usize>,
    summary: &str,
    global: bool,
    action: &mut Option<Action>,
) {
    ui.horizontal_wrapped(|ui| match selected {
        Some(id) => {
            let node = &tree.nodes[id];
            ui.label(format!("{} {}", icon(node.is_dir), node.path));
            let size = if node.is_dir {
                format!(
                    "{} · {}",
                    items_label(node.children.len()),
                    format_bytes(node.size)
                )
            } else {
                format_bytes(node.size)
            };
            ui.weak(format!(
                "· {size} · {}",
                type_label(&node.name, node.is_dir)
            ));
            if global && ui.link(tr("Show in folder")).clicked() {
                *action = Some(Action::Reveal(node.path.clone()));
            }
            if let Some(version) = tree.versions.get(&node.path).filter(|_| !node.is_dir) {
                super::super::history::live_version::summary(ui, version);
            }
            if ui.small_button(if node.is_dir { tr("Open") } else { tr("Open file") }).clicked() {
                *action = Some(Action::Open(node.path.clone()));
            }
            if let Some(copy) = super::copy_request(tree, &node.path) {
                if ui.small_button(tr("Save local copy…")).clicked() {
                    *action = Some(Action::History(copy.clone()));
                }
                #[cfg(windows)]
                if let HistoryRequest::CopyLocal { path, revision } = copy {
                    if ui
                        .small_button(tr("Prepare Windows Explorer drag…"))
                        .clicked()
                    {
                        *action = Some(Action::History(HistoryRequest::PrepareWindowsDrag {
                            path,
                            revision,
                        }));
                    }
                }
            }
            if !node.is_dir
                && ui
                    .small_button(format!("🕘 {}", tr("Versions…")))
                    .on_hover_text(tr("Earlier versions of this file, to restore one."))
                    .clicked()
            {
                *action = Some(Action::History(HistoryRequest::Versions(node.path.clone())));
            }
        }
        None => {
            ui.weak(tr("Nothing selected"));
        }
    });
    ui.weak(summary);
}
