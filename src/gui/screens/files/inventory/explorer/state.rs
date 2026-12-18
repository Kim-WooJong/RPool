//! Explorer state of one pool's drive and how actions change it.

use super::action::Action;
use super::nav::{parent, Nav, Visit};
use super::sort::Sort;
use crate::gui::screens::files::inventory::drive_state::DriveTree;

/// How the explorer shows a folder's entries; chosen by the List / Icons toggle in `drive.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ViewMode {
    /// Rows with Name / Size / Type columns (`list::show`).
    #[default]
    List,
    /// Grid of large tiles (`icons::show`).
    Icons,
}

/// Last scroll position of the list, to keep a moved selection in view.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct ScrollMemo {
    /// Vertical scroll offset of the list, in points.
    pub(crate) offset: f32,
    /// Visible height of the scroll viewport, in points.
    pub(crate) view: f32,
}

/// Per-pool explorer state, kept in the drive form across frames and reloads.
/// Updated by `ExplorerState::apply`; read by the list/icons views.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExplorerState {
    /// Current folder and Back / Forward history.
    pub(crate) nav: Nav,
    /// Column sort order of the entries.
    pub(crate) sort: Sort,
    /// List or Icons view.
    pub(crate) view: ViewMode,
    /// Path of the selected entry.
    pub(crate) selected: Option<String>,
    /// One user gesture; the parent validates the displayed revision and asks
    /// for confirmation. Never persisted in navigation history.
    pub(crate) open_request: Option<String>,
    pub(super) selection: std::collections::BTreeSet<String>,
    pub(super) anchor: Option<String>,
    /// Search the whole drive instead of the current folder.
    pub(crate) search_all: bool,
    /// Scroll position recorded by the last drawn list or grid.
    pub(crate) scroll: ScrollMemo,
    /// Scroll the selection into view on the next frame.
    pub(crate) reveal: bool,
    pub(super) scroll_to: Option<f32>,
    pub(super) address: Option<String>,
    pub(super) bad_address: bool,
}

impl ExplorerState {
    /// Exact multi-selection in a stable folder view. Do not offer a
    /// destructive batch action while editing a navigation destination.
    pub(crate) fn selected_paths(&self) -> Option<&std::collections::BTreeSet<String>> {
        self.address.is_none().then_some(&self.selection)
    }

    pub(crate) fn single_selection(&self) -> Option<&str> {
        (self.selection.len() <= 1)
            .then(|| self.selected.as_deref())
            .flatten()
    }

    /// Keeps the folder and selection valid for a (re)loaded listing.
    pub(crate) fn sync(&mut self, tree: &DriveTree) {
        let previous = self.nav.current().to_owned();
        self.nav.retain(|path| tree.folder(path).is_some());
        if self.nav.current() != previous {
            self.selection.clear();
            self.selected = None;
            self.anchor = None;
        }
        if self
            .selected
            .as_deref()
            .is_some_and(|path| tree.find(path).is_none())
        {
            self.selected = None;
        }
    }

    /// Applies `action`; `rows` are the entries shown, in display order.
    pub(crate) fn apply(
        &mut self,
        action: Action,
        tree: &DriveTree,
        rows: &[usize],
        query: &mut String,
    ) {
        if matches!(
            action,
            Action::Open(_)
                | Action::OpenSelected
                | Action::Goto(_)
                | Action::GoPath(_)
                | Action::Reveal(_)
                | Action::Back
                | Action::Forward
                | Action::Up
        ) {
            self.nav.view = Visit {
                query: query.clone(),
                search_all: self.search_all,
                selected: self.selected.clone(),
                selection: self.selection.clone(),
                anchor: self.anchor.clone(),
                scroll: self.scroll.offset,
            };
        }
        match action {
            Action::Select(path) => self.select_one(path),
            Action::SelectWith {
                path,
                toggle,
                range,
            } => self.select_many(path, toggle, range, tree, rows),
            Action::Open(path) => self.open(tree, &path, query),
            Action::OpenSelected => {
                if let Some(path) = self.selected.clone() {
                    self.open(tree, &path, query);
                }
            }
            Action::Goto(path) => {
                if tree.folder(&path).is_some() {
                    if self.nav.current() != path || !query.trim().is_empty() {
                        self.nav.open_visit(&path);
                    }
                    self.entered(None, query);
                }
            }
            Action::Reveal(path) => {
                if self.nav.current() != parent(&path) || !query.trim().is_empty() {
                    self.nav.open_visit(parent(&path));
                }
                self.entered(Some(path), query);
            }
            Action::GoPath(input) => {
                let path = input.strip_prefix('/').unwrap_or(&input);
                let path = path.strip_suffix('/').unwrap_or(path);
                let target = if path.is_empty() && (input.is_empty() || input == "/") {
                    Some(("", None))
                } else if crate::mount::namespace::valid_path(path).is_ok() {
                    tree.find(path).map(|id| {
                        if tree.nodes[id].is_dir {
                            (path, None)
                        } else {
                            (parent(path), Some(path.to_owned()))
                        }
                    })
                } else {
                    None
                };
                if let Some((folder, selected)) = target {
                    if folder != self.nav.current() || !query.trim().is_empty() {
                        self.nav.open_visit(folder);
                    }
                    self.entered(selected, query);
                    self.address = None;
                    self.bad_address = false;
                } else {
                    self.bad_address = true;
                }
            }
            Action::Back => {
                if self.nav.back() {
                    self.restore_visit(tree, query);
                }
            }
            Action::Forward => {
                if self.nav.forward() {
                    self.restore_visit(tree, query);
                }
            }
            Action::Up => {
                if let Some(left) = self.nav.up() {
                    self.entered(Some(left), query);
                }
            }
            Action::Sort(key) => self.sort.toggle(key),
            Action::Move(step) => self.step(tree, rows, step),
            // Taken by `explorer::show` before it applies an action.
            Action::History(_) => {}
        }
    }

    /// Folders navigate; files only request a review for this exact selection.
    fn open(&mut self, tree: &DriveTree, path: &str, query: &mut String) {
        if tree.folder(path).is_some_and(|folder| folder.is_some()) {
            self.nav.open(path);
            self.entered(None, query);
        } else if tree.find(path).is_some_and(|id| !tree.nodes[id].is_dir) {
            self.select_one(path.to_owned());
            self.open_request = Some(path.to_owned());
        }
    }

    /// A new folder is shown: clear the search and select `selected`.
    fn entered(&mut self, selected: Option<String>, query: &mut String) {
        query.clear();
        self.reveal = selected.is_some();
        self.scroll_to = (!self.reveal).then_some(0.0);
        self.selection = selected.iter().cloned().collect();
        self.anchor.clone_from(&selected);
        self.selected = selected;
    }

    fn restore_visit(&mut self, tree: &DriveTree, query: &mut String) {
        query.clone_from(&self.nav.view.query);
        self.search_all = self.nav.view.search_all;
        self.selected = self
            .nav
            .view
            .selected
            .clone()
            .filter(|path| tree.find(path).is_some());
        self.selection = self.nav.view.selection.clone();
        self.anchor = self.nav.view.anchor.clone();
        self.scroll_to = Some(self.nav.view.scroll);
        self.reveal = false;
    }

    fn select_one(&mut self, path: String) {
        self.selection.clear();
        self.selection.insert(path.clone());
        self.anchor = Some(path.clone());
        self.selected = Some(path);
    }

    /// The move toolbar consumes the selection before the list renders.
    /// Recheck it immediately on a scope or filter edit, even if a narrow
    /// versions panel is currently replacing the list.
    pub(crate) fn filter_selection(&mut self, tree: &DriveTree, query: &str) {
        if self.selected.is_none() && self.selection.is_empty() && self.anchor.is_none() {
            return;
        }
        let folder = tree.folder(self.nav.current()).unwrap_or(None);
        let result = super::search::run(tree, folder, query, self.search_all);
        self.prune_selection(tree, &result.rows);
    }

    pub(super) fn prune_selection(&mut self, tree: &DriveTree, rows: &[usize]) {
        if self.selection.is_empty() && self.anchor.is_none() && self.selected.is_none() {
            return;
        }
        let visible = |path: &str| tree.find(path).is_some_and(|id| rows.contains(&id));
        if self.selection.len() <= 1 {
            self.selection.retain(|path| visible(path));
        } else {
            let shown: std::collections::BTreeSet<_> = rows
                .iter()
                .map(|&id| tree.nodes[id].path.as_str())
                .collect();
            self.selection.retain(|path| shown.contains(path.as_str()));
        }
        if self.anchor.as_deref().is_some_and(|a| !visible(a)) {
            self.anchor = None;
        }
        if self
            .selected
            .as_deref()
            .is_some_and(|p| !visible(p))
        {
            self.selected = None;
        }
    }

    fn select_many(
        &mut self,
        path: String,
        toggle: bool,
        range: bool,
        tree: &DriveTree,
        rows: &[usize],
    ) {
        if range {
            let at = |p: &str| rows.iter().position(|&id| tree.nodes[id].path == p);
            if let Some((a, b)) = self.anchor.as_deref().and_then(at).zip(at(&path)) {
                if !toggle {
                    self.selection.clear();
                }
                self.selection.extend(
                    rows[a.min(b)..=a.max(b)]
                        .iter()
                        .map(|&id| tree.nodes[id].path.clone()),
                );
                self.selected = Some(path);
                return;
            }
            if !toggle {
                self.select_one(path);
                return;
            }
        }
        if !self.selection.remove(&path) {
            self.selection.insert(path.clone());
        }
        self.anchor = Some(path.clone());
        self.selected = self
            .selection
            .contains(&path)
            .then_some(path)
            .or_else(|| self.selection.first().cloned());
    }

    /// Moves the selection by `step` rows in display order, clamped to the list;
    /// with nothing selected, Up selects the last row and Down the first.
    fn step(&mut self, tree: &DriveTree, rows: &[usize], step: isize) {
        if rows.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_deref()
            .and_then(|path| rows.iter().position(|&id| tree.nodes[id].path == path));
        let last = rows.len() as isize - 1;
        let next = match current {
            Some(index) => (index as isize + step).clamp(0, last),
            None if step < 0 => last,
            None => 0,
        };
        self.select_one(tree.nodes[rows[next as usize]].path.clone());
        self.reveal = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::screens::files::inventory::explorer::sample;

    #[test]
    fn filters_drop_a_hidden_single_selection_even_without_an_anchor() {
        let tree = sample::tree();
        let mut state = ExplorerState {
            selected: Some("README".into()),
            ..Default::default()
        };
        state.filter_selection(&tree, "ext:txt");
        assert_eq!(state.single_selection(), None);
    }

    #[test]
    fn explorer_multiselect_uses_sorted_range_and_removes_hidden_selection() {
        let tree = sample::tree();
        let mut state = ExplorerState::default();
        let paths = ["Photos", "Photos/2024", "README"];
        let rows: Vec<_> = paths.iter().map(|path| tree.find(path).unwrap()).collect();
        let mut query = String::new();
        state.apply(Action::Select(paths[0].into()), &tree, &rows, &mut query);
        state.apply(
            Action::SelectWith {
                path: paths[2].into(),
                toggle: false,
                range: true,
            },
            &tree,
            &rows,
            &mut query,
        );
        assert_eq!(state.selection.len(), 3);
        state.apply(
            Action::SelectWith {
                path: paths[1].into(),
                toggle: true,
                range: false,
            },
            &tree,
            &rows,
            &mut query,
        );
        assert_eq!(state.selection.len(), 2);
        state.prune_selection(&tree, &rows[1..]);
        assert_eq!(
            state.selection.iter().next().map(String::as_str),
            Some("README")
        );
        assert_eq!(state.selection.len(), 1);
    }

    #[test]
    fn explorer_returns_to_same_folder_search_and_exact_scroll() {
        let tree = sample::tree();
        let mut state = ExplorerState::default();
        let mut query = "README".to_owned();
        state.search_all = true;
        state.selected = Some("README".into());
        state.scroll.offset = 77.0;
        state.apply(Action::Reveal("README".into()), &tree, &[], &mut query);
        assert!(query.is_empty());
        state.apply(Action::Back, &tree, &[], &mut query);
        assert_eq!(query, "README");
        assert!(state.search_all);
        assert_eq!(state.selected.as_deref(), Some("README"));
        assert_eq!(state.scroll_to, Some(77.0));
        state.apply(
            Action::GoPath("/Photos/2024".into()),
            &tree,
            &[],
            &mut query,
        );
        assert_eq!(state.nav.current(), "Photos/2024");
        let nav = state.nav.clone();
        state.apply(
            Action::GoPath("/Photos/../missing".into()),
            &tree,
            &[],
            &mut query,
        );
        assert_eq!(state.nav.current(), nav.current());
        assert_eq!(state.nav.can_back(), nav.can_back());
        assert!(state.bad_address);
    }

    #[test]
    fn open_back_up_and_reveal_update_folder_selection_and_search() {
        let tree = sample::tree();
        let mut state = ExplorerState::default();
        let mut query = "x".to_string();
        state.apply(Action::Open("README".into()), &tree, &[], &mut query);
        assert_eq!(state.nav.current(), "", "files do not open");
        assert_eq!(query, "x");
        state.apply(Action::Open("Photos".into()), &tree, &[], &mut query);
        assert_eq!(state.nav.current(), "Photos");
        assert!(query.is_empty());
        state.apply(Action::Select("Photos/2024".into()), &tree, &[], &mut query);
        state.apply(Action::OpenSelected, &tree, &[], &mut query);
        assert_eq!(state.nav.current(), "Photos/2024");
        assert_eq!(state.selected, None);
        state.apply(Action::Up, &tree, &[], &mut query);
        assert_eq!(state.nav.current(), "Photos");
        assert_eq!(state.selected.as_deref(), Some("Photos/2024"));
        state.apply(Action::Back, &tree, &[], &mut query);
        assert_eq!(state.nav.current(), "Photos/2024");
        state.apply(Action::Goto(String::new()), &tree, &[], &mut query);
        assert_eq!(state.nav.current(), "");
        state.apply(Action::Goto("missing".into()), &tree, &[], &mut query);
        assert_eq!(state.nav.current(), "");
        state.apply(
            Action::Reveal("Photos/2024/trip/beach.png".into()),
            &tree,
            &[],
            &mut query,
        );
        assert_eq!(state.nav.current(), "Photos/2024/trip");
        assert_eq!(
            state.selected.as_deref(),
            Some("Photos/2024/trip/beach.png")
        );
        assert!(state.reveal);
    }

    #[test]
    fn arrow_keys_move_the_selection_within_the_rows() {
        let tree = sample::tree();
        let rows = tree.children(None).to_vec();
        let mut state = ExplorerState::default();
        let mut query = String::new();
        state.apply(Action::Move(1), &tree, &rows, &mut query);
        assert_eq!(
            state.selected.as_deref(),
            Some(tree.nodes[rows[0]].path.as_str())
        );
        state.apply(Action::Move(-1), &tree, &rows, &mut query);
        assert_eq!(
            state.selected.as_deref(),
            Some(tree.nodes[rows[0]].path.as_str())
        );
        state.apply(Action::Move(100), &tree, &rows, &mut query);
        let last = tree.nodes[*rows.last().unwrap()].path.as_str();
        assert_eq!(state.selected.as_deref(), Some(last));
    }

    #[test]
    fn sync_after_refresh_drops_vanished_paths() {
        let tree = sample::tree();
        let mut state = ExplorerState::default();
        let mut query = String::new();
        state.apply(Action::Open("Photos".into()), &tree, &[], &mut query);
        state.apply(Action::Open("Photos/2024".into()), &tree, &[], &mut query);
        state.selected = Some("Photos/2024/IMG_0001.jpg".into());
        let smaller = crate::gui::screens::files::inventory::drive_state::DriveTree::build(
            crate::pool::browse::PoolBrowse {
                mode: "v6".into(),
                entries: vec![crate::pool::browse::BrowseEntry {
                    path: "Photos/cover.png".into(),
                    size: 1,
                    is_dir: false,
                }],
                ..Default::default()
            },
        );
        state.sync(&smaller);
        assert_eq!(state.nav.current(), "Photos");
        assert_eq!(state.selected, None);
    }
}
