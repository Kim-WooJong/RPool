//! Mount-local scheduling evidence. No probing, persisted reputation, or
//! advancement of the recovery state machine from a timing observation.
use super::{Latency, Route, Store};
use crate::storage::error::{ReadSignal, StorageError, StorageErrorKind as Kind};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(60);
const SAMPLES: usize = 128;

#[derive(Default)]
pub(super) struct Recent(VecDeque<(Instant, u64, u64)>);

impl Recent {
    pub(super) fn push(&mut self, now: Instant, elapsed: Duration, bytes: u64) {
        if self.0.len() == SAMPLES {
            self.0.pop_front();
        }
        self.0.push_back((
            now,
            elapsed.as_micros().min(u128::from(u64::MAX)) as u64,
            bytes,
        ));
    }

    pub(super) fn latency(&self, now: Instant) -> Latency {
        let mut sorted: Vec<_> = self
            .0
            .iter()
            .filter(|(at, _, _)| now.saturating_duration_since(*at) <= WINDOW)
            .map(|(_, us, _)| *us)
            .collect();
        if sorted.is_empty() {
            return Latency::default();
        }
        sorted.sort_unstable();
        let n = sorted.len();
        Latency {
            samples: n as u32,
            p50_us: Some(sorted[(n - 1) / 2]),
            p95_us: Some(sorted[n - 1 - n / 20]),
        }
    }

    /// Compare only like-sized transfers. Late samples from a different
    /// workload and single fast transfers should not redirect a reader.
    fn predict(&self, now: Instant, size: u64) -> Option<u64> {
        let mut values = [0; 16];
        let mut n = 0;
        for &(at, us, bytes) in self.0.iter().rev() {
            if now.saturating_duration_since(at) > WINDOW || bytes != size || size == 0 {
                continue;
            }
            values[n] = us;
            n += 1;
            if n == values.len() {
                break;
            }
        }
        if n < 3 {
            return None;
        }
        values[..n].sort_unstable();
        Some(values[(n - 1) / 2])
    }
}

#[derive(Default)]
pub(super) struct Health {
    route: Option<Route>,
    active: u32,
    verified: u64,
    bytes: u64,
    failed: u64,
    recent: Recent,
    last: Option<Instant>,
    last_outage: Option<Instant>,
    streak: u32,
    until: Option<Instant>,
}

/// A soft penalty only. No candidate is declared dead or removed.
#[derive(Clone, Copy)]
pub(super) struct Score {
    pub cooling: bool,
    pub active: usize,
    pub predicted: Option<u64>,
}

impl Health {
    pub(super) fn start(&mut self, route: Route) {
        self.route = Some(route);
        self.active = self.active.saturating_add(1);
    }

    pub(super) fn finish(
        &mut self,
        now: Instant,
        elapsed: Duration,
        size: u64,
        result: &anyhow::Result<()>,
    ) {
        self.active = self.active.saturating_sub(1);
        let Err(error) = result else {
            self.last = Some(now);
            self.verified = self.verified.saturating_add(1);
            self.bytes = self.bytes.saturating_add(size);
            self.recent.push(now, elapsed, size);
            self.streak = 0;
            self.last_outage = None;
            // A successful concurrent request must not shorten a live
            // provider wait. The penalty expires without a probe.
            return;
        };
        let error = error.downcast_ref::<StorageError>();
        if error.is_some_and(|e| matches!(e.kind(), Kind::Cancelled | Kind::ReadExcluded)) {
            return;
        }
        self.last = Some(now);
        self.failed = self.failed.saturating_add(1);
        let Some(e) = error else { return };
        // Permission, corrupt/missing objects, and local failures do not
        // make a different object on the same storage unavailable.
        let floor = match e.kind() {
            Kind::Timeout | Kind::TransientIo => 5,
            Kind::RateLimited => 30,
            _ => return,
        };
        self.streak = if self
            .last_outage
            .is_some_and(|t| now.saturating_duration_since(t) <= WINDOW)
        {
            (self.streak + 1).min(6)
        } else {
            1
        };
        self.last_outage = Some(now);
        let explicit = match e {
            StorageError::ReadRefusal {
                signal: ReadSignal::RequestLimit,
                read_wait,
                ..
            } => *read_wait,
            _ => e.retry_after(),
        };
        let wait = Duration::from_secs((floor << (self.streak - 1)).min(900)).max(
            explicit
                .unwrap_or_default()
                .min(Duration::from_secs(86_400)),
        );
        self.until = Some(self.until.map_or(now + wait, |t| t.max(now + wait)));
    }

    pub(super) fn score(&self, now: Instant, size: u64) -> Score {
        Score {
            cooling: self.until.is_some_and(|at| at > now),
            active: self.active as usize,
            predicted: self.recent.predict(now, size),
        }
    }

    pub(super) fn snapshot(&self, storage: u32, now: Instant) -> Store {
        Store {
            storage,
            route: self.route,
            active: self.active,
            verified: self.verified,
            failed: self.failed,
            verified_bytes: self.bytes,
            latency: self.recent.latency(now),
            cooldown_secs: self.until.map_or(0, |t| {
                t.saturating_duration_since(now).as_millis().div_ceil(1000) as u64
            }),
            last_sample_secs: self
                .last
                .map(|t| now.saturating_duration_since(t).as_secs()),
        }
    }
}
