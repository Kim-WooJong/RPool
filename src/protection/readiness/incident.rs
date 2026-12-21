//! Read-only incident evidence for one enrolled scheduled restic job.
//!
//! Combines the verified checkpoint with two local observations taken through
//! the pinned repository handle: whether restic lock entries are visible and,
//! only on request and only when no lock was seen, how many strictly named
//! snapshot objects exist. It never takes or clears a lock, writes, retries,
//! launches restic or reads lock, snapshot, source, tool or password contents.
//! No owner is inferred and nothing here claims remote or restore evidence.
//! A scoped job uses the same checked projection as the normal reader; its
//! window, expiry and caps are never part of this reply.
use super::{Phase, ScheduleReport};
use anyhow::{anyhow, ensure, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod listing;
#[cfg(test)]
mod tests;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use listing::{locks, snapshots};

/// Separate from the general readiness envelope; old reports are unchanged.
const SCHEMA: &str = "rpool.readiness.incident.v1";
/// Maximum accepted bytes, including an optional single trailing LF.
const LIMIT: usize = 4096;
/// Upper bound on counted snapshot objects and on scanned lock entries.
const ENTRIES: usize = 4096;
/// A lock's holder is never identified from its contents.
const OWNER: &str = "unknown";

/// Observation of the repository's `locks` directory, never its contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LockState {
    /// At least one well-formed lock entry was visible.
    Present,
    /// Both probes found no `locks` directory or an empty one.
    NoneObserved,
    /// Unreadable, unexpected or unstable; never treat as "no lock".
    Unknown,
}

/// Local evidence only. `due` stays an observation, never permission to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IncidentReport {
    pub checkpoint: ScheduleReport,
    pub last_attempt_slot: Option<u64>,
    pub locks: LockState,
    pub count_requested: bool,
    pub snapshot_objects: Option<u32>,
}

/// Fixed field order; the constant fields refuse any inflated claim.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    schema: String,
    checkpoint: ScheduleReport,
    last_attempt_slot: Option<u64>,
    locks: LockState,
    count_requested: bool,
    snapshot_objects: Option<u32>,
    owner: String,
    automatic_retry: bool,
    remote_verified: bool,
    restore_verified: bool,
}

impl IncidentReport {
    /// The checkpoint's own rules plus the attempt slot and count invariants.
    fn valid(&self) -> bool {
        let c = &self.checkpoint;
        c.valid()
            && self.last_attempt_slot.is_none_or(|s| {
                s > 0 && s < c.next_due && (c.next_due - s) % c.interval_seconds == 0
            })
            && match (c.last_saved_slot, self.last_attempt_slot) {
                (None, _) => true,
                (Some(saved), Some(attempt)) => saved <= attempt,
                (Some(_), None) => false,
            }
            && (c.phase != Phase::Ready || c.last_saved_slot == self.last_attempt_slot)
            // A scope hold follows a claim (before intent) or a reconciled save.
            && (c.phase != Phase::ScopeHeld || self.last_attempt_slot.is_some())
            && self.snapshot_objects.is_none_or(|n| {
                self.count_requested
                    && self.locks == LockState::NoneObserved
                    && n as usize <= ENTRIES
            })
    }

    fn wire(&self) -> Wire {
        Wire {
            schema: SCHEMA.into(),
            checkpoint: self.checkpoint.clone(),
            last_attempt_slot: self.last_attempt_slot,
            locks: self.locks,
            count_requested: self.count_requested,
            snapshot_objects: self.snapshot_objects,
            owner: OWNER.into(),
            automatic_retry: false,
            remote_verified: false,
            restore_verified: false,
        }
    }

    /// Canonical compact JSON without a trailing LF; refuses inconsistent data.
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        ensure!(self.valid(), "inconsistent incident report");
        let bytes = serde_json::to_vec(&self.wire())?;
        // Leave room for the one LF a line-oriented reader may append.
        ensure!(bytes.len() < LIMIT, "incident report too large");
        Ok(bytes)
    }

    /// Strict inverse of `encode`, optionally followed by exactly one LF.
    /// Extra, missing or reordered fields, other spacing, another schema,
    /// a claimed owner, retry or remote/restore verification are refused.
    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > LIMIT {
            return None;
        }
        let line = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        if line.contains(&b'\n') {
            return None;
        }
        let wire: Wire = serde_json::from_slice(line).ok()?;
        if wire.schema != SCHEMA
            || wire.owner != OWNER
            || wire.automatic_retry
            || wire.remote_verified
            || wire.restore_verified
        {
            return None;
        }
        // A dropped nullable field must not silently become `null`.
        if serde_json::to_vec(&wire).ok()? != line {
            return None;
        }
        let report = Self {
            checkpoint: wire.checkpoint,
            last_attempt_slot: wire.last_attempt_slot,
            locks: wire.locks,
            count_requested: wire.count_requested,
            snapshot_objects: wire.snapshot_objects,
        };
        report.valid().then_some(report)
    }
}

/// Any visible lock wins; otherwise both probes must agree on "none".
fn combine(first: LockState, second: LockState) -> LockState {
    match (first, second) {
        (LockState::Present, _) | (_, LockState::Present) => LockState::Present,
        (LockState::NoneObserved, LockState::NoneObserved) => LockState::NoneObserved,
        _ => LockState::Unknown,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn locks(_: &File) -> LockState {
    LockState::Unknown
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn snapshots(_: &File) -> Option<u32> {
    None
}

/// Lock probe, optional count, lock probe. A count is kept only when neither
/// probe saw a lock or anything unexpected.
fn probe(root: &File, count: bool) -> (LockState, Option<u32>) {
    let first = locks(root);
    let objects = if count && first == LockState::NoneObserved {
        snapshots(root)
    } else {
        None
    };
    let state = combine(first, locks(root));
    (state, objects.filter(|_| state == LockState::NoneObserved))
}

/// Inspect the exact enrolled repository without any write or process. Errors
/// are generic: no path, ID, parser or OS text reaches the caller.
pub(crate) fn inspect(repo: &Path, count_snapshots: bool) -> Result<IncidentReport> {
    let failed = || {
        anyhow!("Incident evidence is missing, unsafe, pending, changed or for another profile; nothing was changed.")
    };
    let (checkpoint, last_attempt_slot, (locks, snapshot_objects)) =
        super::schedule::incident::observe(repo, |root| probe(root, count_snapshots))
            .map_err(|_| failed())?;
    let report = IncidentReport {
        checkpoint,
        last_attempt_slot,
        locks,
        count_requested: count_snapshots,
        snapshot_objects,
    };
    if !report.valid() {
        return Err(failed());
    }
    Ok(report)
}
