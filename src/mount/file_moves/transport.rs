//! Durable move witness publication and strict reads. This stream is separate
//! from v6 checkpoints and is never used to synthesize drive events.
use super::{Batch, Edge, Events, LIMIT};
use crate::mount::shared_transport::SharedTransport;
use crate::mount::virtual_drive::VirtualDrive;
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};

fn stores(rclone: &str, roots: &[String], native: bool) -> Result<Vec<SharedTransport>> {
    ensure!(!roots.is_empty(), "no movement replicas");
    roots.iter().map(|root| {
        SharedTransport::new(rclone, root).map(|s| s.with_native_crypt(native).in_dir("file-moves-v1"))
    }).collect()
}

/// The caller holds the ordinary metadata publication gate. Only the captured
/// wave is eligible; concurrent renames remain queued in the latest namespace.
pub(in crate::mount) fn publish(drive: &VirtualDrive, ids: &[String]) -> Result<()> {
    if ids.is_empty() { return Ok(()) }
    let remotes = stores(&drive.rclone, &drive.pool_sync_roots, drive.policy.native_crypt)?;
    let (outbox, events, published) = {
        let state = drive.state.lock().map_err(|_| anyhow::anyhow!("workspace busy"))?;
        (state.move_outbox.clone(), state.events.clone(), state.published.clone())
    };
    for id in ids {
        let Some(batch) = outbox.get(id) else { continue };
        let (actual, bytes) = batch.encode()?;
        ensure!(&actual == id, "invalid pending move witness");
        batch.validate_against(&events)?;
        for edge in &batch.edges {
            ensure!([&edge.source, &edge.arrival, &edge.departure].iter().all(|key| published.contains(*key)),
                "file history publication incomplete");
        }
        for remote in &remotes {
            crate::mount::adoption_fence::check_publish(drive)?;
            // SharedTransport verifies an existing immutable object before
            // deciding whether the exact same bytes still need publishing.
            remote.publish(id, &bytes).context("move witness publication unconfirmed")?;
        }
    }
    let mut state = drive.state.lock().map_err(|_| anyhow::anyhow!("workspace busy"))?;
    let mut next = state.clone();
    for id in ids {
        if outbox.get(id).is_some_and(|known| next.move_outbox.get(id) == Some(known)) {
            next.move_outbox.remove(id);
        }
    }
    next.save(&drive.root)?;
    *state = next;
    Ok(())
}

/// Unavailable, oversize or partial history is not an empty set. Only a
/// matching, canonical record confirmed at every configured root is evidence.
pub(crate) fn read(rclone: &str, roots: &[String], native: bool, events: &Events) -> Result<Vec<Edge>> {
    let stores = stores(rclone, roots, native)?;
    let mut expected = None;
    for store in &stores {
        let (mut count, mut bytes) = (0, 0);
        let mut listed = BTreeMap::new();
        for (id, size) in store.entries(&BTreeSet::new(), Some((&mut count, &mut bytes)))? {
            ensure!((1..=LIMIT as u64).contains(&size) && listed.insert(id, size).is_none(), "invalid movement evidence");
        }
        ensure!(expected.as_ref().is_none_or(|prior| prior == &listed), "partial movement evidence");
        expected = Some(listed);
    }
    let mut result = Vec::new();
    for (id, size) in expected.context("missing movement listing")? {
        let bytes = stores[0].read_verified(&id, size)?;
        for store in &stores[1..] {
            ensure!(store.read_verified(&id, size)? == bytes, "movement replicas disagree");
        }
        let batch: Batch = serde_json::from_slice(&bytes)?;
        let (actual, encoded) = batch.encode()?;
        ensure!(actual == id && encoded == bytes, "noncanonical movement evidence");
        batch.validate_against(events)?;
        result.extend(batch.edges);
    }
    Ok(result)
}
