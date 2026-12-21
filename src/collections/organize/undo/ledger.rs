//! Exact-identity shared-label records for reversible direct batches. Same
//! records, replica checks and limits as `collections::add`/`remove`; the only
//! difference is that a record's content address is made durable locally
//! BEFORE it is sent, so a later undo can name exactly this write and nothing
//! else. Never retries, compensates or rebroadcasts a record by itself.
use super::super::Problem;
use crate::collections::model::{self, Record};
use crate::collections::{ready, Member, Snapshot, Target, ADD_LIMIT, REMOVE_LIMIT};
use anyhow::{ensure, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// One write attempt. Only `Verified` and `Uncertain` may have changed the cloud.
pub(super) enum Write {
    /// Nothing was sent (stale, blocked or the local intent was not durable).
    Refused,
    /// Already visible through another write; nothing sent, nothing owned.
    Present,
    /// Sent and verified on every replica; carries the exact record ID.
    Verified(String),
    /// Possibly sent without full confirmation. Never replay automatically.
    Uncertain,
}

/// Read-only mirror of the canonical v1 wire format, only to learn the
/// operation of an already decoded and validated record.
#[derive(Deserialize)]
struct Wire {
    op: Op,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Op {
    Add(Member, BTreeSet<String>),
    Remove(Member),
}

/// All records naming one member. It is visible iff an Add observed every Remove.
#[derive(Default)]
struct Trace {
    adds: BTreeMap<String, BTreeSet<String>>,
    removes: BTreeSet<String>,
}

impl Trace {
    /// Adds that currently make the member visible.
    fn effective(&self) -> BTreeSet<&str> {
        self.adds
            .iter()
            .filter(|(_, seen)| **seen == self.removes)
            .map(|(id, _)| id.as_str())
            .collect()
    }

    /// A Remove would only retract this exact add: no pre-existing, concurrent
    /// or later re-add by anyone else currently keeps the member visible.
    fn solely(&self, add: &str) -> bool {
        let effective = self.effective();
        effective.len() == 1 && effective.contains(add)
    }

    /// Any add or remove of this member, by anyone, changes the state.
    fn state(&self) -> String {
        let mut h = blake3::Hasher::new_derive_key("RPool organizer undo member state v1");
        for id in self.adds.keys() {
            h.update(b"a");
            h.update(id.as_bytes());
        }
        for id in &self.removes {
            h.update(b"r");
            h.update(id.as_bytes());
        }
        h.finalize().to_hex().to_string()
    }
}

/// Per-member traces plus the member of every Add, from one complete snapshot.
fn index(records: &BTreeMap<String, Record>) -> Result<(BTreeMap<Member, Trace>, BTreeMap<String, Member>)> {
    model::members(records)?;
    let mut traces: BTreeMap<Member, Trace> = BTreeMap::new();
    let mut adds = BTreeMap::new();
    for (id, record) in records {
        let (actual, bytes) = record.encode()?;
        ensure!(&actual == id, "collection record ID mismatch");
        match serde_json::from_slice::<Wire>(&bytes)?.op {
            Op::Add(member, seen) => {
                traces.entry(member.clone()).or_default().adds.insert(id.clone(), seen);
                adds.insert(id.clone(), member);
            }
            Op::Remove(member) => {
                traces.entry(member).or_default().removes.insert(id.clone());
            }
        }
    }
    Ok((traces, adds))
}

fn trace(records: &BTreeMap<String, Record>, member: &Member) -> Result<Trace> {
    Ok(index(records)?.0.remove(member).unwrap_or_default())
}

/// Current exact published source for one revision: path and logical size.
fn source(target: &Target, rclone: &str, revision: &str) -> Result<Option<(String, u64)>> {
    Ok(target
        .sources(rclone)?
        .get(revision)
        .map(|(path, content)| (path.clone(), content.size)))
}

fn within(snapshot: &Snapshot, bytes: &[u8], limit: u64) -> Result<()> {
    ensure!(
        snapshot
            .total
            .checked_add(bytes.len() as u64)
            .is_some_and(|n| n <= limit),
        "collection write byte limit reached; existing records are retained"
    );
    Ok(())
}

/// Same preconditions as `collections::add`. `intent` must durably record the
/// exact record ID; if it fails nothing is sent.
pub(super) fn add(
    rclone: &str,
    pool: &str,
    scope: &str,
    label: &str,
    path: &str,
    revision: &str,
    intent: impl FnOnce(&str) -> Result<()>,
) -> Write {
    let member = Member {
        collection: label.into(),
        revision: revision.into(),
    };
    let prepared = (|| -> Result<Option<(Target, String, Vec<u8>)>> {
        member.validate()?;
        let target = Target::open(rclone, pool)?;
        target.require_token(scope)?;
        let snapshot = target.snapshot()?;
        ready(&snapshot)?;
        ensure!(
            source(&target, rclone, revision)?.is_some_and(|(p, _)| p == path),
            "the published source changed"
        );
        if model::members(&snapshot.records)?.contains(&member) {
            return Ok(None);
        }
        ensure!(
            snapshot.records.len() < ADD_LIMIT.0,
            "collection write count limit reached"
        );
        let (id, bytes) =
            Record::add(target.scope.clone(), member.clone(), &snapshot.records)?.encode()?;
        within(&snapshot, &bytes, ADD_LIMIT.1)?;
        target.check(rclone, pool)?;
        Ok(Some((target, id, bytes)))
    })();
    let (target, id, bytes) = match prepared {
        Ok(Some(prepared)) => prepared,
        Ok(None) => return Write::Present,
        Err(_) => return Write::Refused,
    };
    if intent(&id).is_err() {
        return Write::Refused;
    }
    if target.publish(&id, &bytes).is_err() {
        return Write::Uncertain;
    }
    let verified = (|| -> Result<bool> {
        target.check(rclone, pool)?;
        let observed = target.snapshot()?;
        ready(&observed)?;
        Ok(observed.records.contains_key(&id)
            && trace(&observed.records, &member)?
                .effective()
                .contains(id.as_str())
            && source(&target, rclone, revision)?.is_some_and(|(p, _)| p == path))
    })();
    match verified {
        Ok(true) => Write::Verified(id),
        _ => Write::Uncertain,
    }
}

/// One owned add that is currently the sole reason its member is visible.
pub(super) struct Found {
    /// Exact Add record ID recorded before it was sent.
    pub add: String,
    /// Read back from that cloud record, never from local plaintext.
    pub member: Member,
    /// Current exact source of the revision.
    pub path: String,
    pub size: u64,
    /// Every record naming this member at observation time.
    pub state: String,
}

/// Read-only. Anything not provably solely ours is omitted, never guessed.
pub(super) fn inspect(
    rclone: &str,
    pool: &str,
    scope: &str,
    owned: &[(usize, String)],
) -> Result<BTreeMap<usize, Found>, Problem> {
    let target = Target::open(rclone, pool).map_err(|_| Problem::Unavailable)?;
    target.require_token(scope).map_err(|_| Problem::Stale)?;
    let snapshot = target.snapshot().map_err(|_| Problem::Unavailable)?;
    ready(&snapshot).map_err(|_| Problem::Blocked)?;
    let (traces, adds) = index(&snapshot.records).map_err(|_| Problem::Blocked)?;
    let sources = target.sources(rclone).map_err(|_| Problem::Unavailable)?;
    let mut found = BTreeMap::new();
    for (n, add) in owned {
        let Some(member) = adds.get(add) else { continue };
        let Some(trace) = traces.get(member).filter(|t| t.solely(add)) else {
            continue;
        };
        let Some((path, content)) = sources.get(&member.revision) else {
            continue;
        };
        found.insert(
            *n,
            Found {
                add: add.clone(),
                member: member.clone(),
                path: path.clone(),
                size: content.size,
                state: trace.state(),
            },
        );
    }
    target.check(rclone, pool).map_err(|_| Problem::Stale)?;
    Ok(found)
}

/// Retract exactly one previewed add, only if nothing about its member or
/// source changed. `intent` must durably record the Remove ID before sending.
pub(super) fn remove(
    rclone: &str,
    pool: &str,
    scope: &str,
    found: &Found,
    intent: impl FnOnce(&str) -> Result<()>,
) -> Write {
    let prepared = (|| -> Result<(Target, Trace, String, Vec<u8>)> {
        let target = Target::open(rclone, pool)?;
        target.require_token(scope)?;
        let snapshot = target.snapshot()?;
        ready(&snapshot)?;
        let before = trace(&snapshot.records, &found.member)?;
        ensure!(
            before.solely(&found.add) && before.state() == found.state,
            "membership changed since the preview"
        );
        ensure!(
            source(&target, rclone, &found.member.revision)?
                .is_some_and(|(p, s)| p == found.path && s == found.size),
            "the original changed since the preview"
        );
        ensure!(
            snapshot.records.len() < REMOVE_LIMIT.0,
            "collection write count limit reached"
        );
        let (id, bytes) = Record::remove(target.scope.clone(), found.member.clone())?.encode()?;
        within(&snapshot, &bytes, REMOVE_LIMIT.1)?;
        target.check(rclone, pool)?;
        Ok((target, before, id, bytes))
    })();
    let Ok((target, before, id, bytes)) = prepared else {
        return Write::Refused;
    };
    if intent(&id).is_err() {
        return Write::Refused;
    }
    if target.publish(&id, &bytes).is_err() {
        return Write::Uncertain;
    }
    // Remove wins over any Add that did not observe it. A new Add that raced
    // this Remove would be hidden too: report that as uncertain, never repair.
    let verified = (|| -> Result<bool> {
        target.check(rclone, pool)?;
        let observed = target.snapshot()?;
        ready(&observed)?;
        let after = trace(&observed.records, &found.member)?;
        Ok(observed.records.contains_key(&id)
            && after.effective().is_empty()
            && after.adds.keys().eq(before.adds.keys()))
    })();
    match verified {
        Ok(true) => Write::Verified(id),
        _ => Write::Uncertain,
    }
}
