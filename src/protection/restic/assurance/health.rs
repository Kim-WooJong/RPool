//! Keep remote verification and actual plaintext drills independent. No catch-all
//! "healthy" bit: these observations may describe three different snapshots.
use super::{
    report::{object_id, Snapshot},
    Entry, Kind, Problem,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Facts {
    pub(super) status: Value,
    pub(super) protected: BTreeSet<String>,
    /// IDs tied for the most recent successful drill, not the newest backup.
    pub(super) last_drills: BTreeSet<String>,
}

/// Never break a time tie by pretending that a unique newest snapshot exists.
#[derive(Default)]
struct Latest {
    at: Option<u64>,
    matches_newest: bool,
}
impl Latest {
    fn observe(&mut self, at: u64, latest: bool) {
        match self.at {
            Some(prev) if at < prev => (),
            Some(prev) if at == prev => self.matches_newest &= latest,
            _ => {
                self.at = Some(at);
                self.matches_newest = latest;
            }
        }
    }
}

impl Facts {
    pub(super) fn from_inventory(
        entries: &[Snapshot],
        evidence: &[Entry],
        now: u64,
    ) -> Result<Self, Problem> {
        if now == 0 {
            return Err(Problem::Changed);
        }
        let mut index = BTreeMap::new();
        let mut newest = None;
        let mut latest_id = None;
        for item in entries {
            let instant =
                chrono::DateTime::parse_from_rfc3339(&item.time).map_err(|_| Problem::Output)?;
            let seconds = u64::try_from(instant.timestamp()).map_err(|_| Problem::Output)?;
            if seconds == 0
                || seconds > now
                || !object_id(&item.id)
                || index.insert(item.id.as_str(), seconds).is_some()
            {
                return Err(Problem::Changed);
            }
            match newest {
                Some(t) if instant < t => (),
                Some(t) if instant == t => latest_id = None,
                _ => {
                    newest = Some(instant);
                    latest_id = Some(item.id.as_str());
                }
            }
        }
        let mut remote = Latest::default();
        let mut drill = Latest::default();
        let mut protected = BTreeSet::new();
        for entry in evidence {
            let created = index.get(entry.snapshot.as_str()).ok_or(Problem::Changed)?;
            if entry.at < *created || entry.at > now {
                return Err(Problem::Changed);
            }
            // Invariant the human-facing status relies on: a record is never dated
            // before its snapshot (checked above), so a latest record older than the
            // newest snapshot proves that no earlier record of its kind covers it.
            // The flags describe only the latest record of each kind: an earlier
            // record of the newest snapshot is not reported.
            let exact = latest_id == Some(entry.snapshot.as_str());
            match &entry.kind {
                Kind::Rehearsed => {
                    drill.observe(entry.at, exact);
                    protected.insert(entry.snapshot.clone());
                }
                Kind::Remote { .. } => remote.observe(entry.at, exact),
            }
        }
        let status = json!({
            "schema":"rpool.restic.assurance.v1", "checked_at":now,"snapshots":entries.len(),
            "newest_local_snapshot_at":newest.map(|t|t.timestamp()),
            "last_remote_verified_at":remote.at,"last_rehearsed_at":drill.at,
            "remote_matches_newest":remote.matches_newest,"rehearsal_matches_newest":drill.matches_newest,
        });
        let last_drills = evidence
            .iter()
            .filter(|e| Some(e.at) == drill.at && matches!(&e.kind, Kind::Rehearsed))
            .map(|e| e.snapshot.clone())
            .collect();
        Ok(Self {
            status,
            protected,
            last_drills,
        })
    }
}

fn key(e: &Entry) -> (&str, u64, Option<&str>) {
    (
        &e.snapshot,
        e.at,
        match &e.kind {
            Kind::Rehearsed => None,
            Kind::Remote { archive } => Some(archive.as_str()),
        },
    )
}

pub(super) fn same(a: &[Entry], b: &[Entry]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    // Book::read returns chain order. Changed chronology is not equivalent.
    a.iter().map(key).eq(b.iter().map(key))
}

pub(super) fn includes(set: &[Entry], e: &Entry) -> bool {
    set.iter().any(|other| key(other) == key(e))
}
