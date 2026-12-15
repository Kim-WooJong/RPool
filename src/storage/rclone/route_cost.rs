//! Local measurements of *different* boundaries, not an attribution model.
//! No path, CLI argument, provider text or account key is retained. Recording
//! does not allocate, block a read or change an error/fallback decision.
use super::daemon::Failure;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

const LIMITS_MS: [u64; 12] = [1, 2, 5, 10, 25, 50, 100, 250, 500, 1000, 5000, 30000];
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
    pub errors: u64,
    pub fallback: u64,
    pub upper_ms: Option<u64>,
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

struct Meter([[AtomicU64; N]; 3]);
impl Meter {
    const EMPTY: Self = Self([const { [const { AtomicU64::new(0) }; N] }; 3]);
    fn record(&self, kind: usize, elapsed: Duration) {
        let at = LIMITS_MS.partition_point(|&ms| elapsed > Duration::from_millis(ms));
        self.0[kind][at].fetch_add(1, Relaxed);
    }
    fn row(&self) -> Row {
        let values = self
            .0
            .each_ref()
            .map(|bins| bins.each_ref().map(|v| v.load(Relaxed)));
        let [ok, errors, fallback] = values.each_ref().map(|bins| bins.iter().sum::<u64>());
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
        Ok(_) => 0,
        Err(Failure::Definite(_)) => 1,
        Err(Failure::Fallback) => 2,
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
    counter.record(usize::from(result.is_err()), start.elapsed());
    result
}

pub(crate) fn snapshot() -> Report {
    Report {
        spawn: SPAWN.row(),
        files_only: FILES_ONLY.row(),
        rc_stat: STAT.row(),
        rc_read: READ.row(),
        rc_list: LIST.row(),
        rc_upload: UPLOAD.row(),
    }
}
