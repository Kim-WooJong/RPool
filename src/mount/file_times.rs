//! Per-version file times for the native mounts (FUSE, WinFsp).
//!
//! RPool v6 events carry no modification time and their encoding (and so
//! their content-addressed ids) is frozen. A file therefore reports only a
//! time some already stored record proves for its version, and otherwise
//! `None`, for which the frontends keep their old fixed mount start time
//! (see docs/DRIVE_TIMESTAMPS.md):
//!
//! - a write of this workspace (unsealed generation or sealed spool image):
//!   the time of its last content change as the core saw it, or a time the
//!   user set on it; stamped on the spool image at seal, so a restarted mount
//!   reads the same value back from the image;
//! - a committed revision: `created_unix` of its content's archive manifest,
//!   which the event id hash covers. That is when these exact bytes were
//!   archived in the pool (an upload time, or the original archive's time
//!   when identical bytes were reused), never an editor's save time;
//! - in memory only, per filesystem core ([`Book`]): times the user set on
//!   sealed versions, and the local time of this workspace's own write kept
//!   after its intent commits, so a save does not look changed again when its
//!   upload finishes. Nothing here is persisted, published or uploaded.
//!
//! The clock is never read to make up a time for a version; `SystemTime::now`
//! is used only as the time of a write or `touch` happening now, and as the
//! reference that rejects archive times far in this machine's future.
#![cfg_attr(
    not(test),
    allow(dead_code, reason = "each OS builds only its own native frontend")
)]
use super::virtual_drive::Revision;
use crate::prelude::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Archive times before 2020-01-01T00:00:00Z predate RPool: placeholders
/// (`0`, test fixtures) or a broken clock, never a real archive time.
pub(crate) const ARCHIVE_FLOOR_UNIX: u64 = 1_577_836_800;
/// How far ahead of this machine's clock an archive time (written with
/// another PC's clock) may be and still be reported.
pub(crate) const ARCHIVE_SKEW: Duration = Duration::from_secs(24 * 60 * 60);
/// Entries one memo map keeps before it is cleared (bounded memory).
const MEMO_LIMIT: usize = 1 << 16;
/// Windows FILETIME (100 ns units since 1601) of the Unix epoch.
const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;
/// FILETIME 100 ns ticks per second.
const FILETIME_TICKS: u64 = 10_000_000;

/// Stored evidence for the time of one sealed version.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Evidence<'a> {
    /// Committed revision: event id and its content manifest's `created_unix`.
    Archive {
        /// Namespace event id.
        id: &'a str,
        /// `Content::manifest.created_unix` (hash-covered by the event id).
        created_unix: u64,
    },
    /// Sealed local write: intent id and its spool image.
    Spool {
        /// Intent id.
        id: &'a str,
        /// Spool image file.
        image: &'a Path,
    },
}
impl<'a> Evidence<'a> {
    /// The evidence a served revision carries.
    pub(crate) fn of(revision: &'a Revision) -> Self {
        match revision {
            Revision::Cloud { id, content } => Self::Archive {
                id,
                created_unix: content.manifest.created_unix,
            },
            Revision::Local { id, path, .. } => Self::Spool { id, image: path },
        }
    }
    /// Event id (archive) or intent id (spool): the version's `Attr::tag`.
    pub(crate) fn id(&self) -> &'a str {
        match self {
            Self::Archive { id, .. } | Self::Spool { id, .. } => id,
        }
    }
}

/// The version a time is asked for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Version<'a> {
    /// An unsealed generation: intent id and the spool image being written.
    Unsealed {
        /// Intent id.
        id: &'a str,
        /// Spool image file.
        image: &'a Path,
    },
    /// A sealed version.
    Sealed(Evidence<'a>),
}

/// A modification-time request from a frontend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimeChange {
    /// Set the time. `sticky` keeps it through later writes (a Windows handle
    /// that set the time explicitly); otherwise the next write replaces it
    /// with that write's time (POSIX `utimensat`).
    Set {
        /// Requested time.
        time: SystemTime,
        /// Keep through later writes.
        sticky: bool,
    },
    /// Keep the current time through later writes (FILETIME `-1`).
    Freeze,
    /// Later writes set the time again (FILETIME `-2`).
    Resume,
}

/// An archive's `created_unix` as a time, unless it cannot be one: below
/// [`ARCHIVE_FLOOR_UNIX`] or more than [`ARCHIVE_SKEW`] after `now`.
pub(crate) fn archive_time(created_unix: u64, now: SystemTime) -> Option<SystemTime> {
    if created_unix < ARCHIVE_FLOOR_UNIX {
        return None;
    }
    let time = UNIX_EPOCH.checked_add(Duration::from_secs(created_unix))?;
    (time <= now.checked_add(ARCHIVE_SKEW)?).then_some(time)
}

/// The image's own modification time, `None` if it cannot be read.
pub(crate) fn image_time(image: &Path) -> Option<SystemTime> {
    fs::metadata(image).and_then(|m| m.modified()).ok()
}

/// `spool/<id>/content` under the workspace `root`, as
/// `VirtualDrive::spool_path` names it; `None` unless `id` is an intent id
/// (64 lowercase hex digits), so no other path can be named.
pub(crate) fn spool_image(root: &Path, id: &str) -> Option<PathBuf> {
    let valid = id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    valid.then(|| root.join("spool").join(id).join("content"))
}

/// Windows FILETIME of `time`; `None` before 1601 or past the FILETIME range.
pub(crate) fn to_filetime(time: SystemTime) -> Option<u64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => {
            let ticks = u64::try_from(after.as_nanos() / 100).ok()?;
            FILETIME_UNIX_EPOCH.checked_add(ticks)
        }
        Err(before) => {
            // Round away from the epoch so the FILETIME is not later than `time`.
            let ticks = u64::try_from(before.duration().as_nanos().div_ceil(100)).ok()?;
            FILETIME_UNIX_EPOCH.checked_sub(ticks)
        }
    }
}

/// The time of a Windows FILETIME value.
pub(crate) fn from_filetime(value: u64) -> Option<SystemTime> {
    let duration = |ticks: u64| {
        Duration::new(
            ticks / FILETIME_TICKS,
            // < 10^7 ticks of 100 ns: below one second, fits u32.
            ((ticks % FILETIME_TICKS) * 100) as u32,
        )
    };
    if value >= FILETIME_UNIX_EPOCH {
        UNIX_EPOCH.checked_add(duration(value - FILETIME_UNIX_EPOCH))
    } else {
        UNIX_EPOCH.checked_sub(duration(FILETIME_UNIX_EPOCH - value))
    }
}

/// The change a `FILE_BASIC_INFORMATION.LastWriteTime` asks for: `0` keeps
/// the time, `-1` freezes it, `-2` resumes updates, anything else sets it
/// and keeps it through later writes on the handle (NTFS semantics).
pub(crate) fn last_write_change(value: u64) -> Option<TimeChange> {
    match value {
        0 => None,
        u64::MAX => Some(TimeChange::Freeze),
        v if v == u64::MAX - 1 => Some(TimeChange::Resume),
        v => from_filetime(v).map(|time| TimeChange::Set { time, sticky: true }),
    }
}

/// The last local version time served at a path, for [`Book::time`]'s
/// commit carry-over.
#[derive(Clone, Debug)]
struct Seen {
    /// Intent id of the local version.
    intent: String,
    /// The time it was served with.
    time: SystemTime,
    /// An event already found not to be this intent's commit.
    rejected: Option<String>,
}

/// In-memory times of one filesystem core (see the module comment).
#[derive(Default)]
struct Memo {
    /// Times the user set on sealed versions, by version id (intent or event).
    explicit: HashMap<String, SystemTime>,
    /// Times of this workspace's writes, by intent id: the last change (or
    /// the user's time) of an unsealed generation, kept once sealed, and
    /// image times already read.
    local: HashMap<String, SystemTime>,
    /// Local time of a committed own write, by the event id it committed as.
    carried: HashMap<String, SystemTime>,
    /// Last local version served per path.
    seen: HashMap<String, Seen>,
}

/// Inserts, first clearing a map that reached [`MEMO_LIMIT`].
fn insert<V>(map: &mut HashMap<String, V>, key: &str, value: V) {
    if map.len() >= MEMO_LIMIT && !map.contains_key(key) {
        map.clear();
    }
    map.insert(key.to_owned(), value);
}

/// Per-core version times (see the module comment). The memo is a leaf
/// lock: no other lock is taken while it is held, and no I/O runs under it.
#[derive(Default)]
pub(crate) struct Book {
    memo: Mutex<Memo>,
    /// Advanced whenever a reported time changes without a namespace or
    /// unsealed-summary change (see `ViewToken`).
    epoch: AtomicU64,
}

impl Book {
    fn memo(&self) -> std::sync::MutexGuard<'_, Memo> {
        self.memo.lock().unwrap_or_else(|p| p.into_inner())
    }
    /// The change counter cached listings compare.
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }
    /// A reported time changed.
    pub(crate) fn changed(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }
    /// An unsealed generation's time (its last change or the user's time).
    pub(crate) fn record_local(&self, intent: &str, time: SystemTime) {
        insert(&mut self.memo().local, intent, time);
        self.changed();
    }
    /// The user set `time` on the sealed version `id` (session only).
    pub(crate) fn set_explicit(&self, id: &str, time: SystemTime) {
        insert(&mut self.memo().explicit, id, time);
        self.changed();
    }

    /// The time of `version` at `path` (`None` for an unlinked file), or
    /// `None` without evidence. `committed` maps an intent id to the event it
    /// committed as; it is called only when a path that last served a local
    /// version now serves a different committed one, with no lock held.
    pub(crate) fn time(
        &self,
        path: Option<&str>,
        version: Version<'_>,
        committed: impl FnOnce(&str) -> Option<String>,
    ) -> Option<SystemTime> {
        let (local, id) = match version {
            Version::Unsealed { id, image } | Version::Sealed(Evidence::Spool { id, image }) => {
                (Some(image), id)
            }
            Version::Sealed(Evidence::Archive { id, .. }) => (None, id),
        };
        if let Some(image) = local {
            let known = {
                let memo = self.memo();
                memo.explicit
                    .get(id)
                    .or_else(|| memo.local.get(id))
                    .copied()
            };
            let time = match known {
                Some(time) => Some(time),
                None => {
                    let read = image_time(image);
                    // A sealed image no longer changes; an untouched unsealed
                    // one changes only through a write, which records its time.
                    if let (Some(time), Version::Sealed(_)) = (read, version) {
                        insert(&mut self.memo().local, id, time);
                    }
                    read
                }
            };
            if let (Some(path), Some(time)) = (path, time) {
                let seen = Seen {
                    intent: id.to_owned(),
                    time,
                    rejected: None,
                };
                insert(&mut self.memo().seen, path, seen);
            }
            return time;
        }
        let Version::Sealed(Evidence::Archive { id, created_unix }) = version else {
            unreachable!("local versions returned above");
        };
        let pending = {
            let memo = self.memo();
            if let Some(time) = memo.explicit.get(id).or_else(|| memo.carried.get(id)) {
                return Some(*time);
            }
            path.and_then(|path| memo.seen.get(path))
                .filter(|seen| seen.rejected.as_deref() != Some(id))
                .cloned()
        };
        if let (Some(path), Some(seen)) = (path, pending) {
            let from = committed(&seen.intent);
            let mut memo = self.memo();
            let current = memo
                .seen
                .get(path)
                .is_some_and(|now| now.intent == seen.intent);
            if from.as_deref() == Some(id) {
                if current {
                    memo.seen.remove(path);
                }
                insert(&mut memo.carried, id, seen.time);
                drop(memo);
                // A listing cached before the carry showed the archive time.
                self.changed();
                return Some(seen.time);
            }
            if current {
                if let Some(now) = memo.seen.get_mut(path) {
                    now.rejected = Some(id.to_owned());
                }
            }
        }
        archive_time(created_unix, SystemTime::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTENT: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const EVENT: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const PEER: &str = "3333333333333333333333333333333333333333333333333333333333333333";

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }
    fn archive(id: &str, created_unix: u64) -> Version<'_> {
        Version::Sealed(Evidence::Archive { id, created_unix })
    }

    #[test]
    fn archive_times_need_a_plausible_value() {
        let now = at(1_800_000_000);
        assert_eq!(archive_time(0, now), None, "placeholder");
        assert_eq!(archive_time(1, now), None, "fixture");
        assert_eq!(archive_time(ARCHIVE_FLOOR_UNIX - 1, now), None);
        assert_eq!(
            archive_time(ARCHIVE_FLOOR_UNIX, now),
            Some(at(ARCHIVE_FLOOR_UNIX))
        );
        assert_eq!(archive_time(1_700_000_000, now), Some(at(1_700_000_000)));
        let skewed = 1_800_000_000 + ARCHIVE_SKEW.as_secs();
        assert_eq!(archive_time(skewed, now), Some(at(skewed)), "within skew");
        assert_eq!(archive_time(skewed + 1, now), None, "beyond skew");
        assert_eq!(archive_time(u64::MAX, now), None);
    }

    #[test]
    fn filetime_round_trips_and_special_values() {
        for time in [
            UNIX_EPOCH,
            at(1_700_000_000) + Duration::from_nanos(123_456_700),
            UNIX_EPOCH - Duration::from_secs(86_400),
        ] {
            assert_eq!(from_filetime(to_filetime(time).unwrap()), Some(time));
        }
        assert_eq!(to_filetime(UNIX_EPOCH), Some(FILETIME_UNIX_EPOCH));
        assert_eq!(last_write_change(0), None);
        assert_eq!(last_write_change(u64::MAX), Some(TimeChange::Freeze));
        assert_eq!(last_write_change(u64::MAX - 1), Some(TimeChange::Resume));
        assert_eq!(
            last_write_change(FILETIME_UNIX_EPOCH),
            Some(TimeChange::Set {
                time: UNIX_EPOCH,
                sticky: true
            })
        );
    }

    #[test]
    fn spool_images_are_named_only_for_intent_ids() {
        let root = Path::new("/w");
        assert_eq!(
            spool_image(root, INTENT),
            Some(root.join("spool").join(INTENT).join("content"))
        );
        // The numeric fixture is unchanged by uppercasing. Exercise a hex letter.
        let lower = format!("a{}", &INTENT[1..]);
        assert_eq!(spool_image(root, &lower), Some(root.join("spool").join(&lower).join("content")));
        let upper = lower.to_ascii_uppercase();
        for bad in ["", "../x", upper.as_str(), &INTENT[1..]] {
            assert_eq!(spool_image(root, bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_local_time_is_kept_when_its_intent_commits() {
        let book = Book::default();
        let missing = Path::new("/nonexistent/rpool/content");
        let saved = at(1_700_000_100) + Duration::from_nanos(5);
        book.record_local(INTENT, saved);
        let local = Version::Unsealed {
            id: INTENT,
            image: missing,
        };
        assert_eq!(book.time(Some("a"), local, |_| unreachable!()), Some(saved));
        // The upload committed the intent as EVENT one hour later.
        let committed = |intent: &str| (intent == INTENT).then(|| EVENT.to_owned());
        let upload = archive(EVENT, 1_700_003_700);
        assert_eq!(book.time(Some("a"), upload, committed), Some(saved));
        assert_eq!(
            book.time(Some("a"), upload, |_| unreachable!("carried")),
            Some(saved)
        );
        assert_eq!(book.time(None, upload, |_| unreachable!()), Some(saved));
    }

    #[test]
    fn another_event_at_the_path_keeps_its_archive_time() {
        let book = Book::default();
        let missing = Path::new("/nonexistent/rpool/content");
        book.record_local(INTENT, at(1_700_000_100));
        let local = Version::Sealed(Evidence::Spool {
            id: INTENT,
            image: missing,
        });
        book.time(Some("a"), local, |_| unreachable!());
        let mut asked = 0;
        let peer = archive(PEER, 1_700_000_200);
        let time = book.time(Some("a"), peer, |_| {
            asked += 1;
            None
        });
        assert_eq!(time, Some(at(1_700_000_200)));
        // Rejected once: no second namespace lookup for the same event.
        assert_eq!(
            book.time(Some("a"), peer, |_| unreachable!()),
            Some(at(1_700_000_200))
        );
        assert_eq!(asked, 1);
        // The intent's own commit, seen later, still carries its time.
        let committed = |intent: &str| (intent == INTENT).then(|| EVENT.to_owned());
        assert_eq!(
            book.time(Some("a"), archive(EVENT, 1_700_009_000), committed),
            Some(at(1_700_000_100))
        );
    }

    #[test]
    fn explicit_times_win_and_advance_the_epoch() {
        let book = Book::default();
        let before = book.epoch();
        book.set_explicit(EVENT, at(1_600_000_000));
        assert!(book.epoch() > before);
        assert_eq!(
            book.time(Some("a"), archive(EVENT, 1_700_000_000), |_| None),
            Some(at(1_600_000_000))
        );
        assert_eq!(book.time(Some("b"), archive(PEER, 0), |_| None), None);
    }
}
