//! Exact, encrypted sidecar witnesses for metadata renames. A witness is an
//! explicit edge between three ordinary events, not a match by name or hash.
//! Legacy readers still see precisely the usual file and folder events.
mod transport;
pub(crate) use transport::read;
pub(super) use transport::publish;

use super::namespace::Namespace;
use super::shared_model::Event;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Bound retries and validation memory even for a large tree. No payloads.
const CHUNK: usize = 1024;
const LIMIT: usize = 256 * 1024;

/// Content IDs, never user paths. Neither target nor source is a link object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Edge {
    pub(crate) source: String,
    pub(crate) departure: String,
    pub(crate) arrival: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Batch {
    pub(crate) version: u8,
    pub(crate) edges: Vec<Edge>,
}

type Events = BTreeMap<String, Event>;

impl Edge {
    /// Only a clean move to an unoccupied path has these semantics. A rename
    /// over live content must never be mistaken for this kind of operation.
    fn verified(&self, events: &Events) -> Result<bool> {
        let s = events.get(&self.source).context("missing moved original")?;
        let d = events.get(&self.departure).context("missing departure")?;
        let a = events.get(&self.arrival).context("missing arrival")?;
        if s.content.is_none() || a.content.is_none() || d.content.is_some()
            || d.path != s.path || a.path == s.path || d.parents.as_slice() != [self.source.as_str()]
            || d.worker != a.worker || d.device != a.device || d.moved.is_some() || a.moved.is_some()
            || a.parents.iter().any(|id| events.get(id).is_none_or(|e| e.content.is_some() || e.path != a.path)) {
            return Ok(false);
        }
        Ok(serde_json::to_vec(&s.content)? == serde_json::to_vec(&a.content)?)
    }
}

impl Batch {
    fn encode(&self) -> Result<(String, Vec<u8>)> {
        ensure!(self.version == 1 && (1..=CHUNK).contains(&self.edges.len()), "invalid move witness batch");
        let mut arrivals = BTreeSet::new();
        let mut departures = BTreeSet::new();
        for e in &self.edges {
            ensure!(arrivals.insert(&e.arrival) && departures.insert(&e.departure), "duplicate move endpoint");
            for id in [&e.source, &e.departure, &e.arrival] {
                ensure!(id.len() == 64 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "invalid move event id");
            }
        }
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= LIMIT, "move witness too large");
        Ok((blake3::hash(&bytes).to_hex().to_string(), bytes))
    }

    fn validate_against(&self, events: &Events) -> Result<()> {
        for row in &self.edges {
            ensure!(row.verified(events)?, "mismatched move witness");
        }
        Ok(())
    }
}

/// Called only on the private candidate before its single durable save.
/// Skip ineligible legacy operations, never fabricate an edge for them.
pub(crate) fn record(state: &mut Namespace, edges: Vec<Edge>) -> Result<()> {
    if state.version != 6 || edges.is_empty() { return Ok(()) }
    let mut selected = Vec::new();
    for edge in edges {
        if edge.verified(&state.events)? { selected.push(edge); }
    }
    for chunk in selected.chunks(CHUNK) {
        let batch = Batch { version: 1, edges: chunk.to_vec() };
        let (id, _) = batch.encode()?;
        state.move_outbox.insert(id, batch);
    }
    Ok(())
}
