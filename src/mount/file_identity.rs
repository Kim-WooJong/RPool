//! Logical file identity, independent of display names and placement. The caller
//! must still check publication and local eligibility of the returned revision.
use super::{file_moves::Edge, move_lineage, shared_model::Event};
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Head {
    pub(crate) file_id: String,
    pub(crate) revision: String,
}

#[derive(Default)]
struct Moves<'a> {
    arrivals: BTreeMap<&'a str, (&'a str, &'a str)>, // arrival -> (source, departure)
    departures: BTreeMap<&'a str, &'a str>,         // departure -> arrival
    blocked: BTreeSet<&'a str>,
}

impl<'a> Moves<'a> {
    // Legacy triples have already passed the move evidence validator. A
    // departure cannot authorize two arrivals, or vice versa, even when the
    // bytes match. Exact duplicate evidence is harmless.
    fn bind(&mut self, source: &'a str, departure: &'a str, arrival: &'a str) {
        if let Some(previous) = self.arrivals.insert(arrival, (source, departure)) {
            if previous != (source, departure) {
                self.blocked.extend([previous.0, source, arrival]);
            }
        }
        if let Some(previous) = self.departures.insert(departure, arrival) {
            if previous != arrival {
                self.blocked.extend([previous, source, arrival]);
            }
        }
    }
}

#[derive(Default)]
struct Node<'a> {
    waiting: usize,
    children: Vec<&'a str>,
}

/// All content anchors of a sound lineage lead to the same live tip. In
/// particular a fork cannot be resolved by picking a convenient branch, even
/// when the other branch has left the original path. O((V + E) log V) work,
/// O(V + E) space; no per-anchor walks or sets of transitive ancestors.
pub(crate) fn resolve_all(
    events: &BTreeMap<String, Event>,
    edges: &[Edge],
) -> Result<BTreeMap<String, Head>> {
    let effective = move_lineage::effective(events)?;
    let visible = effective.as_ref();
    let mut moves = Moves::default();
    if visible.len() != events.len() {
        for (id, event) in events {
            if visible.contains_key(id) {
                continue;
            }
            // A held group (or a merge depending on it) must not make any
            // of its visible inputs look settled. Never match by path.
            moves.blocked.extend(event.parents.iter().map(String::as_str));
            if let Some(tag) = &event.moved {
                moves.blocked.insert(&tag.source);
            }
        }
    }
    for pair in move_lineage::complete(visible)? {
        ensure!(
            visible[pair.arrival].path == pair.tag.to,
            "inconsistent file move destination"
        );
        moves.bind(&pair.tag.source, pair.departure, pair.arrival);
    }
    for edge in edges {
        let ids = [&edge.source, &edge.departure, &edge.arrival];
        ensure!(
            ids.iter().all(|id| events.contains_key(*id)),
            "missing file move evidence"
        );
        if ids.iter().all(|id| visible.contains_key(*id)) {
            moves.bind(&edge.source, &edge.departure, &edge.arrival);
        } else {
            // A legacy half can be visible while the other depends on a held
            // v4 operation. It is neither a clean creation nor a proven move.
            moves.blocked.insert(&edge.source);
            moves.blocked.insert(&edge.arrival);
        }
    }
    resolve_effective(visible, moves)
}

fn resolve_effective<'a>(
    events: &'a BTreeMap<String, Event>,
    mut moves: Moves<'a>,
) -> Result<BTreeMap<String, Head>> {
    let mut graph: BTreeMap<&str, Node<'_>> = events
        .keys()
        .map(|id| (id.as_str(), Node::default()))
        .collect();
    let mut ready = Vec::new();
    for (id, event) in events {
        let mut waiting = event.parents.len();
        for parent in &event.parents {
            let prior = events.get(parent).context("missing file identity parent")?;
            ensure!(prior.path == event.path, "cross-path file identity parent");
            graph.get_mut(parent.as_str()).unwrap().children.push(id);
        }
        if let Some(&(source, departure)) = moves.arrivals.get(id.as_str()) {
            let old = &events[source];
            let gone = &events[departure];
            ensure!(
                old.content.is_some()
                    && event.content.is_some()
                    && old.path != event.path
                    && gone.content.is_none()
                    && gone.path == old.path
                    && gone.parents.as_slice() == [source],
                "inconsistent file move roles"
            );
            graph.get_mut(source).unwrap().children.push(id);
            waiting += 1;
        }
        graph.get_mut(id.as_str()).unwrap().waiting = waiting;
        if waiting == 0 {
            ready.push(id.as_str());
        }
    }

    let mut origins = BTreeMap::<&str, &str>::new();
    let mut tips = BTreeMap::<&str, &str>::new();
    while let Some(id) = ready.pop() {
        let event = &events[id];
        let children = graph.remove(id).unwrap().children;
        let mut parents = event
            .parents
            .iter()
            .map(String::as_str)
            .filter(|p| events[*p].content.is_some());
        if event.content.is_some() {
            let first = parents.next();
            let origin = if let Some(&(source, _)) = moves.arrivals.get(id) {
                // A move must enter an empty slot, never overwrite another
                // lineage. Its destination tombstones are ordering only.
                if let Some(parent) = first {
                    moves.blocked.insert(parent);
                    moves.blocked.insert(id);
                }
                origins[source]
            } else if let Some(parent) = first {
                if event.parents.iter().any(|p| events[p].content.is_none()) {
                    moves.blocked.insert(id); // mixed delete/edit ancestry
                }
                origins[parent]
            } else {
                id // creation, including recreation after only tombstones
            };
            for parent in parents {
                if origins[parent] != origin {
                    // Keep one representative for propagation, but disqualify
                    // every participating identity, including sibling tips.
                    moves.blocked.extend([parent, id]);
                }
            }
            origins.insert(id, origin);
            if children.is_empty() && tips.insert(origin, id).is_some() {
                moves.blocked.insert(origin);
            }
        } else if !moves.departures.contains_key(id) {
            // A real deletion ends continuity. Never redirect a deleted
            // anchor to a surviving sibling or to a later recreation.
            moves.blocked.extend(parents);
        }
        for child in children {
            let node = graph.get_mut(child).unwrap();
            node.waiting -= 1;
            if node.waiting == 0 {
                ready.push(child);
            }
        }
    }
    ensure!(graph.is_empty(), "file identity ancestry cycle");
    for id in moves.blocked {
        if let Some(&origin) = origins.get(id) {
            tips.remove(origin);
        }
    }
    let mut result = BTreeMap::new();
    for (anchor, origin) in origins {
        if let Some(&revision) = tips.get(origin) {
            result.insert(
                anchor.to_owned(),
                Head {
                    file_id: origin.to_owned(),
                    revision: revision.to_owned(),
                },
            );
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
