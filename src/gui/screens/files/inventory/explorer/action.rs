//! What the user asked the explorer to do this frame; applied after drawing.

use super::sort::SortKey;

/// One user request produced while drawing the explorer (clicks, keys, menus).
/// Collected by `explorer::show` and applied afterwards by `ExplorerState::apply`;
/// `History` requests are passed up to the history views instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    /// Single click: select an entry by path.
    Select(String),
    SelectWith {
        path: String,
        toggle: bool,
        range: bool,
    },
    /// Double click / Enter on a folder.
    Open(String),
    /// Enter: open the selected entry if it is a folder.
    OpenSelected,
    /// Breadcrumb segment.
    Goto(String),
    /// An exact virtual drive path entered by the user.
    GoPath(String),
    /// A search result's folder: open it and select the result.
    Reveal(String),
    /// Back button / Alt+Left: return to the previous folder.
    Back,
    /// Forward button / Alt+Right: redo a Back.
    Forward,
    /// Up button / Backspace: open the parent folder.
    Up,
    /// Column header click: sort by this key (toggles direction on the active key).
    Sort(SortKey),
    /// Arrow keys: move the selection by this many rows.
    Move(isize),
    /// Versions, rollback: handled by the history views, not the explorer.
    History(HistoryRequest),
}

pub(super) fn select(ui: &eframe::egui::Ui, path: &str) -> Action {
    let (toggle, range) = ui.input(|input| (input.modifiers.command, input.modifiers.shift));
    if toggle || range {
        Action::SelectWith {
            path: path.into(),
            toggle,
            range,
        }
    } else {
        Action::Select(path.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BatchSource {
    Exact(String),
    Folder,
    Pending,
    Conflict,
    Unknown,
}

/// What the explorer asks the trash/versions/rollback views to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HistoryRequest {
    /// The versions panel of a file (explorer path).
    Versions(String),
    /// Save the precise published revision, not whatever is current at completion.
    CopyLocal {
        path: String,
        revision: String,
    },
    CopyBatch(Vec<(String, BatchSource)>),
    #[cfg(windows)]
    PrepareWindowsDrag {
        path: String,
        revision: String,
    },
    /// The rollback dialog of a folder (explorer path, `""` = whole drive).
    Rollback(String),
}
