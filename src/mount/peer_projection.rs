//! Original-preserving projection for coordinator-free event namespaces.
//!
//! Concurrent heads of one path are not merged: each live head becomes a
//! peer-named file and the common original stays at the path, reported as a
//! [`Conflict`]. Entry point: [`project`], used by the v6 namespace, drive
//! generations and drive history.
pub(crate) use super::shared_model::Resolved;
use super::shared_model::{self, Event};
use crate::prelude::*;

/// One concurrent head (branch) in a [`Conflict`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Branch {
    /// Event id of the head revision.
    pub revision: String,
    /// Worker (PC) that wrote it.
    pub worker: String,
    /// Device id that wrote it.
    pub device: String,
    /// Peer-named visible path the head was placed at; `None` for a deletion.
    pub file: Option<String>,
}
/// Concurrent heads at one path, shown in the GUI's conflict list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Conflict {
    /// Portable filesystems cannot show this logical path as written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub path_collision: bool,
    /// Path that has more than one head.
    pub path: String,
    /// Visible paths where the common original(s) were placed.
    pub originals: Vec<String>,
    /// Every head of the path.
    pub branches: Vec<Branch>,
    /// True when no common ancestor with content exists (nothing kept at the
    /// original path).
    pub original_unavailable: bool,
    /// True when several maximal common ancestors exist (each original gets a
    /// peer-named path instead of the original path).
    pub ambiguous_original: bool,
}
/// Result of [`project`]: visible files plus the conflicts behind them.
pub(crate) struct Projection {
    /// Visible path -> resolved revision.
    pub files: BTreeMap<String, Resolved>,
    /// One entry per path with concurrent heads.
    pub conflicts: Vec<Conflict>,
    /// Late heads displayed at a move destination instead of their event path.
    pub(crate) carried: BTreeSet<String>,
}
/// `id` and all its transitive parents (including `id`).
fn ancestors(id: &str, events: &BTreeMap<String, Event>) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut queue = vec![id.to_owned()];
    while let Some(id) = queue.pop() {
        if found.insert(id.clone()) {
            queue.extend(events[&id].parents.iter().cloned());
        }
    }
    found
}
/// First peer conflict path for `path`/`worker`/`id` (attempts `0..=limit`)
/// that overlaps neither reserved slots nor already placed files.
fn allocate(
    path: &str,
    worker: &str,
    id: &str,
    reserved: &[String],
    files: &BTreeMap<String, Resolved>,
    limit: usize,
) -> Result<String> {
    for attempt in 0..=limit {
        let candidate = shared_model::peer_path(path, worker, id, attempt)?;
        if !reserved
            .iter()
            .any(|p| shared_model::overlaps(p, &candidate))
            && !files.keys().any(|p| shared_model::overlaps(p, &candidate))
        {
            return Ok(candidate);
        }
    }
    bail!("cannot allocate peer conflict path")
}
/// Projects validated `events` into visible files: a single head stays at
/// its path; multiple heads become a [`Conflict`] with originals and
/// peer-named branches. Deleted-only paths are omitted.
pub(crate) fn project(events: &BTreeMap<String, Event>) -> Result<Projection> {
    project_with_heads(events).map(|(projection, _)| projection)
}

/// Preserve the already validated, effective heads for the live namespace.
/// This is after holding incomplete moves and excluding carried edits, not
/// the raw visible names (which omit tombstones and may be peer aliases).
pub(super) fn project_with_heads(
    events: &BTreeMap<String, Event>,
) -> Result<(Projection, BTreeMap<String, BTreeSet<String>>)> {
    let raw_heads = shared_model::validated_heads(events)?;
    let effective = super::move_lineage::effective(events)?;
    let events = effective.as_ref();
    let heads = if matches!(&effective, std::borrow::Cow::Borrowed(_)) {
        raw_heads
    } else {
        shared_model::validated_heads(events)?
    };
    let carries: Vec<_> = super::move_lineage::carries(events, &heads)?
        .into_iter()
        .map(|carry| {
            (
                carry.from.to_owned(),
                carry.to.to_owned(),
                carry.edit.to_owned(),
            )
        })
        .collect();
    let mut heads = heads;
    for (from, _, edit) in &carries {
        if let Some(ids) = heads.get_mut(from) {
            ids.remove(edit);
        }
    }
    let bases = super::path_projection::place(
        heads
            .iter()
            .filter(|(_, ids)| ids.iter().any(|id| events[id].content.is_some()))
            .map(|(path, _)| path.as_str())
            .chain(carries.iter().map(|(_, to, _)| to.as_str())),
        &BTreeSet::new(),
    )?;
    let reserved: Vec<String> = bases.values().cloned().collect();
    let mut result = Projection {
        files: BTreeMap::new(),
        conflicts: vec![],
        carried: BTreeSet::new(),
    };
    for (path, ids) in &heads {
        let live: Vec<_> = ids
            .iter()
            .filter(|id| events[*id].content.is_some())
            .collect();
        if live.is_empty() {
            continue;
        }
        let visible = &bases[path];
        if ids.len() == 1 {
            let id = ids.first().expect("one live head");
            result.files.insert(
                visible.clone(),
                Resolved {
                    event_id: id.clone(),
                    event: events[id].clone(),
                },
            );
            if visible != path {
                result.conflicts.push(Conflict {
                    path_collision: true,
                    path: path.clone(),
                    originals: vec![],
                    branches: vec![Branch {
                        revision: id.clone(),
                        worker: events[id].worker.clone(),
                        device: events[id].device.clone(),
                        file: Some(visible.clone()),
                    }],
                    original_unavailable: false,
                    ambiguous_original: false,
                });
            }
            continue;
        }
        let ancestry: Vec<_> = ids.iter().map(|id| ancestors(id, events)).collect();
        let mut common = ancestry[0].clone();
        for set in &ancestry[1..] {
            common.retain(|id| set.contains(id));
        }
        let mut older = BTreeSet::new();
        for id in &common {
            let mut prior = ancestors(id, events);
            prior.remove(id);
            older.extend(prior);
        }
        let maximal: Vec<_> = common.difference(&older).cloned().collect();
        let departed = ids
            .iter()
            .any(|id| events[id].content.is_none() && events[id].moved.is_some());
        let bases: Vec<_> = maximal
            .iter()
            .filter(|id| !departed && events[*id].content.is_some())
            .cloned()
            .collect();
        let mut group = Conflict {
            path_collision: visible != path,
            path: path.clone(),
            originals: vec![],
            branches: vec![],
            original_unavailable: bases.is_empty(),
            ambiguous_original: maximal.len() > 1,
        };
        for id in &bases {
            let target = if maximal.len() == 1 {
                visible.clone()
            } else {
                allocate(
                    visible,
                    "original",
                    id,
                    &reserved,
                    &result.files,
                    events.len() + 1,
                )?
            };
            result.files.insert(
                target.clone(),
                Resolved {
                    event_id: id.clone(),
                    event: events[id].clone(),
                },
            );
            group.originals.push(target);
        }
        for id in ids {
            let event = &events[id];
            let file = if event.content.is_some() {
                let target = allocate(
                    visible,
                    &event.worker,
                    &id,
                    &reserved,
                    &result.files,
                    events.len() + 1,
                )?;
                result.files.insert(
                    target.clone(),
                    Resolved {
                        event_id: id.clone(),
                        event: event.clone(),
                    },
                );
                Some(target)
            } else {
                None
            };
            group.branches.push(Branch {
                revision: id.clone(),
                worker: event.worker.clone(),
                device: event.device.clone(),
                file,
            });
        }
        result.conflicts.push(group);
    }
    for (_, to, edit) in carries {
        let event = &events[&edit];
        let target = &bases[&to];
        let alias = allocate(
            target,
            &event.worker,
            &edit,
            &reserved,
            &result.files,
            events.len() + 1,
        )?;
        let branch = Branch {
            revision: edit.clone(),
            worker: event.worker.clone(),
            device: event.device.clone(),
            file: Some(alias.clone()),
        };
        result.files.insert(
            alias,
            Resolved {
                event_id: edit.clone(),
                event: event.clone(),
            },
        );
        result.carried.insert(edit);
        if let Some(group) = result.conflicts.iter_mut().find(|group| group.path == to) {
            group.branches.push(branch);
        } else {
            let originals = result
                .files
                .contains_key(target)
                .then(|| target.clone())
                .into_iter()
                .collect();
            result.conflicts.push(Conflict {
                path_collision: false,
                path: to,
                originals,
                branches: vec![branch],
                original_unavailable: false,
                ambiguous_original: false,
            });
        }
    }
    result.conflicts.retain(|group| {
        !group.originals.is_empty() || group.branches.iter().any(|b| b.file.is_some())
    });
    Ok((result, heads))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_move_structural_union_preserves_every_id_with_portable_names() {
        let long = format!("node.{} z", "x".repeat(30));
        let child = format!("{long}/leaf");
        let paths = [
            "Doc",
            "doc",
            "node",
            "node/leaf",
            "Dept/a",
            "dept/b",
            &long,
            &child,
        ];
        let events = map(paths
            .into_iter()
            .map(|path| event("pc", path, vec![], path))
            .collect());
        assert!(shared_model::reduce(&events).is_err());
        let projected = project(&events).unwrap();
        let ids: BTreeSet<_> = projected
            .files
            .values()
            .map(|r| r.event_id.clone())
            .collect();
        assert_eq!(ids, events.keys().cloned().collect());
        assert!(projected.files.contains_key("node/leaf"));
        assert!(!projected.files.contains_key("node"));
        assert!(projected.files.contains_key("Dept/a"));
        assert!(projected.files.contains_key("Dept/b"));
        let actual = projected.files.keys().collect::<Vec<_>>();
        for (i, first) in actual.iter().enumerate() {
            assert!(actual[i + 1..]
                .iter()
                .all(|other| !shared_model::overlaps(first, other)));
        }
    }
    pub(crate) fn event(worker: &str, path: &str, parents: Vec<String>, text: &str) -> Event {
        Event {
            moved: None,
            version: 1,
            worker: worker.into(),
            device: format!("device-{worker}"),
            path: path.into(),
            parents,
            content: Some(super::super::shared_model::Content {
                hash: blake3::hash(text.as_bytes()).to_hex().to_string(),
                size: 0,
                manifest: Manifest {
                    shared: None,
                    version: 2,
                    archive_id: format!("data-{}", blake3::hash(text.as_bytes())),
                    original_name: path.into(),
                    original_size: 0,
                    shard_size: 1024,
                    created_unix: 0,
                    content_root_blake3: crate::manifest::content_root_v2(0, 1024, &None, &[]),
                    coding: None,
                    shards: vec![],
                },
                pack: None,
            }),
        }
    }
    fn map(events: Vec<Event>) -> BTreeMap<String, Event> {
        events.into_iter().map(|e| (e.id().unwrap(), e)).collect()
    }
    #[test]
    fn sibling_edits_keep_original_and_both_worker_variants_in_any_arrival_order() {
        let original = event("base", "report.txt", vec![], "original");
        let a = event("A", "report.txt", vec![original.id().unwrap()], "edit A");
        let b = event("B", "report.txt", vec![original.id().unwrap()], "edit B");
        let source = vec![original.clone(), a.clone(), b.clone()];
        let result = project(&map(source.clone())).unwrap();
        let reversed = project(&map(source.into_iter().rev().collect())).unwrap();
        assert_eq!(result.files.len(), 3);
        assert_eq!(result.files["report.txt"].event_id, original.id().unwrap());
        assert_eq!(
            result.files.keys().collect::<Vec<_>>(),
            reversed.files.keys().collect::<Vec<_>>()
        );
        for edit in [&a, &b] {
            let path = result
                .files
                .iter()
                .find(|(_, r)| r.event_id == edit.id().unwrap())
                .unwrap()
                .0;
            assert!(path.contains(&format!("_{}+a-", edit.worker)));
            assert!(path.ends_with(".txt"));
        }
        assert_eq!(result.conflicts[0].branches.len(), 2);
        assert_eq!(result.conflicts[0].originals, ["report.txt"]);
    }
    #[test]
    fn independent_paths_and_sequential_edits_do_not_conflict() {
        let base = event("A", "a", vec![], "a");
        let edit = event("B", "a", vec![base.id().unwrap()], "a2");
        let other = event("B", "b", vec![], "b");
        let result = project(&map(vec![base, edit.clone(), other])).unwrap();
        assert!(result.conflicts.is_empty());
        assert_eq!(result.files.len(), 2);
        assert_eq!(result.files["a"].event_id, edit.id().unwrap());
    }
    #[test]
    fn multigeneration_and_resolution_racing_late_sibling_preserve_branches() {
        let o = event("O", "file", vec![], "O");
        let a = event("A", "file", vec![o.id().unwrap()], "A");
        let a2 = event("A", "file", vec![a.id().unwrap()], "A2");
        let b = event("B", "file", vec![o.id().unwrap()], "B");
        let mut events = map(vec![o.clone(), a, a2.clone(), b.clone()]);
        assert_eq!(
            project(&events).unwrap().files["file"].event_id,
            o.id().unwrap()
        );
        let resolved = event(
            "R",
            "file",
            vec![a2.id().unwrap(), b.id().unwrap()],
            "resolved",
        );
        events.insert(resolved.id().unwrap(), resolved);
        assert!(project(&events).unwrap().conflicts.is_empty());
        let late = event("C", "file", vec![o.id().unwrap()], "late");
        events.insert(late.id().unwrap(), late);
        let result = project(&events).unwrap();
        assert_eq!(result.files.len(), 3);
        assert_eq!(result.files["file"].event_id, o.id().unwrap());
    }
    #[test]
    fn creation_and_delete_edit_are_explicit_without_invented_originals() {
        let a = event("same", "file", vec![], "A");
        let mut b = event("same", "file", vec![], "B");
        b.device = "other-device".into();
        let result = project(&map(vec![a.clone(), b])).unwrap();
        assert_eq!(result.files.len(), 2);
        assert!(!result.files.contains_key("file"));
        assert!(result.conflicts[0].original_unavailable);
        let edit = event("edit", "file", vec![a.id().unwrap()], "edit");
        let mut delete = event("delete", "file", vec![a.id().unwrap()], "delete");
        delete.content = None;
        let result = project(&map(vec![a.clone(), edit, delete])).unwrap();
        assert_eq!(result.files.len(), 2);
        assert_eq!(result.files["file"].event_id, a.id().unwrap());
        assert!(result.conflicts[0]
            .branches
            .iter()
            .any(|b| b.file.is_none()));
    }
    #[test]
    fn generated_alias_never_overwrites_real_file() {
        let o = event("O", "보고서.txt", vec![], "O");
        let a = event("same", "보고서.txt", vec![o.id().unwrap()], "A");
        let b = event("same", "보고서.txt", vec![o.id().unwrap()], "B");
        let alias = shared_model::peer_path("보고서.txt", "same", &a.id().unwrap(), 0).unwrap();
        let user = event("user", &alias, vec![], "user");
        let result = project(&map(vec![o, a.clone(), b, user.clone()])).unwrap();
        assert_eq!(result.files.len(), 4);
        assert_eq!(result.files[&alias].event_id, user.id().unwrap());
        assert!(result.files.values().any(|r| r.event_id == a.id().unwrap()));
    }
}

#[cfg(test)]
mod regression_tests {
    use super::tests::event;
    use super::*;
    fn map(values: Vec<Event>) -> BTreeMap<String, Event> {
        values.into_iter().map(|e| (e.id().unwrap(), e)).collect()
    }
    #[test]
    fn deleted_file_can_be_reused_as_directory_with_conflicting_child() {
        let base = event("A", "dir", vec![], "old file");
        let mut delete = event("A", "dir", vec![base.id().unwrap()], "delete");
        delete.content = None;
        let child = event("A", "dir/child", vec![], "child");
        let a = event("A", "dir/child", vec![child.id().unwrap()], "A");
        let b = event("B", "dir/child", vec![child.id().unwrap()], "B");
        let result = project(&map(vec![base, delete, child, a, b])).unwrap();
        assert_eq!(result.files.len(), 3);
        assert!(result.files.contains_key("dir/child"));
    }
    #[test]
    fn mixed_deleted_and_content_common_bases_remain_ambiguous() {
        let base = event("O", "file", vec![], "O");
        let a = event("A", "file", vec![base.id().unwrap()], "A");
        let mut d = event("D", "file", vec![base.id().unwrap()], "D");
        d.content = None;
        let x = event("X", "file", vec![a.id().unwrap(), d.id().unwrap()], "X");
        let y = event("Y", "file", vec![a.id().unwrap(), d.id().unwrap()], "Y");
        let result = project(&map(vec![base, a, d, x, y])).unwrap();
        assert!(result.conflicts[0].ambiguous_original);
        assert_eq!(result.conflicts[0].originals.len(), 1);
        assert!(!result.files.contains_key("file"));
    }
    #[test]
    fn delayed_opens_respect_latest_pending_replacement_and_deletion() {
        let root = tempfile::tempdir().unwrap();
        let mut drive = super::super::virtual_drive::fixture(root.path());
        drive.pool_sync_roots = vec!["crypt:pool".into()];
        drive.state.lock().unwrap().version = 6;
        let first = drive.begin("file").unwrap();
        std::fs::write(drive.spool_path(&first), b"first").unwrap();
        drive.seal(first).unwrap();
        let obsolete = drive.view().unwrap()["file"].clone();
        // An actual successor replaces the visible slot. A blind write
        // would instead preserve both intents, which is not this race.
        let second = drive
            .begin_based(
                "file",
                Some(&obsolete),
                &crate::mount::native_ancestry::Ancestry::of(&obsolete),
            )
            .unwrap();
        let latest_id = second.id.clone();
        std::fs::write(drive.spool_path(&second), b"second").unwrap();
        drive.seal(second).unwrap();
        let current = drive.view().unwrap()["file"].clone();
        assert_eq!(current.id(), latest_id);
        assert!(drive.pin_read("file", &obsolete).is_err());
        drive.delete("file").unwrap();
        assert!(!drive.view().unwrap().contains_key("file"));
        assert!(drive.pin_read("file", &current).is_err());
    }
    #[test]
    fn peer_reads_fence_replaced_paths_until_remount_and_keep_true_original() {
        let root = tempfile::tempdir().unwrap();
        let mut drive = super::super::virtual_drive::fixture(root.path());
        drive.pool_sync_roots = vec!["crypt:pool".into()];
        let o = event("O", "file", vec![], "original");
        let a = event("A", "file", vec![o.id().unwrap()], "A");
        {
            let mut state = drive.state.lock().unwrap();
            state.version = 6;
            state.events = map(vec![o.clone(), a.clone()]).into();
            state.save(root.path()).unwrap();
        }
        let read_a = drive.view().unwrap()["file"].clone();
        drive.pin_read("file", &read_a).unwrap();
        let b = event("B", "file", vec![o.id().unwrap()], "B");
        drive
            .state
            .lock()
            .unwrap()
            .events
            .insert(b.id().unwrap(), b);
        let original = drive.view().unwrap()["file"].clone();
        assert_eq!(original.id(), o.id().unwrap());
        assert!(drive.pin_read("file", &original).is_err());
        assert!(drive.pin_read("file", &read_a).is_err());
        assert_eq!(read_a.id(), a.id().unwrap());
        // Fresh mount has no range-read lease; its first actual read supplies ancestry.
        drive.peer_read_pins.lock().unwrap().clear();
        drive.pin_read("file", &original).unwrap();
        let intent = drive.begin_observed("file", Some(&original)).unwrap();
        assert_eq!(intent.parents, vec![o.id().unwrap()]);
    }
}
