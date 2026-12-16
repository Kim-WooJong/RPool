//! Live-only, per-drive read observations. No addresses, paths or error strings
//! cross the monitor boundary. One-based storage numbers index NetStatus.remotes.
use serde::{Deserialize, Serialize};

mod health;
mod meter;
pub(crate) use meter::Meter;

/// Exact nearest ranks within a bounded recent sample, not histogram ceilings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Latency {
    pub samples: u32,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
}

/// Only routes actually used for a whole-shard read are identified here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Route {
    Rclone,
    Local,
    Https,
}

/// Why a source was scheduled. A selection is not a successful transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    Original,
    Faster,
    LessBusy,
    Cooling,
    Retry,
    Parity,
}

/// Last decision among candidates, not the current foreground object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Choice {
    pub storage: u32,
    pub candidates: u32,
    pub reason: Reason,
    pub parity: bool,
    pub age_secs: u64,
}

/// Full shard attempts only. Latencies include verification and sink writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Store {
    pub storage: u32,
    pub route: Option<Route>,
    pub active: u32,
    pub verified: u64,
    pub failed: u64,
    pub verified_bytes: u64,
    pub latency: Latency,
    pub cooldown_secs: u64,
    pub last_sample_secs: Option<u64>,
}

/// Counts since drive open; latency windows use at most 128 successes in 60s.
/// Cache hits/misses describe first lookup of a demanded full-shard slice;
/// joined flights and ranged/streamed returns do not become disk hits.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub smart: bool,
    pub direct: bool,
    pub reads: u64,
    pub read_errors: u64,
    pub read_bytes: u64,
    pub read_latency: Latency,
    pub reads_per_second: Option<f64>,
    pub bytes_per_second: Option<f64>,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub prefetch_started: u64,
    pub prefetch_used: u64,
    pub prefetch_failed: u64,
    pub prefetch_bytes: u64,
    pub ahead_shards: u32,
    pub ahead_chunks: u32,
    pub recoveries: u64,
    pub recovery_errors: u64,
    pub choices: u64,
    pub switches: u64,
    pub last_choice: Option<Choice>,
    pub stores: Vec<Store>,
    pub untracked: u64,
}

#[cfg(test)]
mod tests;
