//! One per open drive. Locks never span file access, network I/O or a wait
//! for a cache/transfer slot. Traffic remains owned by rclone::traffic.
use super::health::{Health, Recent};
use super::{Choice, Reason, Route, Snapshot};
use crate::models::Shard;
use crate::storage::rclone::remote_name;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const STORES: usize = 128;
const AHEAD: usize = 256;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Demand {
    ok: u64,
    errors: u64,
    bytes: u64,
    recent: Recent,
    baseline: Option<(Instant, u64, u64)>,
}

#[derive(Default)]
struct Decisions {
    choices: u64,
    switches: u64,
    last: Option<(Instant, Choice)>,
}

pub(crate) struct Meter {
    smart: bool,
    direct: bool,
    indices: BTreeMap<String, usize>,
    health: Vec<Mutex<Health>>,
    reads: Mutex<Demand>,
    decisions: Mutex<Decisions>,
    hits: AtomicU64,
    misses: AtomicU64,
    windows: AtomicU64,
    started: AtomicU64,
    used: AtomicU64,
    failed: AtomicU64,
    warmed: AtomicU64,
    markers: Mutex<VecDeque<String>>,
    recovered: AtomicU64,
    recovery_errors: AtomicU64,
    untracked: AtomicU64,
}

impl Meter {
    pub(crate) fn new(remotes: &[String], smart: bool, direct: bool) -> Self {
        let mut indices = BTreeMap::new();
        for (i, remote) in remotes.iter().take(STORES).enumerate() {
            if remote.len() <= 4096 && remote_name(remote).is_ok() {
                indices.entry(remote.clone()).or_insert(i);
            }
        }
        Self {
            smart,
            direct,
            indices,
            health: (0..remotes.len().min(STORES))
                .map(|_| Mutex::default())
                .collect(),
            reads: Mutex::default(),
            decisions: Mutex::default(),
            hits: 0.into(),
            misses: 0.into(),
            windows: 0.into(),
            started: 0.into(),
            used: 0.into(),
            failed: 0.into(),
            warmed: 0.into(),
            markers: Mutex::default(),
            recovered: 0.into(),
            recovery_errors: 0.into(),
            untracked: 0.into(),
        }
    }
    pub(crate) fn smart(&self) -> bool {
        self.smart
    }

    /// A remote string with a matching prefix alone is not a pool binding.
    fn index(&self, s: &Shard) -> Option<usize> {
        let index = *self.indices.get(&s.remote)?;
        let base = s.remote.trim_end_matches('/');
        let suffix = s.object.strip_prefix(base)?;
        let suffix = if base.ends_with(':') {
            suffix
        } else {
            suffix.strip_prefix('/')?
        };
        if suffix.len() > 4096
            || suffix
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '\\'))
            || suffix
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
        {
            return None;
        }
        Some(index)
    }
    pub(crate) fn knows(&self, s: &Shard) -> bool {
        self.index(s).is_some()
    }
    pub(crate) fn cooling(&self, s: &Shard) -> bool {
        self.smart
            && self
                .index(s)
                .is_some_and(|i| lock(&self.health[i]).score(Instant::now(), s.size).cooling)
    }

    pub(crate) fn attempt(
        &self,
        s: &Shard,
        route: Route,
        run: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let Some(i) = self.index(s) else {
            self.untracked.fetch_add(1, Relaxed);
            return run();
        };
        let health = &self.health[i];
        lock(health).start(route);
        let start = Instant::now();
        let result = run();
        let mut state = lock(health);
        let now = Instant::now();
        state.finish(now, now.duration_since(start), s.size, &result);
        result
    }

    /// Input order is the existing stable scheduler order. Never prefer a
    /// lagging lane. Compare medians only with evidence for both contenders.
    pub(crate) fn choose(
        &self,
        options: &[(usize, &Shard, bool, usize)],
        parity: bool,
    ) -> Option<usize> {
        self.rank(options, parity, false)
    }

    /// On a failed original use the best remaining source, not simply the
    /// second entry. If an alternative failed, preserve the original's turn.
    pub(crate) fn retry(&self, options: &[(usize, &Shard, bool, usize)]) -> Option<usize> {
        self.rank(options, false, true)
    }

    fn rank(
        &self,
        options: &[(usize, &Shard, bool, usize)],
        parity: bool,
        retry: bool,
    ) -> Option<usize> {
        if !self.smart || options.is_empty() {
            return None;
        }
        let now = Instant::now();
        let mut scores = Vec::with_capacity(options.len());
        for &(id, s, lagging, local_load) in options {
            let i = self.index(s)?;
            let score = lock(&self.health[i]).score(now, s.size);
            scores.push((
                id,
                i,
                (lagging, score.cooling, local_load.max(score.active)),
                score.predicted,
            ));
        }
        let first = scores[0];
        let mut best = *scores.iter().min_by_key(|c| c.2)?;
        if let Some(original) = best.3 {
            if let Some(fast) = scores
                .iter()
                .filter(|c| c.2 == best.2 && c.3.is_some())
                .min_by_key(|c| c.3)
            {
                if fast
                    .3
                    .is_some_and(|v| original.saturating_sub(v) >= (original / 5).max(2_000))
                {
                    best = *fast;
                }
            }
        }
        let reason = if retry {
            Reason::Retry
        } else if first.0 == best.0 {
            if parity {
                Reason::Parity
            } else {
                Reason::Original
            }
        } else if (first.2).1 != (best.2).1 {
            Reason::Cooling
        } else if first.2 != best.2 {
            Reason::LessBusy
        } else {
            Reason::Faster
        };
        self.record(
            best.1,
            options.len(),
            reason,
            parity,
            retry || first.0 != best.0,
        );
        Some(best.0)
    }
    fn record(&self, i: usize, n: usize, reason: Reason, parity: bool, changed: bool) {
        let mut state = lock(&self.decisions);
        state.choices = state.choices.saturating_add(1);
        state.switches = state.switches.saturating_add(u64::from(changed));
        state.last = Some((
            Instant::now(),
            Choice {
                storage: (i + 1) as u32,
                candidates: n as u32,
                reason,
                parity,
                age_secs: 0,
            },
        ));
    }
    pub(crate) fn demand(&self, elapsed: Duration, result: &anyhow::Result<Vec<u8>>) {
        let mut d = lock(&self.reads);
        if let Ok(bytes) = result {
            d.ok = d.ok.saturating_add(1);
            d.bytes = d.bytes.saturating_add(bytes.len() as u64);
            d.recent.push(Instant::now(), elapsed, bytes.len() as u64);
        } else {
            d.errors = d.errors.saturating_add(1);
        }
    }
    pub(crate) fn cache(&self, hit: bool) {
        (if hit { &self.hits } else { &self.misses }).fetch_add(1, Relaxed);
    }
    pub(crate) fn window(&self, shards: usize, chunks: usize) {
        self.windows
            .store((shards as u64) << 32 | chunks as u64, Relaxed);
    }
    /// Invalidate a marker when starting another physical fetch of this key.
    pub(crate) fn fetching(&self, name: &str, ahead: bool) {
        if ahead {
            self.started.fetch_add(1, Relaxed);
        }
        lock(&self.markers).retain(|n| n != name);
    }
    pub(crate) fn prefetched(&self, name: String, bytes: u64, success: bool) {
        if !success {
            self.failed.fetch_add(1, Relaxed);
            return;
        }
        self.warmed.fetch_add(bytes, Relaxed);
        let mut markers = lock(&self.markers);
        if markers.len() >= AHEAD {
            markers.pop_front();
        }
        markers.push_back(name);
    }
    pub(crate) fn consumed(&self, name: &str) {
        let mut markers = lock(&self.markers);
        if let Some(i) = markers.iter().position(|n| n == name) {
            markers.remove(i);
            self.used.fetch_add(1, Relaxed);
        }
    }
    pub(crate) fn recovery(&self, success: bool) {
        (if success {
            &self.recovered
        } else {
            &self.recovery_errors
        })
        .fetch_add(1, Relaxed);
    }
    pub(crate) fn snapshot(&self) -> Snapshot {
        let mut d = lock(&self.reads);
        let now = Instant::now();
        let rates = d.baseline.and_then(|(last, ok, bytes)| {
            let dt = now.saturating_duration_since(last).as_secs_f64();
            (0.0 < dt && dt <= 10.0)
                .then(|| ((d.ok - ok) as f64 / dt, (d.bytes - bytes) as f64 / dt))
        });
        d.baseline = Some((now, d.ok, d.bytes));
        let (reads, read_errors, read_bytes, read_latency) =
            (d.ok, d.errors, d.bytes, d.recent.latency(now));
        drop(d);
        let stores = self
            .health
            .iter()
            .enumerate()
            .map(|(i, h)| lock(h).snapshot(i as u32 + 1, now))
            .collect();
        let windows = self.windows.load(Relaxed);
        let decisions = lock(&self.decisions);
        Snapshot {
            smart: self.smart,
            direct: self.direct,
            reads,
            read_errors,
            read_bytes,
            read_latency,
            reads_per_second: rates.map(|r| r.0),
            bytes_per_second: rates.map(|r| r.1),
            cache_hits: self.hits.load(Relaxed),
            cache_misses: self.misses.load(Relaxed),
            prefetch_started: self.started.load(Relaxed),
            prefetch_used: self.used.load(Relaxed),
            prefetch_failed: self.failed.load(Relaxed),
            prefetch_bytes: self.warmed.load(Relaxed),
            ahead_shards: (windows >> 32) as u32,
            ahead_chunks: windows as u32,
            recoveries: self.recovered.load(Relaxed),
            recovery_errors: self.recovery_errors.load(Relaxed),
            choices: decisions.choices,
            switches: decisions.switches,
            last_choice: decisions.last.map(|(t, mut choice)| {
                choice.age_secs = now.saturating_duration_since(t).as_secs();
                choice
            }),
            stores,
            untracked: self.untracked.load(Relaxed),
        }
    }
}
