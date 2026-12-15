//! Bounded stream history. Only actual forward progress earns shard reads.
use crate::prelude::*;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const STREAMS: usize = 64;
const IDLE: Duration = Duration::from_secs(15);
const MAX_OVERLAP: u64 = 128 * 1024;
const REPLAN: Duration = Duration::from_secs(1);

/// First access may warm one adjacent range chunk; a seek, replay or
/// backwards scan does not. Only a continuing stream fetches whole shards.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Motion {
    Cold,
    Random,
    Forward,
}

struct Stream {
    key: String,
    start: u64,
    end: u64,
    seen: Instant,
    /// Index of the first shard outside the demand range. Avoid rebuilding
    /// the same window for every small callback, including on fast errors.
    planned: Option<(usize, Instant)>,
}

#[derive(Default)]
pub(super) struct Sequential {
    streams: VecDeque<Stream>,
}

/// Keep the policy key independent of stream motion and the caller's handle.
pub(super) fn stream_key(m: &Manifest) -> String {
    format!("{}:{}", m.archive_id, m.content_root_blake3)
}

impl Sequential {
    /// Returns motion and whether a new cross-shard window is due. Replays
    /// inside the last read must not drag the cursor backwards or keep it alive.
    pub(super) fn observe(
        &mut self,
        key: &str,
        offset: u64,
        end: u64,
        next: usize,
    ) -> (Motion, bool) {
        self.at(key, offset, end, next, Instant::now())
    }

    fn at(
        &mut self,
        key: &str,
        offset: u64,
        end: u64,
        next: usize,
        now: Instant,
    ) -> (Motion, bool) {
        let previous = self.streams.iter().position(|s| s.key == key)
            .and_then(|i| self.streams.remove(i))
            .filter(|s| now.saturating_duration_since(s.seen) < IDLE);
        let mut motion = Motion::Cold;
        let mut planned = None;
        if let Some(s) = previous {
            if offset >= s.start && end <= s.end {
                self.streams.push_front(s);
                return (Motion::Random, false);
            }
            let overlap = s.end.saturating_sub(offset);
            // Allow a short aligned reread, but not arbitrary gaps, growing
            // probes at the same offset or a one-byte advance of a huge range.
            if offset > s.start && offset <= s.end && end > s.end
                && overlap <= MAX_OVERLAP && overlap <= end - s.end
            {
                motion = Motion::Forward;
                planned = s.planned;
            } else {
                motion = Motion::Random;
            }
        }
        let due = motion == Motion::Forward && planned.is_none_or(|(last, time)| {
            last != next || now.saturating_duration_since(time) >= REPLAN
        });
        if due {
            planned = Some((next, now));
        }
        self.streams.push_front(Stream {
            key: key.to_owned(), start: offset, end, seen: now, planned,
        });
        self.streams.truncate(STREAMS);
        (motion, due)
    }
}

/// The caller already located the end of the demand range. Never re-scan
/// the manifest or clone a speculative window of owned object addresses.
pub(super) fn window<'a>(
    following: &'a [&'a Shard],
    count: usize,
    bytes: u64,
) -> impl Iterator<Item = &'a Shard> + 'a {
    let mut remaining = bytes;
    following.iter().copied().take(count).take_while(move |s| {
        if let Some(left) = remaining.checked_sub(s.size) {
            remaining = left;
            true
        } else {
            false
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_continuing_reads_are_sequential() {
        let mut seq = Sequential::default();
        assert!(!seq.observe("a", 0, 10, 1).1);
        assert!(seq.observe("a", 10, 20, 1).1);
        assert!(!seq.observe("b", 20, 30, 1).1);
        assert!(!seq.observe("a", 5, 6, 1).1);
        assert!(seq.observe("a", 6, 7, 1).1);
        for n in 0..STREAMS {
            seq.observe(&n.to_string(), 0, 1, 1);
        }
        assert!(!seq.observe("a", 7, 8, 1).1);
    }

    #[test]
    fn replay_overlap_boundary_seek_and_idle() {
        use Motion::*;
        let mut seq = Sequential::default();
        let now = Instant::now();
        assert_eq!(seq.at("a", 0, 32, 1, now), (Cold, false));
        assert_eq!(seq.at("a", 0, 32, 1, now), (Random, false));
        assert_eq!(seq.at("a", 24, 48, 1, now), (Forward, true));
        assert_eq!(seq.at("a", 48, 60, 1, now), (Forward, false));
        assert_eq!(seq.at("a", 60, 80, 2, now), (Forward, true));
        assert_eq!(seq.at("a", 100, 120, 3, now), (Random, false));
        assert_eq!(seq.at("a", 101, 121, 3, now), (Random, false));
        assert_eq!(seq.at("a", 121, 130, 3, now + IDLE), (Cold, false));
    }
}
