//! Bounded stream history. Only actual forward progress earns shard reads.
use crate::prelude::*;
use std::collections::VecDeque;
use std::sync::Weak;
use std::time::{Duration, Instant};

const STREAMS: usize = 64;
const IDLE: Duration = Duration::from_secs(15);
const MAX_OVERLAP: u64 = 128 * 1024;
const REPLAN: Duration = Duration::from_secs(1);

/// Width is independent of whether the current window needs reissuing.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Window {
    pub(super) shards: usize,
    pub(super) chunks: usize,
    pub(super) due: bool,
}

#[derive(Default)]
struct Pace {
    steps: u8,
    recent: u64,
}

impl Pace {
    /// Change only when the next window may start. This never raises the
    /// byte, shard or worker budgets enforced by the dispatcher.
    fn runway(&self) -> u64 {
        if self.steps >= 8 && self.recent == super::ranged::CHUNK {
            2 * super::ranged::CHUNK
        } else {
            self.recent.max(super::ranged::NEAR)
        }
    }

    /// Count only newly covered bytes. Decay credit over two seconds and
    /// cap it at one range chunk, so a large probe cannot buy a long run.
    fn advance(&mut self, bytes: u64, elapsed: Duration) -> Window {
        const HORIZON: Duration = Duration::from_secs(2);
        if elapsed >= HORIZON {
            *self = Self::default();
            return Window::default();
        }
        self.steps = self.steps.saturating_add(1);
        // At most 4 MiB * 2e9 ns, well within u64 even for rapid callbacks.
        let retained = self.recent * (HORIZON - elapsed).as_nanos() as u64 / HORIZON.as_nanos() as u64;
        self.recent = retained.saturating_add(bytes).min(super::ranged::CHUNK);
        let shards = match (self.steps, self.recent >> 10) { // KiB
            (8.., 4096..) => 4,
            (6.., 2048..) => 3,
            (4.., 1024..) => 2,
            (2.., 256..) => 1,
            _ => 0,
        };
        Window { shards, chunks: if shards >= 2 { 2 } else { 1 }, due: false }
    }
}

struct Stream {
    key: String,
    start: u64,
    end: u64,
    seen: Instant,
    pace: Pace,
    /// Only this run owns the token. A seek, replacement or LRU removal
    /// revokes late speculation without cancelling demand owners.
    run: Option<Arc<()>>,
    /// Index of the first shard outside the demand range. Avoid rebuilding
    /// the same window for every small callback, including on fast errors.
    planned: Option<(usize, Instant)>,
}

/// Admission hint for delayed work; never keeps an old stream alive.
#[derive(Clone, Default)]
pub(super) struct Ticket(Weak<()>);

impl Ticket {
    /// True only while the history still owns this sequential run.
    pub(super) fn current(&self) -> bool {
        self.0.strong_count() != 0
    }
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
    /// Do not download entire following shards while even the first one is
    /// far beyond the current cursor. Only a sustained full-credit run earns
    /// two chunks of lead time. Short bursts keep their previous boundary.
    pub(super) fn plan(
        &mut self,
        key: &str,
        offset: u64,
        end: u64,
        next: usize,
        smart: bool,
        remaining: u64,
    ) -> (Window, Ticket) {
        let mut window = self.observe(key, offset, end, next, smart);
        let Some(stream) = self.streams.front_mut() else { return (window, Ticket::default()) };
        let recent = stream.pace.recent;
        if remaining > stream.pace.runway() {
            window.shards = 0;
            window.due = false;
            // Entering the runway later in this same shard is a new plan.
            stream.planned = None;
        }
        if recent < super::ranged::NEAR {
            window.chunks = window.chunks.min(1);
        }
        if smart && recent < (256 << 10) {
            window.chunks = 0;
        }
        let ticket = if window.due || window.chunks != 0 {
            Ticket(Arc::downgrade(stream.run.get_or_insert_with(|| Arc::new(()))))
        } else {
            Ticket::default()
        };
        (window, ticket)
    }

    /// A speculative window denied every slot is not a failed download.
    /// Only rearm this exact cursor, never a newer seek or generation.
    pub(super) fn deferred(&mut self, key: &str, offset: u64, end: u64) {
        if let Some(s) = self.streams.iter_mut().find(|s| s.key == key && s.start == offset && s.end == end) {
            s.planned = None;
        }
    }

    /// Returns lookahead widths and whether a new shard window is due. Replays
    /// inside the last read must not drag the cursor backwards or keep it alive.
    pub(super) fn observe(
        &mut self,
        key: &str,
        offset: u64,
        end: u64,
        next: usize,
        smart: bool,
    ) -> Window {
        self.at(key, offset, end, next, Instant::now(), smart)
    }

    fn at(
        &mut self,
        key: &str,
        offset: u64,
        end: u64,
        next: usize,
        now: Instant,
        smart: bool,
    ) -> Window {
        let previous = self.streams.iter().position(|s| s.key == key)
            .and_then(|i| self.streams.remove(i))
            .filter(|s| now.saturating_duration_since(s.seen) < IDLE);
        if previous.is_none() {
            // Do not resurrect an old generation's momentum on A -> B -> A.
            if let Some((archive, _)) = key.rsplit_once(':') {
                self.streams.retain(|s| !s.key.rsplit_once(':').is_some_and(|(id, _)| id == archive));
            }
        }
        let mut width = Window::default();
        let mut pace = Pace::default();
        let mut planned = None;
        let mut run = None;
        if let Some(mut s) = previous {
            if offset >= s.start && end <= s.end {
                s.pace = Pace::default();
                self.streams.push_front(s);
                return width;
            }
            let overlap = s.end.saturating_sub(offset);
            // Allow a short aligned reread, but not arbitrary gaps, growing
            // probes at the same offset or a one-byte advance of a huge range.
            if offset > s.start && offset <= s.end && end > s.end
                && overlap <= MAX_OVERLAP && overlap <= end - s.end
            {
                pace = s.pace;
                run = s.run;
                let adaptive = pace.advance(end - s.end, now.saturating_duration_since(s.seen));
                width = if smart { adaptive } else {
                    Window { shards: super::MAX_PREFETCH, chunks: 2, due: false }
                };
                planned = s.planned;
            }
        } else if !smart {
            // Legacy first access warms one adjacent range chunk.
            width.chunks = 1;
        }
        width.due = width.shards != 0 && planned.is_none_or(|(last, time)| {
            last != next || now.saturating_duration_since(time) >= REPLAN
        });
        if width.due {
            planned = Some((next, now));
        }
        self.streams.push_front(Stream {
            key: key.to_owned(), start: offset, end, seen: now, pace, planned, run,
        });
        self.streams.truncate(STREAMS);
        width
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
mod runway_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_continuing_reads_are_sequential() {
        let mut seq = Sequential::default();
        assert!(!seq.observe("a", 0, 10, 1, false).due);
        assert!(seq.observe("a", 10, 20, 1, false).due);
        assert!(!seq.observe("b", 20, 30, 1, false).due);
        assert!(!seq.observe("a", 5, 6, 1, false).due);
        assert!(seq.observe("a", 6, 7, 1, false).due);
        for n in 0..STREAMS {
            seq.observe(&n.to_string(), 0, 1, 1, false);
        }
        assert!(!seq.observe("a", 7, 8, 1, false).due);
    }

    #[test]
    fn replay_overlap_boundary_seek_and_idle() {
        let mut seq = Sequential::default();
        let now = Instant::now();
        let cold = Window { chunks: 1, ..Window::default() };
        let forward = Window { shards: super::super::MAX_PREFETCH, chunks: 2, due: true };
        assert_eq!(seq.at("a", 0, 32, 1, now, false), cold);
        assert_eq!(seq.at("a", 0, 32, 1, now, false), Window::default());
        assert_eq!(seq.at("a", 24, 48, 1, now, false), forward);
        assert_eq!(seq.at("a", 48, 60, 1, now, false), Window { due: false, ..forward });
        assert_eq!(seq.at("a", 60, 80, 2, now, false), forward);
        assert_eq!(seq.at("a", 100, 120, 3, now, false), Window::default());
        assert_eq!(seq.at("a", 101, 121, 3, now, false), Window::default());
        assert_eq!(seq.at("a", 121, 130, 3, now + IDLE, false), cold);
    }

    #[test]
    fn smart_width_needs_recent_progress_and_does_not_bypass_replan() {
        let mut seq = Sequential::default();
        let now = Instant::now();
        let mib = 1 << 20;
        let mut read = |i: u64, when| seq.at("a:root", i * mib, (i + 1) * mib, 1, when, true);
        assert_eq!(read(0, now), Window::default());
        assert_eq!(read(1, now), Window { shards: 0, chunks: 1, due: false });
        assert_eq!(read(2, now), Window { shards: 1, chunks: 1, due: true });
        for i in 3..8 {
            assert!(!read(i, now).due);
        }
        assert_eq!(read(8, now), Window { shards: 4, chunks: 2, due: false });
        assert_eq!(read(9, now + REPLAN), Window { shards: 3, chunks: 2, due: true });
        assert_eq!(read(10, now + Duration::from_secs(3)), Window::default());
        assert_eq!(read(11, now + IDLE * 2), Window::default());
    }

    #[test]
    fn smart_probes_replay_seek_reverse_and_generation_changes() {
        let mut seq = Sequential::default();
        let now = Instant::now();
        let mut read = |key: &str, from, to| seq.at(key, from, to, 1, now, true);
        for i in 0..20 {
            assert_eq!(read("a:v1", i, i + 1).shards, 0);
        }
        assert_eq!(read("a:v1", 19, 20), Window::default());
        assert_eq!(read("a:v1", 20, 1 << 22).shards, 0);
        assert_eq!(read("a:v1", 1, 2), Window::default());
        assert_eq!(read("a:v1", 8, 9), Window::default());
        assert_eq!(read("a:v2", 9, 10), Window::default());
        assert_eq!(read("a:v1", 9, 10), Window::default());
    }
}
