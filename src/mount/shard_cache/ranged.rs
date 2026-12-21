//! Interactive seeks only. Chunks are NOT BLAKE3 proofs and never enter the
//! verified disk cache. Keep them separate even for two different remote
//! objects claiming the same content. A full flight invalidates late loads.
use super::flight::Flight;
use super::prefetch::Ticket;
use crate::prelude::*;
use crate::storage::reader::{check_read_context, StorageReader};
use std::collections::{HashMap, VecDeque};
use std::sync::Condvar;
use std::time::Duration;

pub(super) const CHUNK: u64 = 4 << 20;
pub(super) const NEAR: u64 = 1 << 20;
const CHUNKS_KEPT: usize = 24;
const MAX_LOADING: usize = 8;
const MAX_AHEAD: usize = 2;

/// Only chunks strictly beyond the last demanded chunk can be prefetched.
pub(super) fn ahead_width(size: u64, end: u64, requested: usize) -> usize {
    let remaining = size.div_ceil(CHUNK).saturating_sub(end.div_ceil(CHUNK));
    remaining.min(requested.min(MAX_AHEAD) as u64) as usize
}

type Key = (String, blake3::Hash, u64);

/// The disk name only identifies verified content. A v1 root in particular
/// does not bind the object address. Frame variable-length fields separately.
pub(super) fn source_id(m: &Manifest, s: &Shard) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    for field in [&m.archive_id, &m.content_root_blake3, &s.object] {
        hash.update(&(field.len() as u64).to_le_bytes());
        hash.update(field.as_bytes());
    }
    hash.finalize()
}

/// Distinguish a prefix handoff from a range failure requiring verification.
pub(super) enum RangeRead<T = ()> {
    /// Complete chunk or fully populated caller slice.
    Ready(T),
    /// No range failure: the full stream is close enough to serve a prefix.
    Near,
    /// Invalidated or failed: never serve a partial slice.
    Fallback,
}

/// Snapshot the attempted width with the hit to avoid relocking the window
/// for every small read. Admission rechecks both identity and width.
struct Hit {
    bytes: Arc<Vec<u8>>,
    attempted: usize,
}

enum Slot {
    /// Invalidating a loading entry must not release its byte/thread slot
    /// until the owner actually stops. Its result will not be published.
    Loading { discard: bool, joined: bool },
    Ready { bytes: Arc<Vec<u8>>, attempted: usize },
}

#[derive(Default)]
struct State {
    slots: HashMap<Key, Slot>,
    order: VecDeque<Key>,
    loading: usize,
    speculative: usize,
}

#[derive(Default)]
pub(super) struct Windows {
    state: Mutex<State>,
    loaded: Condvar,
}

/// Owns a registration before thread creation. Spawn failure, unwind and
/// every normal return release it and notify the foreground waiters.
struct Load {
    windows: Arc<Windows>,
    key: Key,
    speculative: bool,
    /// Suppress obsolete speculative results unless demand has joined.
    ticket: Option<Ticket>,
    armed: bool,
}

impl Load {
    fn finish(&mut self, bytes: Option<Arc<Vec<u8>>>) -> Option<Arc<Vec<u8>>> {
        let mut st = self.windows.state();
        let valid = match st.slots.remove(&self.key) {
            Some(Slot::Loading { discard: false, joined }) => {
                joined || self.ticket.as_ref().is_none_or(Ticket::current)
            }
            _ => false,
        };
        st.loading -= 1;
        if self.speculative {
            st.speculative -= 1;
        }
        self.armed = false;
        let bytes = bytes.filter(|_| valid);
        if let Some(data) = &bytes {
            st.slots.insert(self.key.clone(), Slot::Ready { bytes: Arc::clone(data), attempted: 0 });
            st.order.push_back(self.key.clone());
            while st.order.len() > CHUNKS_KEPT {
                if let Some(old) = st.order.pop_front() {
                    st.slots.remove(&old);
                }
            }
        }
        drop(st);
        self.windows.loaded.notify_all();
        bytes
    }

    fn run(mut self, reader: &StorageReader, s: &Shard, retries: u32) -> Option<Arc<Vec<u8>>> {
        let start = self.key.2;
        let length = CHUNK.min(s.size.checked_sub(start)?);
        let bytes = reader.read_range(s, start, length, retries).ok()?;
        check_read_context(reader.operation_context()).ok()?;
        self.finish(Some(Arc::new(bytes)))
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        if self.armed {
            self.finish(None);
        }
    }
}

impl Windows {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn register(self: &Arc<Self>, st: &mut State, key: Key, speculative: bool) -> Load {
        st.slots.insert(key.clone(), Slot::Loading { discard: false, joined: false });
        st.loading += 1;
        st.speculative += usize::from(speculative);
        Load { windows: Arc::clone(self), key, speculative, ticket: None, armed: true }
    }

    /// Fill one caller-owned slice, releasing each Arc before obtaining the
    /// next chunk. Unless Ready, the entire slice must be overwritten by
    /// the caller, never appended or returned in its partial state.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read(
        self: &Arc<Self>,
        reader: &Arc<StorageReader>,
        name: &str,
        source: blake3::Hash,
        s: &Shard,
        within: u64,
        out: &mut [u8],
        retries: u32,
        ahead: (usize, &Ticket),
        flight: Option<&Flight>,
    ) -> Result<RangeRead> {
        let (ahead, ticket) = ahead;
        let context = reader.operation_context();
        let end = within.checked_add(out.len() as u64)
            .filter(|end| *end <= s.size).context("range outside shard")?;
        let mut start = within / CHUNK * CHUNK;
        while start < end {
            let key = (name.to_owned(), source, start);
            let Hit { bytes, attempted } = match self.chunk(reader, s, &key, retries, flight, within)? {
                RangeRead::Ready(hit) => hit,
                RangeRead::Near => return Ok(RangeRead::Near),
                RangeRead::Fallback => {
                    check_read_context(context)?;
                    return Ok(RangeRead::Fallback);
                }
            };
            let from = within.max(start);
            let next = start + bytes.len() as u64;
            let to = end.min(next);
            if to <= from {
                return Ok(RangeRead::Fallback);
            }
            out[(from - within) as usize..(to - within) as usize]
                .copy_from_slice(&bytes[(from - start) as usize..(to - start) as usize]);
            if next >= end {
                check_read_context(context)?;
                if flight.is_some_and(|f| !f.try_mark_served()) {
                    return Ok(RangeRead::Fallback);
                }
                // An already warm chunk may bridge a near gap, but must not
                // start more network work when the full stream has caught up.
                let width = ahead_width(s.size, end, ahead);
                if width > attempted && !near(flight, within) {
                    for distance in attempted + 1..=width {
                        self.spawn(reader, s, &key, &bytes, (distance, ticket), flight);
                    }
                }
            }
            start = next;
        }
        Ok(RangeRead::Ready(()))
    }

    /// On publication or rejection, drop ready chunks and revoke late ones.
    pub(super) fn forget(&self, name: &str) {
        let mut st = self.state();
        st.slots.retain(|(n, _, _), slot| {
            if n != name {
                return true;
            }
            if let Slot::Loading { discard, .. } = slot {
                *discard = true;
                return true;
            }
            false
        });
        st.order.retain(|(n, _, _)| n != name);
        drop(st);
        self.loaded.notify_all();
    }

    fn chunk(
        self: &Arc<Self>,
        reader: &StorageReader,
        s: &Shard,
        key: &Key,
        retries: u32,
        flight: Option<&Flight>,
        within: u64,
    ) -> Result<RangeRead<Hit>> {
        let mut st = self.state();
        loop {
            check_read_context(reader.operation_context())?;
            if flight.is_some_and(Flight::closed) {
                return Ok(RangeRead::Fallback);
            }
            let room = st.loading < MAX_LOADING;
            match st.slots.get_mut(key) {
                Some(Slot::Ready { bytes, attempted }) => {
                    let hit = Hit { bytes: Arc::clone(bytes), attempted: *attempted };
                    if st.order.back() != Some(key) {
                        st.order.retain(|k| k != key);
                        st.order.push_back(key.clone());
                    }
                    return Ok(RangeRead::Ready(hit));
                }
                Some(Slot::Loading { discard: true, .. }) => return Ok(RangeRead::Fallback),
                // Re-evaluate after every slot wait, not only at dispatch.
                _ if near(flight, within) => return Ok(RangeRead::Near),
                Some(Slot::Loading { joined, .. }) => *joined = true,
                None if room => break,
                None => {}
            }
            st = self.loaded.wait_timeout(st, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner()).0;
        }
        let load = self.register(&mut st, key.clone(), false);
        drop(st);
        Ok(load.run(reader, s, retries).map_or(RangeRead::Fallback, |bytes| {
            RangeRead::Ready(Hit { bytes, attempted: 0 })
        }))
    }

    /// Do not queue speculative work or retry speculative network errors.
    /// Leave the majority of loading slots for immediate callers.
    fn spawn(
        self: &Arc<Self>,
        reader: &Arc<StorageReader>,
        s: &Shard,
        anchor: &Key,
        data: &Arc<Vec<u8>>,
        ahead: (usize, &Ticket),
        flight: Option<&Flight>,
    ) {
        let (distance, ticket) = ahead;
        let load = {
            let mut st = self.state();
            if !ticket.current() || st.speculative >= MAX_AHEAD || st.loading >= MAX_LOADING / 2
                || flight.is_some_and(Flight::closed)
                || check_read_context(reader.operation_context()).is_err()
            {
                return;
            }
            // One attempt per distance while this exact demand chunk lives.
            // A rejected admission spends no credit. A failed network read
            // cannot spin up another thread on every tiny foreground hit.
            let Some(Slot::Ready { bytes, attempted }) = st.slots.get_mut(anchor) else { return };
            if !Arc::ptr_eq(bytes, data) || *attempted + 1 != distance {
                return;
            }
            *attempted = distance;
            let key = (anchor.0.clone(), anchor.1, anchor.2 + distance as u64 * CHUNK);
            if st.slots.contains_key(&key) {
                return;
            }
            let mut load = self.register(&mut st, key, true);
            load.ticket = Some(ticket.clone());
            load
        };
        let (reader, shard) = (Arc::clone(reader), s.clone());
        let _ = std::thread::Builder::new().name("rpool-range-ahead".into()).spawn(move || {
            let _ = load.run(&reader, &shard, 1);
        });
    }

    #[cfg(test)]
    pub(super) fn scheduled_chunks(&self) -> usize {
        self.state().slots.len()
    }

    #[cfg(test)]
    pub(super) fn ready_chunks(&self) -> usize {
        self.state().order.len()
    }
}

/// A ranged-only read without a full flight cannot hand off to a prefix.
fn near(flight: Option<&Flight>, within: u64) -> bool {
    flight.is_some_and(|f| within < f.written().saturating_add(NEAR))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_excludes_demand_and_includes_a_partial_final_chunk() {
        let size = 2 * CHUNK + 1;
        assert_eq!(ahead_width(size, CHUNK, 4), 2);
        assert_eq!(ahead_width(size, CHUNK + 1, 2), 1);
        assert_eq!(ahead_width(size, size, 2), 0);
        assert_eq!(ahead_width(u64::MAX, 1, 0), 0);
    }

    #[test]
    fn invalidated_load_cannot_repopulate_and_dropped_task_releases_credit() {
        let windows = Arc::new(Windows::default());
        let key = ("shard".into(), blake3::hash(b"object"), 0);
        let mut load = windows.register(&mut windows.state(), key.clone(), true);
        windows.forget("shard");
        assert!(load.finish(Some(Arc::new(vec![7]))).is_none());
        assert_eq!(windows.scheduled_chunks(), 0);
        let load = windows.register(&mut windows.state(), key, true);
        drop(load);
        assert_eq!(windows.state().loading, 0);
        assert_eq!(windows.state().speculative, 0);
    }
}
