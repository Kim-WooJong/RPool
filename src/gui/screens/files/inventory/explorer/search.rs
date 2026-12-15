//! Filter one listing, then group only confirmed files inside that result.

use super::super::drive_state::DriveTree;
use super::super::query::Query;
use std::collections::{hash_map::Entry, HashMap};

#[derive(Default)]
pub(super) struct Results {
    pub(super) rows: Vec<usize>,
    pub(super) duplicate_groups: Option<usize>,
    pub(super) files_only: bool,
}

type Identity = (blake3::Hash, u64);

fn identity(tree: &DriveTree, id: usize) -> Option<Identity> {
    let node = &tree.nodes[id];
    if node.is_dir {
        return None;
    }
    let stored = tree.versions.get(&node.path)?.published_content(node.size)?;
    Some((stored.hash, stored.size))
}

/// Only used when the user opens the matching-paths menu. Keep the current
/// display order and use the full identity, not a truncated hash label.
pub(super) fn matching_paths<'a>(
    tree: &'a DriveTree,
    rows: &[usize],
    selected: usize,
) -> Vec<&'a str> {
    let Some(key) = identity(tree, selected) else {
        return Vec::new();
    };
    rows.iter()
        .copied()
        .filter(|&id| identity(tree, id) == Some(key))
        .map(|id| tree.nodes[id].path.as_str())
        .collect()
}

/// A matching folder never contributes its subtree to a search total. In a
/// global search those files may also occur as individual rows.
pub(super) fn logical_bytes(tree: &DriveTree, rows: &[usize]) -> u64 {
    rows.iter()
        .map(|&id| &tree.nodes[id])
        .filter(|node| !node.is_dir)
        .fold(0, |sum, node| sum.saturating_add(node.size))
}

pub(super) fn run(
    tree: &DriveTree,
    folder: Option<usize>,
    query: &str,
    all: bool,
) -> Results {
    if query.trim().is_empty() {
        return Results {
            rows: tree.children(folder).to_vec(),
            ..Default::default()
        };
    }
    let Some(q) = Query::parse(query) else {
        return Results {
            files_only: true,
            ..Default::default()
        };
    };
    let files_only = !q.allows_folders();
    // A singleton holds its node id until a second qualifying path appears.
    // Then emit both exactly once and keep emitting later paths in this group.
    let mut groups: HashMap<Identity, Option<usize>> = HashMap::new();
    let mut group_count = 0;
    let mut rows = Vec::new();
    let visit = |id: usize| {
        let node = &tree.nodes[id];
        let name = node.lower_name();
        if !name.contains(&q.text) || (files_only && node.is_dir) {
            return;
        }
        if files_only {
            let stored = if q.needs_date() || q.duplicates {
                tree.versions
                    .get(&node.path)
                    .and_then(|v| v.published_content(node.size))
            } else {
                None
            };
            if !q.matches_file(name, node.size, stored.map(|c| c.created_unix)) {
                return;
            }
            if q.duplicates {
                let Some(content) = stored else { return };
                match groups.entry((content.hash, content.size)) {
                    Entry::Vacant(entry) => {
                        entry.insert(Some(id));
                        return;
                    }
                    Entry::Occupied(mut entry) => {
                        if let Some(first) = entry.get_mut().take() {
                            rows.push(first);
                            group_count += 1;
                        }
                    }
                }
            }
        }
        rows.push(id);
    };
    if all {
        (0..tree.nodes.len()).for_each(visit);
    } else {
        tree.children(folder).iter().copied().for_each(visit);
    }
    Results {
        rows,
        duplicate_groups: q.duplicates.then_some(group_count),
        files_only,
    }
}

/// Whether the list shows drive-wide results (with their folder column).
pub(crate) fn is_global(query: &str, all: bool) -> bool {
    all && !query.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::screens::files::inventory::explorer::sample;

    fn entries(tree: &DriveTree, folder: Option<usize>, query: &str, all: bool) -> Vec<usize> {
        run(tree, folder, query, all).rows
    }

    fn paths(tree: &DriveTree, mut ids: Vec<usize>) -> Vec<String> {
        ids.sort_by(|a, b| tree.nodes[*a].path.cmp(&tree.nodes[*b].path));
        ids.into_iter()
            .map(|id| tree.nodes[id].path.clone())
            .collect()
    }

    #[test]
    fn current_folder_versus_all_folders() {
        let tree = sample::tree();
        let photos = tree.folder("Photos").unwrap();
        assert_eq!(entries(&tree, photos, "", false).len(), 2);
        assert_eq!(
            paths(&tree, entries(&tree, photos, " PNG ", false)),
            ["Photos/cover.png"]
        );
        assert_eq!(
            paths(&tree, entries(&tree, photos, "png", true)),
            ["Photos/2024/trip/beach.png", "Photos/cover.png"]
        );
        // Names only: the folder part of a path does not match.
        assert!(entries(&tree, None, "photos/", true).is_empty());
        assert!(entries(&tree, None, "IMG", false).is_empty());
        assert_eq!(entries(&tree, None, "img", true).len(), 2);
        assert!(is_global("img", true) && !is_global("  ", true) && !is_global("img", false));
    }

    #[test]
    fn totals_count_matching_file_rows_not_folders_or_the_whole_drive() {
        let tree = sample::tree();
        let photos = tree.folder("Photos").unwrap();
        assert_eq!(entries(&tree, photos, " ", true), tree.children(photos));
        let local = entries(&tree, photos, "ext:png", false);
        assert_eq!(logical_bytes(&tree, &local), 500_000);
        let all = entries(&tree, photos, "ext:png", true);
        assert_eq!(logical_bytes(&tree, &all), 4_500_000);
        let dirs = entries(&tree, None, "Photos", true);
        assert_eq!(dirs.len(), 1);
        assert_eq!(logical_bytes(&tree, &dirs), 0);
        assert!(entries(&tree, None, "min:0", true)
            .iter()
            .all(|&id| !tree.nodes[id].is_dir));
        assert!(entries(&tree, None, "from:1970-01-01", true).is_empty());
    }

    #[test]
    fn duplicates_require_two_confirmed_members_inside_the_filtered_scope() {
        use crate::mount::peer_projection::Conflict;
        use crate::pool::browse::{
            BrowseEntry, FileVersion, LocalChange, ObservedRevision, PoolBrowse, StoredContent,
        };
        let mut listing = PoolBrowse::default();
        for (path, hash, size) in [
            ("a/One Photo.jpg", "same", 7),
            ("b/Two.jpg", "same", 7),
            ("a/other.jpg", "other", 7),
            ("a/wrong-size.jpg", "same", 8),
            ("a/pending.jpg", "same", 7),
            ("a/unpublished.jpg", "same", 7),
            ("a/conflict.jpg", "same", 7),
            ("a/unconfirmed.jpg", "same", 7),
            ("a/missing.jpg", "same", 7),
            ("a/overlay.jpg", "same", 7),
            ("a/second.txt", "second", 3),
            ("a/third.txt", "second", 3),
            ("a/fourth.txt", "second", 3),
        ] {
            listing.entries.push(BrowseEntry {
                path: path.into(),
                size,
                is_dir: false,
            });
            let mut v = FileVersion {
                visible: Some(ObservedRevision { id: path.into(), worker: "pc".into() }),
                stored: Some(StoredContent {
                    hash: blake3::hash(hash.as_bytes()),
                    size,
                    created_unix: if path.starts_with("b/") { 86_400 } else { 0 },
                }),
                ..Default::default()
            };
            match path {
                "a/pending.jpg" => v.pending = Some(LocalChange::Saved),
                "a/unpublished.jpg" => v.pending = Some(LocalChange::Unpublished),
                "a/conflict.jpg" => v.conflict = Some(std::sync::Arc::new(Conflict {
                    path: path.into(),
                    path_collision: false,
                    originals: vec![],
                    branches: vec![],
                    original_unavailable: false,
                    ambiguous_original: false,
                })),
                "a/unconfirmed.jpg" => v.visible = None,
                "a/missing.jpg" => continue,
                "a/overlay.jpg" => v.stored.as_mut().unwrap().size = 6,
                _ => {}
            }
            listing.versions.insert(path.into(), v);
        }
        let tree = DriveTree::build(listing);
        let folder = tree.folder("a").unwrap();
        let q = "ext:jpg dup:yes";
        assert!(entries(&tree, folder, q, false).is_empty());
        assert!(entries(&tree, folder, "One Photo dup:yes", true).is_empty());
        assert!(entries(&tree, folder, "ext:jpg dup:yes to:1970-01-01", true).is_empty());
        assert!(entries(&tree, folder, "pending from:1970-01-01", true).is_empty());
        assert_eq!(paths(&tree, entries(&tree, folder, "One Photo", false)), ["a/One Photo.jpg"]);
        let result = run(&tree, folder, "dup:yes", true);
        assert_eq!(result.duplicate_groups, Some(2));
        assert_eq!(logical_bytes(&tree, &result.rows), 23);
        let id = tree.find("b/Two.jpg").unwrap();
        assert_eq!(matching_paths(&tree, &result.rows, id), ["a/One Photo.jpg", "b/Two.jpg"]);
        let local = entries(&tree, folder, q, true);
        assert_eq!(paths(&tree, local), ["a/One Photo.jpg", "b/Two.jpg"]);
    }
}
