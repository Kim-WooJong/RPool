use super::*;
use crate::gui::screens::files::inventory::drive_state::DriveLoad;
use crate::mount::peer_projection::Conflict;
use crate::pool::browse::{BrowseEntry, FileVersion, LocalChange, ObservedRevision, PoolBrowse};
use std::sync::Arc;

fn revision(hex: char) -> ObservedRevision {
    ObservedRevision { id: hex.to_string().repeat(64), worker: "synthetic".into() }
}

fn fixture(paths: &[&str]) -> PoolBrowse {
    let mut browse = PoolBrowse { pool: "demo".into(), mode: "v6-explorer".into(), ..Default::default() };
    for path in paths {
        browse.entries.push(BrowseEntry { path: (*path).into(), size: 1, is_dir: false });
        browse.versions.insert((*path).into(), FileVersion { visible: Some(revision('a')), ..Default::default() });
    }
    browse
}

fn inspect(browse: PoolBrowse, folder: &str, paths: &[&str]) -> Option<Vec<(String, String)>> {
    let mut form = DriveForm::default();
    form.select("demo".into());
    form.apply("demo".into(), Ok(browse));
    let Some(DriveLoad::Ready(tree)) = form.current() else { panic!("missing fixture") };
    let selection = paths.iter().map(|path| (*path).to_owned()).collect();
    exact_files(tree, folder, &selection, |path| form.published_revision(path))
}

#[test]
fn exact_review_sorts_paths_and_pins_each_revision() {
    let mut browse = fixture(&["docs/z", "docs/a", "other/b"]);
    browse.versions.get_mut("docs/z").unwrap().visible = Some(revision('b'));
    let selected = ["docs/z", "docs/a"];
    let pinned = inspect(browse.clone(), "docs", &selected).unwrap();
    assert_eq!(pinned, vec![("docs/a".to_owned(), revision('a').id), ("docs/z".to_owned(), revision('b').id)]);
    browse.versions.get_mut("docs/z").unwrap().visible = Some(revision('c'));
    assert_ne!(inspect(browse, "docs", &selected).unwrap(), pinned);
}

#[test]
fn selection_is_rejected_whole_when_any_row_is_not_a_visible_sibling_file() {
    let browse = fixture(&["docs/a", "docs/b", "docs/sub/file", "other/x"]);
    for extra in ["docs/missing", "docs/sub", "docs/sub/file", "other/x"] {
        assert_eq!(inspect(browse.clone(), "docs", &["docs/a", "docs/b", extra]), None, "{extra}");
    }
    assert_eq!(inspect(browse, "missing", &["docs/a", "docs/b"]), None);
}

#[test]
fn selection_is_rejected_whole_when_any_revision_is_not_exact_and_published() {
    let baseline = fixture(&["a", "b", "c"]);
    let selected = ["a", "b", "c"];
    let mut browse = baseline.clone();
    browse.versions.remove("c");
    assert_eq!(inspect(browse, "", &selected), None);
    let mut browse = baseline.clone();
    browse.versions.get_mut("c").unwrap().pending = Some(LocalChange::Saved);
    assert_eq!(inspect(browse, "", &selected), None);
    let mut browse = baseline.clone();
    browse.versions.get_mut("c").unwrap().visible = Some(revision('x'));
    assert_eq!(inspect(browse, "", &selected), None);
    let mut browse = baseline;
    browse.versions.get_mut("c").unwrap().conflict = Some(Arc::new(Conflict {
        path_collision: false,
        path: "c".into(),
        originals: vec!["c".into()],
        branches: Vec::new(),
        original_unavailable: false,
        ambiguous_original: false,
    }));
    assert_eq!(inspect(browse, "", &selected), None);
}

#[test]
fn batch_size_is_not_truncated() {
    let paths: Vec<_> = (0..65).map(|i| format!("f{i:02}")).collect();
    let paths: Vec<_> = paths.iter().map(String::as_str).collect();
    let browse = fixture(&paths);
    assert_eq!(inspect(browse.clone(), "", &paths[..1]), None);
    assert_eq!(inspect(browse.clone(), "", &paths[..64]).unwrap().len(), 64);
    assert_eq!(inspect(browse, "", &paths), None);
}

#[test]
fn leaving_does_not_cancel_confirmed_work_and_lost_reply_is_collected_once() {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut panel = ExplorerDelete { running: Some(Running { pool: "demo".into(), count: 2, rx }), ..Default::default() };
    panel.cancel();
    assert!(panel.running());
    assert_eq!(panel.poll(), None);
    drop(tx);
    assert_eq!(panel.poll().as_deref(), Some("demo"));
    assert!(panel.notice.as_ref().unwrap().error);
    assert!(!panel.running());
    assert_eq!(panel.poll(), None);
}
