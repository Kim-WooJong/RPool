//! Pure, I/O-free state of the backup health card: the validated selection and
//! its exact child invocation, the strict reply reader and the reading with its
//! plain-language classification.
//!
//! Nothing here touches the file system, a process or the UI. Entries and
//! results live only in memory. A selection holds paths, so no type that holds
//! entries implements Debug or Display; a reading holds only timestamps,
//! counts and flags.

use super::super::request::Spec;
use serde::{Deserialize, Deserializer};
use std::ffi::OsString;
use std::time::Duration;

/// The only reply schema this reader trusts.
const SCHEMA: &str = "rpool.restic.assurance.v1";
/// The reply is one tiny JSON line (well under 300 bytes).
pub(super) const OUTPUT_CAP: usize = 2 * 1024;
/// Time limit of the read-only status query. A cut query says nothing.
const QUERY_LIMIT: Duration = Duration::from_secs(3 * 60);
/// Clock tolerance, in seconds, between the child and this process.
pub(super) const SKEW: u64 = 120;
/// A reading older than this many seconds is shown as too old to rely on.
pub(super) const FRESH: u64 = 30 * 60;
const PATH_MAX: usize = 4096;
/// Fixed reason for any reply that is not exactly the documented shape.
const BAD_REPLY: &str = "Invalid assurance reply";

/// Absolute, bounded, canonical-looking local path, by string checks only. No
/// trailing, doubled or dot segments, so the spelling is exactly what is sent.
fn local_path(value: &str) -> bool {
    value.len() > 1
        && value.len() <= PATH_MAX
        && value.starts_with('/')
        && value.trim() == value
        && !value.chars().any(char::is_control)
        && value[1..]
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// A SHA-256 digest: exactly 64 hexadecimal digits (case is normalized later).
fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// "--name=value": a value is never read as an option, and no shell is used.
fn assign(name: &str, value: &str) -> OsString {
    let mut text = OsString::from(name);
    text.push("=");
    text.push(value);
    text
}

/// Raw, unvalidated operator entries. Session-only.
#[derive(Default)]
pub(super) struct Inputs {
    pub executable: String,
    pub sha256: String,
    pub repo: String,
    pub password_file: String,
    pub evidence_dir: String,
    pub evidence_key_file: String,
}

impl Inputs {
    /// Whether anything was entered (to decide if a correction hint is due).
    pub(super) fn any(&self) -> bool {
        [
            &self.executable,
            &self.sha256,
            &self.repo,
            &self.password_file,
            &self.evidence_dir,
            &self.evidence_key_file,
        ]
        .iter()
        .any(|value| !value.is_empty())
    }

    /// The validated selection for the active saved pool, or None when any
    /// entry is not exact. Only paths and a digest are held: no file is opened.
    pub(super) fn selection(&self, pool: &str) -> Option<Selection> {
        crate::pool::validate_pool_name(pool).ok()?;
        let sha256 = self.sha256.trim();
        if !digest(sha256) {
            return None;
        }
        let paths = [
            &self.executable,
            &self.repo,
            &self.password_file,
            &self.evidence_dir,
            &self.evidence_key_file,
        ];
        if !paths.iter().all(|path| local_path(path)) {
            return None;
        }
        Some(Selection {
            executable: self.executable.clone(),
            sha256: sha256.to_ascii_lowercase(),
            repo: self.repo.clone(),
            password_file: self.password_file.clone(),
            pool: pool.to_owned(),
            evidence_dir: self.evidence_dir.clone(),
            evidence_key_file: self.evidence_key_file.clone(),
        })
    }
}

/// The exact inputs a confirmation and a result are bound to.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Selection {
    executable: String,
    sha256: String,
    repo: String,
    password_file: String,
    pool: String,
    evidence_dir: String,
    evidence_key_file: String,
}

impl Selection {
    /// The one read-only child invocation for this selection. Product CLI:
    /// protection assurance --executable BIN --sha256 SHA --repo REPO
    /// --password-file FILE --pool POOL --evidence-dir DIR
    /// --evidence-key-file KEY --confirm-idle status
    /// Every value is assigned with "=", so none can be read as an option.
    pub(super) fn spec(&self) -> Spec {
        Spec {
            args: vec![
                OsString::from("protection"),
                OsString::from("assurance"),
                assign("--executable", &self.executable),
                assign("--sha256", &self.sha256),
                assign("--repo", &self.repo),
                assign("--password-file", &self.password_file),
                assign("--pool", &self.pool),
                assign("--evidence-dir", &self.evidence_dir),
                assign("--evidence-key-file", &self.evidence_key_file),
                OsString::from("--confirm-idle"),
                OsString::from("status"),
            ],
            timeout: QUERY_LIMIT,
            stdout_cap: OUTPUT_CAP,
        }
    }
}

/// A key that must be present, but may be null.
fn required<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    Option::<u64>::deserialize(deserializer)
}

/// The documented JSON object and nothing else. A missing key is an error even
/// for the nullable fields, and a duplicate or unknown key is rejected.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    schema: String,
    checked_at: u64,
    snapshots: u64,
    #[serde(deserialize_with = "required")]
    newest_local_snapshot_at: Option<u64>,
    #[serde(deserialize_with = "required")]
    last_remote_verified_at: Option<u64>,
    #[serde(deserialize_with = "required")]
    last_rehearsed_at: Option<u64>,
    remote_matches_newest: bool,
    rehearsal_matches_newest: bool,
}

/// A verified reply. Times are Unix seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Reading {
    /// When the command read its records (this query, not any backup).
    pub checked_at: u64,
    /// Snapshots in the local inventory.
    pub snapshots: u64,
    /// Time recorded in the newest local snapshot: inventory time, not the
    /// completion of a backup.
    pub newest_local: Option<u64>,
    /// Last recorded remote verification (a historical recovery check).
    pub remote_verified: Option<u64>,
    /// Last recorded restore drill (a real plaintext restore, in the past).
    pub rehearsed: Option<u64>,
    /// The remote verification covers the newest local snapshot.
    pub remote_matches: bool,
    /// The restore drill covers the newest local snapshot.
    pub rehearsal_matches: bool,
}

/// Strict reader, run on the worker thread. `started` is when the query was
/// launched and `now` when the reply is read, both Unix seconds. The reply must
/// be exactly one compact JSON line of the documented shape; anything else
/// (extra, missing or duplicate key, wrong schema or type, whitespace, a time
/// that is zero, in the future or from before this query, counts or flags that
/// contradict each other) is rejected whole and is never read as success.
pub(super) fn parse(bytes: &[u8], started: u64, now: u64) -> Result<Reading, &'static str> {
    if bytes.len() > OUTPUT_CAP {
        return Err(BAD_REPLY);
    }
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if body.first() != Some(&b'{')
        || body.last() != Some(&b'}')
        || body.iter().any(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
    {
        return Err(BAD_REPLY);
    }
    let wire: Wire = serde_json::from_slice(body).map_err(|_| BAD_REPLY)?;
    if wire.schema != SCHEMA {
        return Err(BAD_REPLY);
    }
    let reading = Reading {
        checked_at: wire.checked_at,
        snapshots: wire.snapshots,
        newest_local: wire.newest_local_snapshot_at,
        remote_verified: wire.last_remote_verified_at,
        rehearsed: wire.last_rehearsed_at,
        remote_matches: wire.remote_matches_newest,
        rehearsal_matches: wire.rehearsal_matches_newest,
    };
    consistent(&reading, started, now)
        .then_some(reading)
        .ok_or(BAD_REPLY)
}

/// Freshness and internal consistency of a reply that has the right shape.
fn consistent(reading: &Reading, started: u64, now: u64) -> bool {
    let at = reading.checked_at;
    // Read during this query, not replayed from earlier and not from the future.
    if at == 0 || at.saturating_add(SKEW) < started || at > now.saturating_add(SKEW) {
        return false;
    }
    let times = [reading.newest_local, reading.remote_verified, reading.rehearsed];
    if times
        .iter()
        .flatten()
        .any(|time| *time == 0 || *time > at.saturating_add(SKEW))
    {
        return false;
    }
    // A newest snapshot exists exactly when the inventory is not empty.
    if (reading.snapshots == 0) != reading.newest_local.is_none() {
        return false;
    }
    // "Covers the newest snapshot" needs a snapshot and a check that is not
    // older than that snapshot.
    let covers = |matches: bool, checked: Option<u64>| {
        !matches
            || matches!(
                (reading.newest_local, checked),
                (Some(newest), Some(checked)) if checked.saturating_add(SKEW) >= newest
            )
    };
    covers(reading.remote_matches, reading.remote_verified)
        && covers(reading.rehearsal_matches, reading.rehearsed)
}

/// How a recorded check relates to the newest local snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Coverage {
    /// A check is recorded and covers the newest snapshot.
    Covers,
    /// A check is recorded but not for the newest snapshot.
    Behind,
    /// No such check is recorded at all.
    NoRecord,
}

/// How the latest record of one kind relates to the newest local snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Standing {
    /// The latest record covers the newest snapshot.
    Covers,
    /// The latest record is older than the newest snapshot: no record of this
    /// kind can cover it.
    Older,
    /// The latest record is not older than the newest snapshot, yet is not
    /// recorded as covering it. An earlier record is not visible, so nothing
    /// more is known.
    Other,
    /// No record of this kind at all.
    NoRecord,
}

/// The overall statement. Never "healthy": it only says what the records cover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Headline {
    /// Too old (or from a different clock) to say anything: unknown.
    Stale,
    /// The local inventory holds no snapshot.
    NoSnapshot,
    /// Both records cover the newest local snapshot, as history.
    Covered,
    /// At least one record does not cover the newest local snapshot.
    Gap,
}

impl Reading {
    /// Whether the reading is recent enough, also against a clock that moved.
    pub(super) fn fresh(&self, now: u64) -> bool {
        self.checked_at <= now.saturating_add(SKEW) && now.saturating_sub(self.checked_at) <= FRESH
    }

    /// A record made before the newest snapshot existed cannot cover it, so a
    /// "covers" flag next to such a time is never taken at its word.
    fn coverage(&self, checked: Option<u64>, matches: bool) -> Coverage {
        match (checked, matches) {
            (None, _) => Coverage::NoRecord,
            (Some(at), true) if self.newest_local.is_some_and(|newest| at >= newest) => {
                Coverage::Covers
            }
            (Some(_), _) => Coverage::Behind,
        }
    }

    /// Finer than [`Coverage`]: why a recorded check does not cover the newest
    /// snapshot. The status names only the latest record of each kind, and a
    /// record is never made before its snapshot exists. So a latest record dated
    /// before the newest snapshot proves that no record of that kind covers it
    /// (`Older`). A later one that is flagged "not covering" only shows that the
    /// latest record is for another snapshot, or that the newest one cannot be
    /// told apart from another; an earlier record is invisible (`Other`).
    fn standing(&self, checked: Option<u64>, matches: bool) -> Standing {
        match (self.coverage(checked, matches), checked, self.newest_local) {
            (Coverage::Covers, _, _) => Standing::Covers,
            (Coverage::NoRecord, _, _) => Standing::NoRecord,
            (Coverage::Behind, Some(at), Some(newest)) if at < newest => Standing::Older,
            (Coverage::Behind, _, _) => Standing::Other,
        }
    }

    /// Remote verification, in detail.
    pub(super) fn remote_standing(&self) -> Standing {
        self.standing(self.remote_verified, self.remote_matches)
    }

    /// Restore drill, in detail.
    pub(super) fn drill_standing(&self) -> Standing {
        self.standing(self.rehearsed, self.rehearsal_matches)
    }

    /// Remote verification versus the newest local snapshot.
    pub(super) fn remote(&self) -> Coverage {
        self.coverage(self.remote_verified, self.remote_matches)
    }

    /// Restore drill versus the newest local snapshot.
    pub(super) fn drill(&self) -> Coverage {
        self.coverage(self.rehearsed, self.rehearsal_matches)
    }

    /// The overall statement at time `now`.
    pub(super) fn headline(&self, now: u64) -> Headline {
        if !self.fresh(now) {
            Headline::Stale
        } else if self.snapshots == 0 || self.newest_local.is_none() {
            Headline::NoSnapshot
        } else if self.remote() == Coverage::Covers && self.drill() == Coverage::Covers {
            Headline::Covered
        } else {
            Headline::Gap
        }
    }
}

/// Unix seconds as an explicit UTC time.
pub(super) fn utc(seconds: u64) -> Option<String> {
    chrono::DateTime::from_timestamp(i64::try_from(seconds).ok()?, 0)
        .map(|time| time.format("%Y-%m-%d %H:%M:%S UTC").to_string())
}
