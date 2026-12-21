//! A strict cloud projection plus an optional, consistent local overlay.
//! No local cache or content preview is a source of write authority.
use super::{consent, rules, Plan, Problem, Query, Row, MAX_ROWS};
use crate::collections::{model, ready, Member, Target, ADD_LIMIT, RECORD_LIMIT};
use crate::pool::{
    browse::PoolBrowse,
    browse_local::{self, MountedRead, MountedStamp},
};
use std::collections::{BTreeMap, BTreeSet};

/// Display-only notes derived from the same bounded page. Never bound into consent.
mod notes;

/// Bounded per displayed row metadata, kept only for preview notes.
struct Seen {
    /// Distinct current memberships of exactly this revision, never their names.
    labels: usize,
    /// Stored, validated digest only when another safe candidate shares size and digest.
    hash: Option<String>,
    /// Safe in-scope candidates with this size and digest, including this row.
    total: usize,
}

/// Complete current authorization context. All fields remain in memory.
pub(super) struct Review {
    /// Scope of the pool, generation and exact mapped replica roots.
    pub scope: String,
    /// Present for exactly one locally listed workspace, never a cache.
    pub stamp: Option<MountedStamp>,
    /// Candidate rows, restricted to the selected scope and sorted by path.
    rows: Vec<Row>,
    /// Ineligible or unknown matching entries, counted without showing names.
    held: usize,
    /// Existing memberships are not re-added.
    already: usize,
    /// Unshown eligible rows past the review budget.
    more: usize,
    /// Pin collection state including concurrent removes, not just visible labels.
    record_state: String,
    /// Number of existing records for conservative preflight.
    records: usize,
    /// Encoded bytes already in use by this generation.
    bytes: u64,
    /// Checked selected folder, for scoped display evidence only.
    folder: String,
    /// Parallel to `rows`; not part of the approval binding.
    seen: Vec<Seen>,
}

impl Review {
    /// Reserve enough headroom for every selected record before the first add.
    pub fn can_add(&self, count: usize) -> bool {
        self.records.saturating_add(count) <= ADD_LIMIT.0
            && self
                .bytes
                .saturating_add(count as u64 * RECORD_LIMIT as u64)
                <= ADD_LIMIT.1
    }

    /// The approval uses the row numbers and original revisions, not display labels alone.
    pub fn issue(&self, rclone: &str, q: &Query, expected: Option<&str>) -> Result<Plan, Problem> {
        let key = self.stamp.as_ref().map(MountedStamp::organizer_key);
        let id = consent::bind(
            &(
                rclone,
                q,
                &self.scope,
                key,
                &self.record_state,
                &self.rows,
                self.held,
                self.already,
                self.more,
            ),
            expected,
        )?;
        Ok(Plan {
            id,
            rows: self.rows.clone(),
            held: self.held,
            already: self.already,
            more: self.more,
        })
    }

    /// Metadata-only notes for exactly the displayed rows. No additional read.
    pub(super) fn into_insights(self) -> super::insights::Insights {
        notes::build(&self.folder, &self.rows, &self.seen)
    }
}

/// Do not fall back to cloud-only on a registered but unreadable workspace.
pub(in crate::collections) fn local(pool: &str) -> Result<Option<(PoolBrowse, MountedStamp)>, Problem> {
    match browse_local::refresh_mounted(pool, None).map_err(|_| Problem::Workspace)? {
        MountedRead::Changed(browse, stamp) => Ok(Some((browse, stamp))),
        MountedRead::Absent
            if !crate::drive_history::app_session::owners(pool)
                .map_err(|_| Problem::Workspace)?
                .iter()
                .any(|m| m.pool == pool) =>
        {
            Ok(None)
        }
        _ => Err(Problem::Workspace),
    }
}

/// A stale local revision cannot authorize a label on a different published file.
pub(in crate::collections) fn matches_local(browse: &PoolBrowse, path: &str, id: &str, hash: &str, size: u64) -> bool {
    browse.versions.get(path).is_some_and(|v| {
        v.visible.as_ref().is_some_and(|v| v.id == id)
            && v.published_content(size)
                .is_some_and(|c| c.hash.to_hex().as_str() == hash)
    })
}

/// Reconfirm the displayed session before every shared-label registration.
pub(super) fn still_current(pool: &str, expected: Option<&MountedStamp>, row: &Row) -> bool {
    match (local(pool), expected) {
        (Ok(None), None) => true,
        (Ok(Some((view, stamp))), Some(old)) if stamp == *old => {
            view.versions.get(&row.path).is_some_and(|v| {
                v.published_content(row.size).is_some()
                    && v.visible.as_ref().is_some_and(|r| r.id == row.revision)
            })
        }
        _ => false,
    }
}

/// Strict published revision. No file body or extracted text retained.
struct Candidate {
    /// Logical path, never an OS path.
    path: String,
    /// Immutable event identity.
    revision: String,
    /// File bytes as recorded, not the enclosing pack's size.
    size: u64,
    /// File-level digest only for warning about equal contents.
    hash: String,
    /// Fixed classifier vocabulary only, no source text.
    subject: Option<&'static str>,
}

/// Review rows only, as consumed by the unit tests.
#[cfg(test)]
fn proposals(
    q: &Query,
    candidates: Vec<Candidate>,
    members: &BTreeSet<Member>,
    occupied: &BTreeSet<String>,
    held: usize,
) -> (Vec<Row>, usize, usize, usize) {
    let (rows, _, held, already, more) = page(q, candidates, members, occupied, held);
    (rows, held, already, more)
}

/// Generate a bounded, deterministic review. Duplicate indications are hints,
/// not permission to replace, delete, merge or retarget a file.
fn page(
    q: &Query,
    mut candidates: Vec<Candidate>,
    members: &BTreeSet<Member>,
    occupied: &BTreeSet<String>,
    mut held: usize,
) -> (Vec<Row>, Vec<Seen>, usize, usize, usize) {
    candidates.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.revision.cmp(&b.revision))
    });
    let mut counts = BTreeMap::new();
    for c in &candidates {
        *counts.entry((c.size, c.hash.as_str())).or_insert(0usize) += 1;
    }
    let mut rows = Vec::new();
    let mut seen = Vec::new();
    let (mut already, mut more) = (0, 0);
    // One pass as before; the set of revisions now also carries its membership count.
    let mut registered = BTreeMap::new();
    for m in members {
        *registered.entry(m.revision.as_str()).or_insert(0usize) += 1;
    }
    for c in &candidates {
        let leaf = c.path.rsplit('/').next().unwrap_or_default();
        let (label, destination) = if let Some(dir) = &q.move_to {
            let to = format!("{dir}/{leaf}");
            // A move creates a new revision; refuse to orphan known shared registrations.
            if registered.contains_key(c.revision.as_str())
                || !rules::safe_path(&to)
                || occupied.contains(&to.to_lowercase())
                || (q.contains.is_none()
                    && q.extension.is_none()
                    && rules::automatic(leaf).is_none())
            {
                held += 1;
                continue;
            }
            (None, Some(to))
        } else {
            let Some(label) = super::signals::label(q, &c.path, c.subject) else {
                held += 1;
                continue;
            };
            let member = Member {
                collection: label,
                revision: c.revision.clone(),
            };
            if member.validate().is_err() {
                held += 1;
                continue;
            }
            if members.contains(&member) {
                already += 1;
                continue;
            }
            (Some(member.collection), None)
        };
        if rows.len() >= MAX_ROWS {
            more += 1;
            continue;
        }
        let total = counts[&(c.size, c.hash.as_str())];
        seen.push(Seen {
            labels: registered.get(c.revision.as_str()).copied().unwrap_or(0),
            hash: (total > 1).then(|| c.hash.clone()),
            total,
        });
        rows.push(Row {
            number: rows.len() + 1,
            path: c.path.clone(),
            revision: c.revision.clone(),
            size: c.size,
            label,
            destination,
            duplicate: total > 1,
        });
    }
    (rows, seen, held, already, more)
}

/// A user-scoped listing can require pool-wide metadata reads. Only eligible
/// paths under the requested prefix enter the review. No file body reads.
pub(super) fn observe(rclone: &str, q: &Query) -> Result<Review, Problem> {
    let target = Target::open(rclone, &q.pool).map_err(|_| Problem::Unavailable)?;
    let snapshot = target.snapshot().map_err(|_| Problem::Unavailable)?;
    ready(&snapshot).map_err(|_| Problem::Blocked)?;
    let members = model::members(&snapshot.records)
        .map_err(|_| Problem::Blocked)?
        .into_iter()
        .collect();
    let mut held = 0;
    let scoped = |p: &str| {
        rules::scoped(q, p) && rules::matches(q, p.rsplit('/').next().unwrap_or_default())
    };
    let sources = target
        .sources_observed(rclone, |p| {
            if scoped(p) {
                held += 1;
            }
        })
        .map_err(|_| Problem::Unavailable)?;
    let overlay = local(&q.pool)?;
    let mut occupied = BTreeSet::new();
    if let Some(destination) = &q.move_to {
        let Some((view, stamp)) = &overlay else {
            return Err(Problem::Workspace);
        };
        if !stamp.writable_native {
            return Err(Problem::Workspace);
        }
        if !view
            .entries
            .iter()
            .any(|entry| entry.is_dir && entry.path == *destination)
        {
            return Err(Problem::Destination);
        }
        occupied.extend(view.entries.iter().map(|e| e.path.to_lowercase()));
        occupied.extend(view.versions.keys().map(|p| p.to_lowercase()));
        occupied.extend(sources.values().map(|(p, _)| p.to_lowercase()));
    }
    let mut candidates = Vec::new();
    for (revision, (path, content)) in sources {
        if !scoped(&path) {
            continue;
        }
        if !rules::safe_path(&path)
            || blake3::Hash::from_hex(&content.hash).is_err()
            || overlay.as_ref().is_some_and(|(view, _)| {
                !matches_local(view, &path, &revision, &content.hash, content.size)
            })
        {
            held += 1;
            continue;
        }
        candidates.push(Candidate {
            path,
            revision,
            size: content.size,
            hash: content.hash,
            subject: None,
        });
    }
    let (rows, seen, held, already, more) = page(q, candidates, &members, &occupied, held);
    let mut h = blake3::Hasher::new_derive_key("RPool shared membership set v1");
    for id in snapshot.records.keys() {
        h.update(id.as_bytes());
    }
    target.check(rclone, &q.pool).map_err(|_| Problem::Stale)?;
    Ok(Review {
        scope: target.token,
        stamp: overlay.map(|(_, s)| s),
        rows,
        held,
        already,
        more,
        record_state: h.finalize().to_hex().to_string(),
        records: snapshot.records.len(),
        bytes: snapshot.total,
        folder: q.folder.clone(),
        seen,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn demo(path: &str, letter: char) -> Candidate {
        Candidate {
            path: path.into(),
            revision: letter.to_string().repeat(64),
            size: 17,
            hash: "d".repeat(64),
            subject: None,
        }
    }
    #[test]
    fn candidates_are_sorted_duplicate_aware_and_bounded() {
        let q = Query::default();
        let (rows, held, already, more) = proposals(
            &q,
            vec![
                demo("Inbox/z.pdf", 'a'),
                demo("Inbox/a.PDF", 'b'),
                demo("Inbox/b.unknown", 'c'),
            ],
            &BTreeSet::new(),
            &BTreeSet::new(),
            0,
        );
        assert_eq!((rows.len(), held, already, more), (2, 1, 0, 0));
        assert_eq!(rows[0].path, "Inbox/a.PDF");
        assert!(rows.iter().all(|r| r.duplicate));
        let rows = (0..70)
            .map(|n| demo(&format!("Inbox/{n:03}.pptx"), 'a'))
            .collect();
        let (out, _, _, more) = proposals(&q, rows, &BTreeSet::new(), &BTreeSet::new(), 0);
        assert_eq!((out.len(), more), (64, 6));
    }
    #[test]
    fn existing_label_and_occupied_destination_are_not_writes() {
        let members = BTreeSet::from([Member {
            revision: "a".repeat(64),
            collection: "문서".into(),
        }]);
        let q = Query::default();
        let (rows, _, already, _) = proposals(
            &q,
            vec![demo("Inbox/a.pdf", 'a')],
            &members,
            &BTreeSet::new(),
            0,
        );
        assert!(rows.is_empty() && already == 1);
        let moving = Query {
            move_to: Some("Docs".into()),
            ..q
        };
        let (rows, held, _, _) = proposals(
            &moving,
            vec![demo("Inbox/a.pdf", 'a'), demo("Inbox/B.pdf", 'b')],
            &members,
            &BTreeSet::from(["docs/b.pdf".into()]),
            0,
        );
        assert!(rows.is_empty() && held == 2);
    }
}
