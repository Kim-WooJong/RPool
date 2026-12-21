//! Bind one link review to exact published targets. The stored anchor and the
//! immutable alias ID never change when the original moves or is edited.
use super::{replicas::Snapshot, Item, Operation, View};
use crate::mount::{file_identity, file_moves};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;

/// One published projection per operation, not one cloud read per alias.
pub(super) fn project(
    op: &Operation<'_>,
    snapshot: &Snapshot,
    create: Option<(&str, &str, bool)>,
) -> Result<View> {
    let mut view = View {
        stamp: snapshot.stamp.clone(),
        items: Vec::with_capacity(snapshot.rows.len()),
        pending: snapshot.missing.len(),
    };
    if view.pending != 0 || (snapshot.rows.is_empty() && create.is_none()) {
        return Ok(view);
    }
    let events = op.target.source_events(op.rclone)?;
    let sources = op.target.source_projection(&events, |_| {})?;
    let follow = create.is_some_and(|(_, _, follow)| follow) || snapshot.rows.iter().any(|r| r.follow);
    let heads = if follow {
        let edges = file_moves::read(op.rclone, &op.target.drive_roots, op.target.policy.native_crypt, &events)?;
        file_identity::resolve_all(&events, &edges)?
    } else {
        BTreeMap::new()
    };
    if let Some((original, revision, tracking)) = create {
        let (path, content) = sources.get(revision).context("unpublished source")?;
        ensure!(original == path && op.agrees(path, revision, content), "original changed");
        if tracking {
            ensure!(heads.get(revision).is_some_and(|h| h.revision == revision), "uncertain file identity");
        }
    }
    for row in &snapshot.rows {
        // A same-name recreation or byte-identical copy is not an edge. Never
        // fall back to path, hashes, or a newer revision after a failed check.
        let anchor = events.get(&row.revision).is_some_and(|e| e.path == row.original && e.content.is_some());
        let head = heads.get(&row.revision).filter(|_| row.follow && anchor);
        let candidate = if row.follow {
            head.map(|h| h.revision.as_str())
        } else {
            anchor.then_some(row.revision.as_str())
        };
        let resolved = candidate.and_then(|revision| {
            let (path, content) = sources.get(revision)?;
            op.agrees(path, revision, content).then_some((path.as_str(), revision))
        });
        let (original, revision) = resolved.unwrap_or((&row.original, &row.revision));
        view.items.push(Item {
            id: row.id.clone(), paths: row.paths.clone(), original: original.to_owned(),
            revision: revision.to_owned(), current: resolved.is_some(), conflict: row.conflict,
            follow: row.follow, file_id: head.map(|h| h.file_id.clone()),
        });
    }
    view.items.sort_by(|a, b| (&a.paths, &a.id).cmp(&(&b.paths, &b.id)));
    if !view.items.is_empty() {
        // Keep the membership key separate from the reviewed target key.
        // Read-only resolution looks up the latest head; a mutation requires
        // both keys. The GUI independently pins its open review to the exact
        // path and revision the operator saw, never to an unseen successor.
        let targets = blake3::hash(&serde_json::to_vec(&(
            "rpool-link-target-review-v1", &snapshot.stamp, &view.items,
        ))?).to_hex();
        view.stamp = format!("{}:{targets}", snapshot.stamp);
    }
    Ok(view)
}
