//! Per-open-drive observations and admission of periodic metadata pulls only.
mod cooldown;
mod issue;
pub(crate) mod startup;
pub(crate) use cooldown::ReadWait;
pub(crate) use issue::{Cause, Issue};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

/// Mounted-session status only; not written to a pool or to bandwidth history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Reception {
    pub interval_seconds: u64,
    pub last_success_unix: Option<u64>,
    pub in_progress_since_unix: Option<u64>,
    pub failure: Option<Failure>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_waits: Vec<ReadWait>,
    /// Latest of normal cadence and all required read holds, not a promise
    /// that the worker will actually start at that exact instant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_unix: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Failure {
    pub since_unix: u64,
    pub consecutive: u64,
    /// The latest round applied usable metadata but skipped incomplete records.
    pub partial: bool,
    /// Only observed issues from this round; later roots may not have been queried.
    pub issues: BTreeSet<Issue>,
}

impl Reception {
    /// A fresh monitor heartbeat does not imply a fresh directory listing.
    pub(crate) fn stale(&self, now: u64) -> bool {
        self.failure.is_some()
            || self
                .last_success_unix
                .and_then(|at| now.checked_sub(at))
                .is_none_or(|age| age >= self.interval_seconds.saturating_mul(3).max(60))
    }
}

#[derive(Default)]
struct State {
    next: u64,
    applied: u64,
    /// Changes even on a failure immediately followed by success within the
    /// same wall-clock second. Not serialized or shared between mount runs.
    conflict_epoch: u64,
    pending: BTreeMap<u64, u64>,
    last_success: Option<u64>,
    failure: Option<Failure>,
    cooldown: cooldown::Book,
}

/// The second lock serializes only pull registration and the final local
/// conflict commit. A pull never holds it while doing network or namespace I/O.
#[derive(Default)]
pub(crate) struct Tracker(Mutex<State>, Mutex<()>);

impl Tracker {
    pub(crate) fn with_catalog(catalog: &crate::storage::admin::RemoteCatalog, roots: &[String]) -> Self {
        Self(Mutex::new(State {
            cooldown: cooldown::Book::bound(catalog, roots),
            ..State::default()
        }), Mutex::new(()))
    }

    /// Only Maintenance calls this. Never gate begin(): startup, deliberate
    /// strict verification and history operations must run their real reads.
    pub(crate) fn periodic_ready(&self) -> bool {
        let s = self.0.lock().unwrap_or_else(|p| p.into_inner());
        s.cooldown.ready(std::time::Instant::now())
    }

    pub(crate) fn schedule(&self, last: Option<std::time::Instant>, interval: std::time::Duration) {
        let mut s = self.0.lock().unwrap_or_else(|p| p.into_inner());
        s.cooldown.schedule(last, interval);
    }

    pub(crate) fn begin(&self) -> Attempt<'_> {
        let _admission = self.1.lock().unwrap_or_else(|p| p.into_inner());
        let mut s = self.0.lock().unwrap_or_else(|p| p.into_inner());
        s.next += 1;
        let id = s.next;
        s.pending.insert(id, crate::utils::now_unix());
        Attempt {
            tracker: self,
            id,
            closed: false,
        }
    }

    /// A successful no-change poll is not a different review. A partial,
    /// cancelled or failed pull always invalidates outstanding decisions.
    pub(crate) fn conflict_epoch(&self) -> Option<u64> {
        let s = self.0.lock().ok()?;
        let last = s.last_success?;
        (last > 0 && last <= crate::utils::now_unix() && s.pending.is_empty()
            && s.failure.is_none() && s.conflict_epoch != u64::MAX)
            .then_some(s.conflict_epoch)
    }

    /// Pending pulls fail the check. New pulls register only after this guard
    /// is dropped. The status mutex is never held over a durable namespace save.
    pub(crate) fn hold_conflict(&self, expected: u64) -> Option<std::sync::MutexGuard<'_, ()>> {
        let guard = self.1.lock().ok()?;
        (self.conflict_epoch() == Some(expected)).then_some(guard)
    }

    pub(crate) fn snapshot(&self, interval_seconds: u64) -> Option<Reception> {
        let s = self.0.lock().ok()?;
        if s.next == 0 {
            return None;
        }
        let (read_waits, next_retry_unix) = s.cooldown.snapshot(s.failure.is_some() && s.pending.is_empty());
        Some(Reception {
            interval_seconds,
            last_success_unix: s.last_success,
            in_progress_since_unix: s.pending.first_key_value().map(|(_, at)| *at),
            failure: s.failure.clone(),
            read_waits,
            next_retry_unix,
        })
    }
}

/// A delayed history operation cannot clear a newer periodic failure. The lock
/// is never held across namespace work, remote I/O, or local persistence.
pub(crate) struct Attempt<'a> {
    tracker: &'a Tracker,
    id: u64,
    closed: bool,
}

impl Attempt<'_> {
    pub(crate) fn finish(mut self, partial: bool, issues: BTreeSet<Issue>) {
        self.record(partial, issues);
    }

    fn record(&mut self, partial: bool, issues: BTreeSet<Issue>) {
        self.closed = true;
        let mut s = self.tracker.0.lock().unwrap_or_else(|p| p.into_inner());
        s.pending.remove(&self.id);
        // A delayed failure may not clear a newer success, but its overlap
        // still makes a previously reviewed decision unsafe to reuse.
        if partial || !issues.is_empty() {
            s.conflict_epoch = s.conflict_epoch.saturating_add(1);
        }
        if self.id <= s.applied {
            return;
        }
        s.applied = self.id;
        s.cooldown.record(std::time::Instant::now(), partial, &issues);
        let now = crate::utils::now_unix();
        if issues.is_empty() {
            s.last_success = Some(now);
            s.failure = None;
        } else {
            let previous = s.failure.take();
            s.failure = Some(Failure {
                since_unix: previous.as_ref().map_or(now, |f| f.since_unix),
                consecutive: previous.map_or(1, |f| f.consecutive.saturating_add(1)),
                partial,
                issues: issues.into_iter().map(|mut issue| {
                    issue.read_wait = None;
                    issue
                }).collect(),
            });
        }
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if !self.closed {
            self.record(
                false,
                BTreeSet::from([Issue::unlocated(Cause::Interrupted)]),
            );
        }
    }
}

#[cfg(test)]
mod qualification;
#[cfg(test)]
mod commit_gate_tests;
