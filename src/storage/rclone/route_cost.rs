//! Local measurements of *different* boundaries, not an attribution model.
//! No path, CLI argument, provider text or account key is retained. Recording
//! does not allocate, block a read or change an error/fallback decision.
use super::daemon::Failure;
use crate::storage::error::{StorageError, StorageErrorKind};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

const LIMITS_MS: [u64; 18] = [
    1, 2, 5, 10, 25, 50, 100, 250, 500, 1000, 2500, 5000, 7500, 10000, 15000, 20000, 25000, 30000,
];
const N: usize = LIMITS_MS.len() + 1;
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Enabled only when a registered live monitor binds its phase collector.
pub(crate) fn enable() {
    ACTIVE.store(true, Relaxed);
}

/// Rows are separate fields to bound JSON size, including on older viewers.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Report {
    pub spawn: Row,
    pub files_only: Row,
    pub rc_stat: Row,
    pub rc_read: Row,
    pub rc_list: Row,
    pub rc_upload: Row,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Row {
    pub calls: u64,
    /// Legacy total: all definite non-OK replies including NotFound.
    pub errors: u64,
    pub fallback: u64,
    pub upper_ms: Option<u64>,
    /// Absent for CLI operations and older writers. Never infer zero misses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcomes: Option<Outcomes>,
}

/// A disjoint partition of daemon results, not a provider failure rate.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Outcomes {
    pub ok: u64,
    pub missing: u64,
    pub existing: u64,
    pub cancelled: u64,
    pub denied: u64,
    pub limited: u64,
    pub timeout: u64,
    pub transient: u64,
    pub unknown: u64,
    pub other: u64,
}

#[derive(Clone, Copy)]
enum Slot {
    Ok,
    Fallback,
    Missing,
    Existing,
    Cancelled,
    Denied,
    Limited,
    Timeout,
    Transient,
    Unknown,
    Other,
}
const SLOTS: usize = Slot::Other as usize + 1;

fn classify(error: &StorageError) -> Slot {
    use StorageErrorKind as K;
    match error.kind() {
        K::NotFound => Slot::Missing,
        K::AlreadyExists => Slot::Existing,
        K::Cancelled => Slot::Cancelled,
        K::Authentication | K::PermissionDenied => Slot::Denied,
        K::RateLimited => Slot::Limited,
        K::Timeout => Slot::Timeout,
        K::TransientIo => Slot::Transient,
        K::UnknownOutcome => Slot::Unknown,
        _ => Slot::Other,
    }
}

impl Row {
    pub(crate) fn p95(&self) -> String {
        match (self.calls, self.upper_ms) {
            (0, _) => "—".into(),
            (_, Some(ms)) => format!("≤{ms} ms"),
            (_, None) => format!(">{} ms", LIMITS_MS[LIMITS_MS.len() - 1]),
        }
    }
}

struct Meter([[AtomicU64; N]; SLOTS]);
impl Meter {
    const EMPTY: Self = Self([const { [const { AtomicU64::new(0) }; N] }; SLOTS]);
    fn record(&self, kind: Slot, elapsed: Duration) {
        let at = LIMITS_MS.partition_point(|&ms| elapsed > Duration::from_millis(ms));
        self.0[kind as usize][at].fetch_add(1, Relaxed);
    }
    fn row(&self, daemon: bool) -> Row {
        let values = self
            .0
            .each_ref()
            .map(|bins| bins.each_ref().map(|v| v.load(Relaxed)));
        // Derive every subtotal from the same loaded bins, never a separate
        // counter sampled before/after a concurrent operation completes.
        let [ok, fallback, missing, existing, cancelled, denied, limited, timeout, transient, unknown, other] =
            values.each_ref().map(|bins| bins.iter().sum::<u64>());
        let errors = missing
            + existing
            + cancelled
            + denied
            + limited
            + timeout
            + transient
            + unknown
            + other;
        let calls = ok + errors + fallback;
        let mut seen = 0u64;
        let upper_ms = LIMITS_MS.iter().enumerate().find_map(|(i, &ms)| {
            seen += values.iter().map(|r| r[i]).sum::<u64>();
            (calls != 0 && seen >= calls - calls / 20).then_some(ms)
        });
        Row {
            calls,
            errors,
            fallback,
            upper_ms,
            outcomes: daemon.then_some(Outcomes {
                ok,
                missing,
                existing,
                cancelled,
                denied,
                limited,
                timeout,
                transient,
                unknown,
                other,
            }),
        }
    }
}

static SPAWN: Meter = Meter::EMPTY;
static FILES_ONLY: Meter = Meter::EMPTY;
static STAT: Meter = Meter::EMPTY;
static READ: Meter = Meter::EMPTY;
static LIST: Meter = Meter::EMPTY;
static UPLOAD: Meter = Meter::EMPTY;

pub(super) enum Rpc {
    Stat,
    Read,
    List,
    Upload,
}

/// One high-level call to the existing daemon. `Fallback` is not a second
/// attempt or proof that a second command ever started.
pub(super) fn rpc<T>(kind: Rpc, run: impl FnOnce() -> Result<T, Failure>) -> Result<T, Failure> {
    if !ACTIVE.load(Relaxed) {
        return run();
    }
    let meter = match kind {
        Rpc::Stat => &STAT,
        Rpc::Read => &READ,
        Rpc::List => &LIST,
        Rpc::Upload => &UPLOAD,
    };
    let start = Instant::now();
    let result = run();
    let slot = match &result {
        Ok(_) => Slot::Ok,
        Err(Failure::Definite(error)) => classify(error),
        Err(Failure::Fallback) => Slot::Fallback,
    };
    meter.record(slot, start.elapsed());
    result
}

/// Spawn measures only `Command::spawn`, not backend initialization or exit.
/// Listings include provider time and *overlap* the spawn measurement.
pub(super) fn command<T, E>(spawn: bool, run: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    if !ACTIVE.load(Relaxed) {
        return run();
    }
    let start = Instant::now();
    let result = run();
    let counter = if spawn { &SPAWN } else { &FILES_ONLY };
    counter.record(
        if result.is_err() {
            Slot::Other
        } else {
            Slot::Ok
        },
        start.elapsed(),
    );
    result
}

pub(crate) fn snapshot() -> Report {
    Report {
        spawn: SPAWN.row(false),
        files_only: FILES_ONLY.row(false),
        rc_stat: STAT.row(true),
        rc_read: READ.row(true),
        rc_list: LIST.row(true),
        rc_upload: UPLOAD.row(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_row_remains_unclassified_and_new_counts_conserve_calls() {
        let old: Row =
            serde_json::from_str(r#"{"calls":324,"errors":278,"fallback":0,"upper_ms":30000}"#)
                .unwrap();
        assert_eq!(old.outcomes, None);
        let meter = Meter::EMPTY;
        meter.record(Slot::Ok, Duration::from_millis(4));
        meter.record(Slot::Fallback, Duration::ZERO);
        for e in [
            StorageError::not_found("test"),
            StorageError::AlreadyExists {
                path: String::new(),
            },
            StorageError::Cancelled {
                detail: String::new(),
            },
            StorageError::Authentication {
                detail: String::new(),
            },
            StorageError::RateLimited {
                retry_after: None,
                detail: String::new(),
            },
            StorageError::Timeout {
                detail: String::new(),
            },
            StorageError::TransientIo {
                detail: String::new(),
            },
            StorageError::UnknownOutcome {
                diagnostic: None,
                detail: String::new(),
            },
            StorageError::Other {
                detail: String::new(),
            },
        ] {
            meter.record(classify(&e), Duration::from_millis(10_001));
        }
        let r = meter.row(true);
        assert_eq!(
            (r.calls, r.errors, r.fallback, r.upper_ms),
            (11, 9, 1, Some(15_000))
        );
        let o = r.outcomes.unwrap();
        assert_eq!(
            [
                o.ok,
                o.missing,
                o.existing,
                o.cancelled,
                o.denied,
                o.limited,
                o.timeout,
                o.transient,
                o.unknown,
                o.other
            ],
            [1; 10]
        );
        assert!(meter.row(false).outcomes.is_none());
        #[derive(Deserialize)]
        struct Legacy {
            calls: u64,
            errors: u64,
            fallback: u64,
            upper_ms: Option<u64>,
        }
        let legacy: Legacy = serde_json::from_value(serde_json::to_value(r).unwrap()).unwrap();
        assert_eq!(
            (
                legacy.calls,
                legacy.errors,
                legacy.fallback,
                legacy.upper_ms
            ),
            (11, 9, 1, Some(15_000))
        );
    }
}
