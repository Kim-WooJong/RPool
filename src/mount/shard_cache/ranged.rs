//! Interactive seeks only. Chunks are NOT BLAKE3 proofs and never enter the
//! verified disk cache. Keep them separate even for two different remote
//! objects claiming the same content. A full flight invalidates late loads.
use super::flight::Flight;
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

enum Slot {
    /// Invalidating a loading entry must not release its byte/thread slot
    /// until the owner actually stops. Its result will not be published.
    Loading { discard: bool },
    Ready(Arc<Vec<u8>>),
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
    armed: bool,
}

impl Load {
    fn finish(&mut self, bytes: Option<Arc<Vec<u8>>>) -> Option<Arc<Vec<u8>>> {
        let mut st = self.windows.state();
        let valid = matches!(st.slots.remove(&self.key), Some(Slot::Loading { discard: false }));
        st.loading -= 1;
        if self.speculative {
            st.speculative -= 1;
        }
        self.armed = false;
        let bytes = bytes.filter(|_| valid);
        if let Some(data) = &bytes {
            st.slots.insert(self.key.clone(), Slot::Ready(Arc::clone(data)));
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
        st.slots.insert(key.clone(), Slot::Loading { discard: false });
        st.loading += 1;
        st.speculative += usize::from(speculative);
        Load { windows: Arc::clone(self), key, speculative, armed: true }
    }

    /// Fill one caller-owned slice, releasing each Arc before obtaining the
    /// next chunk. On `false` the entire slice must be overwritten by the
    /// fallback, never appended or returned in its partial state.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read(
        self: &Arc<Self>,
        reader: &Arc<StorageReader>,
        name: &str,
        s: &Shard,
        within: u64,
        out: &mut [u8],
        retries: u32,
        ahead: usize,
        flight: Option<&Flight>,
    ) -> Result<bool> {
        let context = reader.operation_context();
        let end = within.checked_add(out.len() as u64)
            .filter(|end| *end <= s.size).context("range outside shard")?;
        let object = blake3::hash(s.object.as_bytes());
        let mut start = within / CHUNK * CHUNK;
        while start < end {
            let key = (name.to_owned(), object, start);
            let Some(bytes) = self.chunk(reader, s, key, retries, flight)? else {
                check_read_context(context)?;
                return Ok(false);
            };
            let from = within.max(start);
            let next = start + bytes.len() as u64;
            let to = end.min(next);
            if to <= from {
                return Ok(false);
            }
            out[(from - within) as usize..(to - within) as usize]
                .copy_from_slice(&bytes[(from - start) as usize..(to - start) as usize]);
            start = next;
        }
        check_read_context(context)?;
        for _ in 0..ahead_width(s.size, end, ahead) {
            if start >= s.size || flight.is_some_and(Flight::closed) {
                break;
            }
            let key = (name.to_owned(), object, start);
            self.spawn(reader, s, key, flight);
            start = start.saturating_add(CHUNK);
        }
        Ok(!flight.is_some_and(Flight::closed))
    }

    /// On publication or rejection, drop ready chunks and revoke late ones.
    pub(super) fn forget(&self, name: &str) {
        let mut st = self.state();
        st.slots.retain(|(n, _, _), slot| {
            if n != name {
                return true;
            }
            if let Slot::Loading { discard } = slot {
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
        key: Key,
        retries: u32,
        flight: Option<&Flight>,
    ) -> Result<Option<Arc<Vec<u8>>>> {
        let mut st = self.state();
        loop {
            check_read_context(reader.operation_context())?;
            if flight.is_some_and(Flight::closed) {
                return Ok(None);
            }
            match st.slots.get(&key) {
                Some(Slot::Ready(bytes)) => {
                    let bytes = Arc::clone(bytes);
                    st.order.retain(|k| k != &key);
                    st.order.push_back(key);
                    return Ok(Some(bytes));
                }
                Some(Slot::Loading { discard: true }) => return Ok(None),
                None if st.loading < MAX_LOADING => break,
                _ => {
                    st = self.loaded.wait_timeout(st, Duration::from_millis(100))
                        .unwrap_or_else(|e| e.into_inner()).0;
                }
            }
        }
        let load = self.register(&mut st, key, false);
        drop(st);
        Ok(load.run(reader, s, retries))
    }

    /// Do not queue speculative work or retry speculative network errors.
    /// Leave the majority of loading slots for immediate callers.
    fn spawn(
        self: &Arc<Self>,
        reader: &Arc<StorageReader>,
        s: &Shard,
        key: Key,
        flight: Option<&Flight>,
    ) {
        let load = {
            let mut st = self.state();
            if st.speculative >= MAX_AHEAD || st.loading >= MAX_LOADING / 2
                || st.slots.contains_key(&key) || flight.is_some_and(Flight::closed)
                || check_read_context(reader.operation_context()).is_err()
            {
                return;
            }
            self.register(&mut st, key, true)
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
