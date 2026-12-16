//! Bounded latency observations of the registered drive. No data-path locks,
//! allocations, identifiers in output, I/O, or changes to transport scheduling.
use super::reception::Tracker;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

const BOUNDS_MS: [u64; 13] = [1, 5, 10, 25, 50, 100, 250, 500, 1000, 2500, 5000, 15000, 60000];
const BUCKETS: usize = BOUNDS_MS.len() + 1;
const REPLICAS: usize = 16;
const FIRST_SLOTS: usize = 8192;
const FIRST_PROBES: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    VfsReadPin,
    PackGather,
    PackStage,
    PackUpload,
    IncrementalUpload,
    FullUpload,
    LocalCommit,
    PublishPass,
    Pull,
    FirstCloudRead,
    LocalSeal,
    FileReplica,
    FolderReplica,
}

const KINDS: [Kind; 11] = [
    Kind::VfsReadPin, Kind::PackGather, Kind::PackStage, Kind::PackUpload,
    Kind::IncrementalUpload, Kind::FullUpload, Kind::LocalCommit, Kind::PublishPass,
    Kind::Pull, Kind::FirstCloudRead, Kind::LocalSeal,
];
pub(crate) const MAX_ROWS: usize = KINDS.len() + 2 * (REPLICAS + 1);

impl Kind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::VfsReadPin => "Drive read pin",
            Self::PackGather => "Pack gathering",
            Self::PackStage => "Pack staging",
            Self::PackUpload => "Pack archive upload",
            Self::IncrementalUpload => "Incremental upload path",
            Self::FullUpload => "Full archive upload",
            Self::LocalCommit => "Local upload commit",
            Self::PublishPass => "Metadata publication pass",
            Self::Pull => "Metadata pull",
            Self::FirstCloudRead => "First cloud-revision read (cache possible)",
            Self::LocalSeal => "Local write acknowledgement",
            Self::FileReplica => "File metadata replica",
            Self::FolderReplica => "Folder metadata replica",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Row {
    pub kind: Kind,
    /// One-based pool-sync transport ordinal, not traffic-table row.
    /// For replica kinds, None means >16.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replica: Option<u8>,
    pub completed: u64,
    pub failed: u64,
    pub partial: u64,
    /// Upper bound on the bucket containing p95. None means >60,000 ms.
    pub p95_upper_ms: Option<u64>,
}

impl Row {
    pub(crate) fn p95_text(&self) -> String {
        self.p95_upper_ms
            .map_or_else(|| format!(">{} ms", BOUNDS_MS[BOUNDS_MS.len() - 1]), |v| format!("≤{v} ms"))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    #[serde(deserialize_with = "bounded_rows")]
    pub rows: Vec<Row>,
    /// Read calls not admitted to the first-read table, not unique revisions.
    pub first_read_untracked: u64,
    /// Process-level calls, separate from the drive phase totals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routes: Option<crate::storage::rclone::route_cost::Report>,
}

fn bounded_rows<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Vec<Row>, D::Error> {
    struct Rows;
    impl<'de> serde::de::Visitor<'de> for Rows {
        type Value = Vec<Row>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "at most {MAX_ROWS} phase rows")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<Row>, A::Error> {
            let mut rows = Vec::new();
            while let Some(row) = seq.next_element()? {
                if rows.len() == MAX_ROWS {
                    return Err(serde::de::Error::invalid_length(MAX_ROWS + 1, &self));
                }
                rows.push(row);
            }
            Ok(rows)
        }
    }
    de.deserialize_seq(Rows)
}

pub(crate) fn cli_text(snapshot: Option<&Snapshot>) -> String {
    use std::fmt::Write as _;
    let Some(snapshot) = snapshot else {
        return "  phase timings unavailable\n".into();
    };
    let mut out = String::from("  phase timings since monitor start (not end-to-end):\n");
    for row in &snapshot.rows {
        let label = row.kind.label();
        let suffix = match (row.replica, row.kind) {
            (Some(n), _) => format!(" #{n}"),
            (None, Kind::FileReplica | Kind::FolderReplica) => " #17+".into(),
            _ => String::new(),
        };
        let _ = writeln!(out, "    {label}{suffix}: {} finished ({} failed, {} partial), p95 {}",
            row.completed, row.failed, row.partial, row.p95_text());
    }
    if snapshot.rows.is_empty() {
        out.push_str("    no completed observations\n");
    }
    if let Some(r) = &snapshot.routes {
        out.push_str("  adapter calls: overlapping timings, not exclusive overhead\n");
        for (name, row) in [("CLI spawn",r.spawn), ("CLI files-only",r.files_only),
            ("rcd stat",r.rc_stat), ("rcd read",r.rc_read), ("rcd list",r.rc_list), ("rcd upload",r.rc_upload)] {
            if row.calls > 0 {
                if let Some(o) = row.outcomes {
                    let _ = writeln!(out, "    {name}: {} calls, {} OK, {} not found, {} existing, {} cancelled, {} denied, {} limited, {} timeout, {} I/O, {} uncertain, {} other, {} fallback, p95 {}", row.calls, o.ok, o.missing, o.existing, o.cancelled, o.denied, o.limited, o.timeout, o.transient, o.unknown, o.other, row.fallback, row.p95());
                } else {
                    let note = if name.starts_with("rcd") && row.errors > 0 { " (legacy: includes not found and cancelled)" } else { "" };
                    let _ = writeln!(out,"    {name}: {} calls, {} errors{note}, {} fallback, p95 {}",row.calls,row.errors,row.fallback,row.p95());
                }
            }
        }
    }
    if snapshot.first_read_untracked != 0 {
        let _ = writeln!(out, "    first-read tracking skipped {} read calls (bounded table)", snapshot.first_read_untracked);
    }
    out
}

#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    Ok,
    Failed,
    Partial,
}

struct Histogram([[AtomicU64; BUCKETS]; 3]);
impl Histogram {
    const EMPTY: Self = Self([const { [const { AtomicU64::new(0) }; BUCKETS] }; 3]);

    fn note(&self, elapsed: Duration, outcome: Outcome) {
        let slot = BOUNDS_MS.partition_point(|&ms| elapsed > Duration::from_millis(ms));
        self.0[outcome as usize][slot].fetch_add(1, Relaxed);
    }

    fn row(&self, kind: Kind, replica: Option<u8>) -> Option<Row> {
        let counts = self.0.each_ref().map(|bins| bins.each_ref().map(|n| n.load(Relaxed)));
        let [ok, failed, partial] = counts.each_ref().map(|bins| bins.iter().sum::<u64>());
        let completed = ok + failed + partial;
        if completed == 0 {
            return None;
        }
        let rank = completed - completed / 20;
        let mut seen = 0;
        let p95_upper_ms = BOUNDS_MS.iter().enumerate().find_map(|(i, &ms)| {
            seen += counts[0][i] + counts[1][i] + counts[2][i];
            (seen >= rank).then_some(ms)
        });
        Some(Row { kind, replica, completed, failed, partial, p95_upper_ms })
    }
}

pub(crate) struct Meter {
    phases: [Histogram; KINDS.len()],
    file: [Histogram; REPLICAS + 1],
    folder: [Histogram; REPLICAS + 1],
    first: [AtomicU64; FIRST_SLOTS],
    untracked: AtomicU64,
}

static METER: Meter = Meter {
    phases: [const { Histogram::EMPTY }; KINDS.len()],
    file: [const { Histogram::EMPTY }; REPLICAS + 1],
    folder: [const { Histogram::EMPTY }; REPLICAS + 1],
    first: [const { AtomicU64::new(0) }; FIRST_SLOTS],
    untracked: AtomicU64::new(0),
};
// One mounted drive per process. Same-drive native→DAV fallback keeps samples.
// A Weak prevents address reuse even after the first drive has been dropped.
static OWNER: OnceLock<Weak<Tracker>> = OnceLock::new();

pub(super) fn bind(tracker: &Arc<Tracker>) {
    OWNER.get_or_init(|| Arc::downgrade(tracker));
    crate::storage::rclone::route_cost::enable();
}

pub(crate) fn meter(tracker: &Arc<Tracker>) -> Option<&'static Meter> {
    OWNER.get().filter(|owner| owner.as_ptr() == Arc::as_ptr(tracker)).map(|_| &METER)
}

impl Meter {
    pub(crate) fn note(&self, kind: Kind, elapsed: Duration, outcome: Outcome) {
        if let Some(histogram) = self.phases.get(kind as usize) {
            histogram.note(elapsed, outcome);
        }
    }

    pub(crate) fn time_replica<T, E>(
        &self, folder: bool, index: usize, run: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let start = Instant::now();
        let result = run();
        let rows = if folder { &self.folder } else { &self.file };
        rows[index.min(REPLICAS)].note(start.elapsed(), outcome(&result));
        result
    }

    /// Admit at most one attempt per fingerprint. No eviction or repeat after
    /// failure. Concurrent first callers compete before touching the cache.
    pub(crate) fn claim_first_read(&self, id: &str) -> bool {
        let Some(key) = id.get(..16).and_then(|hex| u64::from_str_radix(hex, 16).ok()) else {
            self.untracked.fetch_add(1, Relaxed);
            return false;
        };
        let key = key.max(1);
        let start = (key >> 32) as usize;
        for n in 0..FIRST_PROBES {
            let slot = &self.first[(start + n) & (FIRST_SLOTS - 1)];
            let mut found = slot.load(Relaxed);
            if found == 0 {
                match slot.compare_exchange(0, key, Relaxed, Relaxed) {
                    Ok(_) => return true,
                    Err(v) => found = v,
                }
            }
            if found == key {
                return false;
            }
        }
        self.untracked.fetch_add(1, Relaxed);
        false
    }

    pub(super) fn snapshot(&self) -> Snapshot {
        let mut rows: Vec<_> = KINDS.into_iter().zip(&self.phases)
            .filter_map(|(kind, h)| h.row(kind, None)).collect();
        for (kind, replicas) in [(Kind::FileReplica, &self.file), (Kind::FolderReplica, &self.folder)] {
            rows.extend(replicas.iter().enumerate().filter_map(|(i, h)| {
                h.row(kind, (i < REPLICAS).then_some((i + 1) as u8))
            }));
        }
        Snapshot { rows, first_read_untracked: self.untracked.load(Relaxed), routes: Some(crate::storage::rclone::route_cost::snapshot()) }
    }
}

pub(crate) fn outcome<T, E>(result: &Result<T, E>) -> Outcome {
    if result.is_ok() { Outcome::Ok } else { Outcome::Failed }
}

/// Starts/ends a span only for the registered drive. No sample for unwinding.
pub(crate) fn time<T, E>(
    owner: &Arc<Tracker>, kind: Kind, run: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let Some(meter) = meter(owner) else { return run() };
    let start = Instant::now();
    let result = run();
    meter.note(kind, start.elapsed(), outcome(&result));
    result
}
