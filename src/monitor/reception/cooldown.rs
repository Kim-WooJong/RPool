//! Admission for the next automatic, all-replica pull. A hold is not an
//! attempt. No sleep, I/O, persisted account name or wall-clock scheduling.
use super::{Cause, Issue};
use crate::storage::admin::RemoteCatalog;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The reporting replica, never a credential, path or account identifier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReadWait {
    pub issue: Issue,
    pub consecutive: u32,
    pub not_before_unix: u64,
}

struct Hold {
    issue: Issue,
    consecutive: u32,
    until: Instant,
}

#[derive(Default)]
pub(super) struct Book {
    // One-based representative ordinal; default to separate replica keys.
    groups: Vec<usize>,
    holds: BTreeMap<Option<usize>, Hold>,
    next_period: Option<Instant>,
}

impl Book {
    /// Use the mount's existing validated catalog, not a second config dump.
    /// In particular don't merge unknown aliases, provider types, similarly
    /// named remotes, or the catch-all unverified capacity domain.
    pub(super) fn bound(catalog: &RemoteCatalog, roots: &[String]) -> Self {
        let mut first = BTreeMap::new();
        let groups = roots.iter().enumerate().map(|(i, root)| {
            let row = i + 1;
            match catalog.placement_target(root) {
                Ok(name) if !name.is_empty() => *first.entry(name).or_insert(row),
                _ => row,
            }
        }).collect();
        Self { groups, ..Self::default() }
    }

    fn key(&self, issue: Issue) -> Option<usize> {
        issue.replica.map(|n| self.groups.get(n.saturating_sub(1)).copied().unwrap_or(n))
    }

    pub(super) fn ready(&self, now: Instant) -> bool {
        self.holds.values().all(|hold| now >= hold.until)
    }

    pub(super) fn schedule(&mut self, last: Option<Instant>, interval: Duration) {
        self.next_period = last.and_then(|start| start.checked_add(interval));
    }

    pub(super) fn record(&mut self, now: Instant, partial: bool, issues: &BTreeSet<Issue>) {
        if issues.is_empty() {
            self.holds.clear();
            return;
        }
        // Charge at most one strike per group per actual attempt. Keep the
        // strongest observed delay, not the order a BTreeSet happens to use.
        let mut round: BTreeMap<Option<usize>, Hold> = BTreeMap::new();
        for &issue in issues {
            let key = self.key(issue);
            let strikes = self.holds.get(&key).map_or(1, |h| h.consecutive.saturating_add(1));
            let Some(delay) = delay(issue, strikes) else { continue };
            let mut clean = issue;
            clean.read_wait = None;
            let hold = Hold { issue: clean, consecutive: strikes, until: now + delay };
            if round.get(&key).is_none_or(|old| hold.until > old.until) {
                round.insert(key, hold);
            }
        }
        // A hard failure can short-circuit before any later replica was tried.
        // Partial completion, unlike that case, traversed all required lists.
        if partial {
            self.holds.retain(|key, hold| hold.until > now || round.contains_key(key));
        }
        for (key, mut hold) in round {
            if let Some(old) = self.holds.get(&key) {
                if old.until > hold.until {
                    hold.until = old.until;
                    hold.issue = old.issue;
                }
            }
            self.holds.insert(key, hold);
        }
    }

    /// Project monotonic deadlines at sample time; a clock adjustment must
    /// not shorten the real wait. Round display times up to a whole second.
    pub(super) fn snapshot(&self, idle_failure: bool) -> (Vec<ReadWait>, Option<u64>) {
        let now = Instant::now();
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let project = |deadline: Instant| {
            let at = wall.saturating_add(deadline.saturating_duration_since(now));
            at.as_secs().saturating_add(u64::from(at.subsec_nanos() != 0))
        };
        let mut next = self.next_period;
        let mut waits = Vec::new();
        for hold in self.holds.values().filter(|h| h.until > now) {
            next = next.max(Some(hold.until));
            waits.push(ReadWait {
                issue: hold.issue,
                consecutive: hold.consecutive,
                not_before_unix: project(hold.until),
            });
        }
        (waits, next.filter(|t| idle_failure && *t > now).map(project))
    }
}

fn delay(issue: Issue, strikes: u32) -> Option<Duration> {
    let factor = 1u64 << strikes.saturating_sub(1).min(8);
    let seconds = match issue.cause {
        Cause::RequestLimit => (30 * factor).min(900),
        Cause::Connection | Cause::Timeout => (5 * factor).min(300),
        // Repeated denials need less polling too, but remain distinct from a
        // confirmed limit. Neither classification nor write policy changes.
        Cause::Http403 | Cause::AccessDenied | Cause::Authentication => (60 * factor).min(900),
        _ => return None,
    };
    let explicit = issue.read_wait.unwrap_or_default().min(Duration::from_secs(86_400));
    Some(explicit.max(Duration::from_secs(seconds)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::reception::Tracker;
    use crate::storage::error::StorageError;

    fn limited(index: usize, seconds: u64) -> Issue {
        let error = StorageError::RateLimited {
            retry_after: Some(Duration::from_secs(seconds)),
            detail: "not for the status file".into(),
        };
        Issue::from_error(&Issue::at(index, error.into()))
    }

    #[test]
    fn only_proven_aliases_share_a_strike_and_the_longest_wait_wins() {
        let catalog = RemoteCatalog::parse(&serde_json::json!({
            "a": {"type": "crypt", "remote": "base:one"},
            "b": {"type": "alias", "remote": "base:two"},
            "base": {"type": "drive"},
            "c": {"type": "drive"},
            "aggregate": {"type": "union"}
        })).unwrap();
        let roots = ["a:", "b:", "c:", "unknown:", "aggregate:"].map(String::from);
        let mut book = Book::bound(&catalog, &roots);
        let now = Instant::now();
        book.record(now, true, &BTreeSet::from([
            limited(0, 0), limited(1, 120), limited(2, 0), limited(3, 0), limited(4, 0),
        ]));
        assert_eq!(book.holds.len(), 4);
        assert_eq!(book.holds[&Some(1)].consecutive, 1);
        assert!(!book.ready(now + Duration::from_secs(119)));
        let retry = now + Duration::from_secs(120);
        assert!(book.ready(retry));
        book.record(retry, false, &BTreeSet::from([limited(0, 0)]));
        assert_eq!(book.holds[&Some(1)].until, retry + Duration::from_secs(60));
        assert_eq!(book.holds[&Some(3)].consecutive, 1);
        book.record(retry, false, &BTreeSet::new());
        assert!(book.ready(retry));
        assert!(book.holds.is_empty());
    }

    #[test]
    fn waits_are_bounded_and_never_create_attempts() {
        assert_eq!(delay(limited(0, 0), u32::MAX), Some(Duration::from_secs(900)));
        assert_eq!(delay(limited(0, u64::MAX), 1), Some(Duration::from_secs(86_400)));
        assert!(delay(Issue::unlocated(Cause::Interrupted), 1).is_none());
        let tracker = Tracker::default();
        let older = tracker.begin();
        tracker.begin().finish(false, BTreeSet::from([limited(0, 80)]));
        older.finish(false, BTreeSet::new());
        tracker.schedule(Some(Instant::now()), Duration::from_secs(300));
        for _ in 0..3 {
            assert!(!tracker.periodic_ready());
        }
        let status = tracker.snapshot(300).unwrap();
        assert!(status.next_retry_unix.unwrap() > status.read_waits[0].not_before_unix);
        assert_eq!(status.failure.as_ref().unwrap().consecutive, 1);
        assert!(status.in_progress_since_unix.is_none());
        assert!(status.last_success_unix.is_none());
        let json = serde_json::to_string(&status).unwrap();
        assert!(!json.contains("not for the status file"));
        assert_eq!(serde_json::from_str::<super::super::Reception>(&json).unwrap(), status);
        // A deliberate complete verification is not subject to periodic admission.
        tracker.begin().finish(false, BTreeSet::new());
        assert!(tracker.periodic_ready());
        let recovered = tracker.snapshot(300).unwrap();
        assert!(recovered.read_waits.is_empty() && recovered.next_retry_unix.is_none());
        assert!(recovered.failure.is_none() && recovered.last_success_unix.is_some());
    }
}
