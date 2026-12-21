//! Folder view and search over the logical link paths of one loaded `View`.

use super::path::norm;
use crate::collections::links::View;
use std::collections::BTreeMap;

/// One link path of one item.
pub(super) struct Entry {
    /// Index into `View::items`.
    pub(super) item: usize,
    /// Link path without outer slashes.
    pub(super) path: String,
    /// Lowercase path and source, for search.
    lower: String,
}

/// Every link path of a view, sorted for display.
#[derive(Default)]
pub(super) struct Index {
    pub(super) entries: Vec<Entry>,
    /// Items without any usable path.
    pub(super) unplaced: usize,
}

/// What one folder (or one search) shows.
pub(super) struct Page {
    pub(super) folders: Vec<(String, usize)>,
    /// Indexes into `Index::entries`.
    pub(super) rows: Vec<usize>,
}

impl Index {
    pub(super) fn new(view: &View) -> Self {
        let mut entries = Vec::new();
        let mut unplaced = 0;
        for (item, value) in view.items.iter().enumerate() {
            let mut placed = false;
            for path in &value.paths {
                let path = norm(path);
                if path.is_empty() {
                    continue;
                }
                placed = true;
                entries.push(Entry {
                    item,
                    path: path.to_owned(),
                    lower: format!(
                        "{path}\n{}\n{}",
                        norm(&value.original),
                        super::path::present_id(value.file_id.as_deref()).unwrap_or_default()
                    )
                    .to_lowercase(),
                });
            }
            if !placed {
                unplaced += 1;
            }
        }
        entries.sort_by_cached_key(|entry| {
            (entry.path.to_lowercase(), entry.path.clone(), entry.item)
        });
        Self { entries, unplaced }
    }

    /// A search (`term` lowercase, non-empty) lists every match flat;
    /// otherwise the folders and links directly inside `cwd`.
    pub(super) fn page(&self, cwd: &str, term: &str) -> Page {
        if !term.is_empty() {
            return Page {
                folders: Vec::new(),
                rows: (0..self.entries.len())
                    .filter(|&i| self.entries[i].lower.contains(term))
                    .collect(),
            };
        }
        let prefix = if cwd.is_empty() {
            String::new()
        } else {
            format!("{cwd}/")
        };
        let mut folders: BTreeMap<&str, usize> = BTreeMap::new();
        let mut rows = Vec::new();
        for (i, entry) in self.entries.iter().enumerate() {
            let Some(rest) = entry.path.strip_prefix(prefix.as_str()) else {
                continue;
            };
            match rest.split_once('/') {
                Some((folder, _)) => *folders.entry(folder).or_default() += 1,
                None => rows.push(i),
            }
        }
        Page {
            folders: folders
                .into_iter()
                .map(|(name, count)| (name.to_owned(), count))
                .collect(),
            rows,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collections::links::Item;

    fn view() -> View {
        let item = |id: &str, paths: &[&str], original: &str| Item {
            id: id.into(),
            paths: paths.iter().map(|p| (*p).to_owned()).collect(),
            original: original.into(),
            revision: "r".into(),
            current: true,
            conflict: paths.len() > 1,
            follow: false,
            file_id: None,
        };
        View {
            stamp: "s".into(),
            items: vec![
                item("1", &["Research/Links/b.pdf"], "Docs/B.pdf"),
                item("2", &["Research/a.txt"], "Docs/a.txt"),
                item("3", &["x.txt", "Other/x.txt"], "Docs/x.txt"),
                item("4", &[], "Docs/none.txt"),
            ],
            pending: 0,
        }
    }

    #[test]
    fn browsing_lists_direct_children_only() {
        let index = Index::new(&view());
        assert_eq!(index.unplaced, 1);
        let root = index.page("", "");
        assert_eq!(
            root.folders,
            vec![("Other".to_owned(), 1), ("Research".to_owned(), 2)]
        );
        assert_eq!(root.rows.len(), 1);
        let research = index.page("Research", "");
        assert_eq!(research.folders, vec![("Links".to_owned(), 1)]);
        assert_eq!(index.entries[research.rows[0]].path, "Research/a.txt");
    }

    #[test]
    fn search_also_matches_a_file_id() {
        let mut value = view();
        value.items[1].follow = true;
        value.items[1].file_id = Some("AB12CD34".into());
        let index = Index::new(&value);
        let found = index.page("", "ab12cd");
        assert_eq!(found.rows.len(), 1);
        assert_eq!(index.entries[found.rows[0]].path, "Research/a.txt");
        // No ID, no accidental match on the empty part.
        assert!(Index::new(&view()).page("", "ab12cd").rows.is_empty());
    }

    #[test]
    fn search_is_flat_and_matches_path_or_source() {
        let index = Index::new(&view());
        assert_eq!(index.page("Research", "b.pdf").rows.len(), 1);
        assert_eq!(index.page("", "docs/x").rows.len(), 2);
        assert!(index.page("", "nothing").rows.is_empty());
    }
}
