//! Publication barriers are local to one metadata family and its ready set.
//! They do not make a move atomic across dependencies, replicas or families.
use super::*;

/// Select only arrivals if any are ready. Recompute after saving this wave:
/// an arrival can unlock another arrival, or require a removal as its parent.
fn ready_wave<T: Clone>(
    remaining: &BTreeMap<String, T>,
    ready: impl Fn(&T) -> bool,
    arrival: impl Fn(&T) -> bool,
) -> Vec<(String, T)> {
    let arrivals = remaining.values().any(|item| arrival(item) && ready(item));
    remaining
        .iter()
        .filter(|(_, item)| arrival(item) == arrivals && ready(item))
        .map(|(id, item)| (id.clone(), item.clone()))
        .collect()
}

pub(super) fn event_wave(remaining: &Events, published: &BTreeSet<String>) -> Vec<(String, Event)> {
    ready_wave(
        remaining,
        |event| event.parents.iter().all(|p| published.contains(p)),
        |event| event.content.is_some(),
    )
}

pub(super) fn folder_wave(
    remaining: &Records,
    published: &BTreeSet<String>,
    known: &Records,
) -> Vec<(String, FolderRecord)> {
    ready_wave(
        remaining,
        |record| {
            record
                .parents
                .iter()
                .all(|p| published.contains(p) || !known.contains_key(p))
        },
        |record| record.present,
    )
}

// Bound checkpoint latency, encoded records and native binding lifetime
// separately from physical concurrency. Never create a thread per root.
const RECORDS_PER_SAVE: usize = 8;

pub(super) fn publish_folder_wave<T: EventStore + Sync, Batch: AsRef<[T]>>(
    wave: &[(String, FolderRecord)],
    bind: impl Fn() -> Batch,
    meter: Option<&Meter>,
    mut check: impl FnMut() -> Result<()>,
    mut save: impl FnMut(Vec<String>) -> Result<()>,
) -> Result<()> {
    for chunk in wave.chunks(RECORDS_PER_SAVE) {
        let batch = bind();
        let stores = batch.as_ref();
        if stores.is_empty() {
            bail!("invalid folder publication");
        }
        let mut bodies = Vec::with_capacity(chunk.len());
        for (id, record) in chunk {
            if record.id()? != *id {
                bail!("invalid folder publication");
            }
            record.validate()?;
            bodies.push(serde_json::to_vec(record)?);
        }

        // A row counts only successful, distinct roots. After a failed root,
        // finish independent siblings in this chunk, but never retry the row.
        let mut verified = vec![0; chunk.len()];
        let mut failed = vec![false; chunk.len()];
        let mut first = None;
        let mut work = (0..chunk.len()).flat_map(|row| (0..stores.len()).map(move |i| (row, i)));
        loop {
            let stripe: Vec<_> = work
                .by_ref()
                .filter(|(row, _)| !failed[*row])
                .take(FOLDER_REPLICAS_IN_FLIGHT)
                .collect();
            if stripe.is_empty() {
                break;
            }
            // Even a single record can span several slow groups of roots.
            if let Err(error) = check() {
                first.get_or_insert(error);
                break;
            }
            let mut spawn_error = None;
            std::thread::scope(|scope| {
                let mut jobs = Vec::with_capacity(stripe.len());
                for (row, index) in stripe {
                    let id = &chunk[row].0;
                    let bytes = &bodies[row];
                    let store = &stores[index];
                    match std::thread::Builder::new().spawn_scoped(scope, move || {
                        let publish = || store.publish(id, bytes);
                        match meter {
                            Some(m) => m.time_replica(true, index, publish),
                            None => publish(),
                        }
                    }) {
                        Ok(job) => jobs.push((row, job)),
                        Err(error) => {
                            spawn_error = Some(error);
                            break;
                        }
                    }
                }
                // Join in record/root order, not completion order. A panic or
                // failed spawn cannot turn a short row into a receipt.
                for (row, job) in jobs {
                    match job
                        .join()
                        .unwrap_or_else(|_| Err(anyhow!("folder publication worker panicked")))
                    {
                        Ok(()) => verified[row] += 1,
                        Err(error) => {
                            failed[row] = true;
                            first.get_or_insert(error);
                        }
                    }
                }
            });
            if let Some(error) = spawn_error {
                first.get_or_insert(error.into());
                break;
            }
        }
        let receipts: Vec<_> = chunk
            .iter()
            .zip(verified)
            .filter(|(_, count)| *count == stores.len())
            .map(|((id, _), _)| id.clone())
            .collect();
        if !receipts.is_empty() {
            save(receipts)?;
        }
        if let Some(error) = first {
            return Err(error);
        }
    }
    Ok(())
}
