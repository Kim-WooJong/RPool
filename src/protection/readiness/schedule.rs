//! Read-only inspection of an enrolled scheduled-backup journal.
//!
//! This is a deliberately minimal subset of the R5 restic scheduler's data
//! types and validation (policy, timeline, checkpoint and journal read path).
//! It contains no writer, owner lock, scheduler, dispatch or enrolment code and
//! never opens the executable, password file, source tree or repository
//! contents. A ready slot only says a backup is due or not; it is never a claim
//! that anything is protected.
use super::{Clock, Phase, ScheduleReport};
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use anyhow::{anyhow, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Pinned repository view for read-only incident evidence.
pub(super) mod incident;

/// One reserved sibling of the repository, independent of its leaf spelling.
const DIRECTORY: &str = "rpool-restic-schedule-v1";
/// Immutable grant.
const POLICY: &str = "policy";
/// Last committed checkpoint.
const STATE: &str = "state";
/// An interrupted staging entry; its mere presence is an unresolved update.
const PENDING: &str = "pending";
/// Maximum encoded bytes for any journal entry.
const LIMIT: usize = 64 * 1024;
/// Seconds between slots accepted by the scheduler.
const INTERVALS: std::ops::RangeInclusive<u64> = 60..=31_536_000;

/// Device and file number from an opened local handle.
type Id = (u64, u64);

/// Approved invocation and cadence. Only parsed here, never opened.
#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    executable: PathBuf,
    sha256: String,
    password_file: PathBuf,
    source: PathBuf,
    interval_seconds: u64,
}

/// Physical identities recorded at enrolment. Only the profile is compared;
/// re-measuring the rest would require reading protected inputs.
#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pins {
    profile: Id,
    repository: Id,
    source: Id,
    config: Id,
    config_digest: String,
    executable: Id,
    password_file: Id,
}

/// Immutable grant, exactly as persisted by the scheduler.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    format: u8,
    repo: PathBuf,
    inputs: Inputs,
    boot: String,
    pins: Pins,
}

/// Progress and durable alerts. Field order, defaults and omissions must match
/// the writer: the checksum covers this exact canonical serialization.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Timeline {
    phase: Phase,
    enrolled_at: u64,
    observed_at: u64,
    next_due: u64,
    last_attempt_slot: Option<u64>,
    last_saved_slot: Option<u64>,
    missed_slots: u64,
    last_missed_slot: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    renewed_boot: Option<String>,
}

/// Latest committed checkpoint.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    timeline: Timeline,
    generation: String,
    checksum: String,
}

/// Verified, read-only view of the journal.
struct Job {
    policy: Policy,
    time: Timeline,
    dir: LocalRoot,
    lock: File,
    key: blake3::Hash,
    state: Vec<u8>,
}

/// Lowercase or uppercase hexadecimal digest of exactly 32 bytes.
fn hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Policy {
    /// Persisted selections must be the exact ones the caller named.
    fn validate(&self, selected: &Path) -> Result<()> {
        ensure!(
            self.format == 1
                && self.repo.as_os_str() == selected.as_os_str()
                && INTERVALS.contains(&self.inputs.interval_seconds)
                && hex64(&self.inputs.sha256)
                && hex64(&self.boot)
                && hex64(&self.pins.config_digest),
            "invalid policy"
        );
        Ok(())
    }
}

impl Timeline {
    /// Cross-field order and alignment that every committed checkpoint obeys.
    fn validate(&self, interval: u64) -> Result<()> {
        ensure!(INTERVALS.contains(&interval), "interval");
        let anchor = self.enrolled_at;
        let first = anchor.checked_add(interval).context("overflow")?;
        let ceiling = self.observed_at.checked_add(interval).context("overflow")?;
        ensure!(
            anchor > 0
                && self.observed_at >= anchor
                && self.next_due >= first
                && self.next_due <= ceiling
                && (self.next_due - anchor) % interval == 0,
            "timeline order"
        );
        let aligned = |slot: Option<u64>| {
            slot.is_none_or(|s| s >= first && s < self.next_due && (s - anchor) % interval == 0)
        };
        ensure!(
            aligned(self.last_attempt_slot)
                && aligned(self.last_saved_slot)
                && aligned(self.last_missed_slot),
            "slot alignment"
        );
        ensure!(
            match (self.last_saved_slot, self.last_attempt_slot) {
                (None, _) => true,
                (Some(saved), Some(attempt)) => saved <= attempt,
                (Some(_), None) => false,
            },
            "saved slot"
        );
        ensure!(
            (self.missed_slots == 0) == self.last_missed_slot.is_none(),
            "missed slots"
        );
        // A ready checkpoint never carries an unreconciled attempt.
        ensure!(
            self.phase != Phase::Ready || self.last_saved_slot == self.last_attempt_slot,
            "unreconciled attempt"
        );
        ensure!(
            self.renewed_boot.as_deref().is_none_or(hex64),
            "renewed boot"
        );
        Ok(())
    }
}

/// Bind the local configuration by physical identity, without creating it.
fn profile() -> Result<Id> {
    let path = crate::config::app_config_dir()?;
    let root = safe::directory(&path)?;
    Ok(identity(root.directory())?)
}

/// Kernel boot-session commitment; a read-only probe with no fallback value.
fn boot() -> Result<String> {
    #[cfg(target_os = "linux")]
    let bytes = {
        let mut bytes = Vec::new();
        File::open("/proc/sys/kernel/random/boot_id")?
            .take(65)
            .read_to_end(&mut bytes)?;
        bytes
    };
    #[cfg(target_os = "macos")]
    let bytes = {
        let mut bytes = vec![0u8; 64];
        let mut n = bytes.len();
        // SAFETY: fixed terminated name, writable buffer and length; no new value.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                bytes.as_mut_ptr().cast(),
                &mut n,
                std::ptr::null_mut(),
                0,
            )
        };
        ensure!(rc == 0 && n <= bytes.len(), "boot identity");
        bytes.truncate(n);
        bytes
    };
    let uuid = std::str::from_utf8(&bytes)?.trim_end_matches(['\0', '\n']);
    ensure!(
        uuid.len() == 36
            && uuid.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            }),
        "boot identity"
    );
    Ok(blake3::hash(uuid.as_bytes()).to_hex().to_string())
}

/// Private pinned parent of the repository and the reserved sibling's name.
fn parent(repo: &Path) -> Result<LocalRoot> {
    safe::plain(repo)?;
    let parent = safe::directory(repo.parent().context("parent")?)?;
    safe::owner_only(parent.directory(), true)?;
    crate::backup::outside_config(&parent.path().join(DIRECTORY), parent.path())?;
    Ok(parent)
}

/// Commitment to the journal location, lock inode and exact policy bytes.
fn binding(dir: &LocalRoot, lock: &File, policy: &[u8]) -> Result<blake3::Hash> {
    let mut h = blake3::Hasher::new_derive_key("RPool restic scheduler v1");
    for file in [dir.directory(), lock] {
        let (device, node) = identity(file)?;
        h.update(&device.to_le_bytes());
        h.update(&node.to_le_bytes());
    }
    Ok(h.update(policy).finalize())
}

/// Canonical checkpoint commitment, identical to the writer's.
fn checksum(key: blake3::Hash, time: &Timeline, generation: &str) -> Result<String> {
    let mut h = blake3::Hasher::new();
    h.update(key.as_bytes());
    h.update(&serde_json::to_vec(&(time, generation))?);
    Ok(h.finalize().to_hex().to_string())
}

/// Read one owner-only, bounded entry through the pinned directory handle.
fn read(dir: &LocalRoot, name: &str) -> Result<(File, Vec<u8>)> {
    dir.check_path()?;
    safe::owner_only(dir.directory(), true)?;
    let file = safe::file(dir, name)?.context("missing job entry")?;
    safe::owner_only(&file, false)?;
    let mut bytes = Vec::new();
    (&file).take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!((1..=LIMIT).contains(&bytes.len()), "job entry size");
    Ok((file, bytes))
}

impl Job {
    /// Open and fully validate; any torn, pending or inconsistent state fails.
    fn open(repo: &Path) -> Result<Self> {
        let dir = safe::child(&parent(repo)?, DIRECTORY)?;
        let (lock, bytes) = read(&dir, POLICY)?;
        let key = binding(&dir, &lock, &bytes)?;
        let policy: Policy = serde_json::from_slice(&bytes)?;
        policy.validate(repo)?;
        let (_, state) = read(&dir, STATE)?;
        let checkpoint: Checkpoint = serde_json::from_slice(&state)?;
        ensure!(
            hex64(&checkpoint.generation)
                && checkpoint.checksum
                    == checksum(key, &checkpoint.timeline, &checkpoint.generation)?,
            "invalid job checkpoint"
        );
        checkpoint
            .timeline
            .validate(policy.inputs.interval_seconds)?;
        let job = Self {
            policy,
            time: checkpoint.timeline,
            dir,
            lock,
            key,
            state,
        };
        job.verify()?;
        Ok(job)
    }

    /// The same files must still be present, unchanged and without staging.
    fn verify(&self) -> Result<()> {
        let (file, bytes) = read(&self.dir, POLICY)?;
        ensure!(
            identity(&file)? == identity(&self.lock)?
                && binding(&self.dir, &file, &bytes)? == self.key
                && safe::metadata(&self.dir.path().join(PENDING))?.is_none(),
            "changed job or interrupted update"
        );
        ensure!(read(&self.dir, STATE)?.1 == self.state, "changed state");
        Ok(())
    }
}

/// Clock validity relative to the durable high-water mark and boot session.
/// A different boot or an unreadable boot identity outranks any wall time.
fn clock(observed_at: u64, now: u64, same_boot: Option<bool>) -> Clock {
    match same_boot {
        None => Clock::Unavailable,
        Some(false) => Clock::BootChanged,
        Some(true) if now < observed_at => Clock::Backwards,
        Some(true) => Clock::Current,
    }
}

/// Pure projection. The stored phase is reported unchanged so an active
/// owner's pre-save intent is never mistaken for an abandoned dispatch. Slots
/// beyond the first due one are reported separately as unrecorded, and only
/// when the clock is trusted and the checkpoint is ready.
fn report(time: &Timeline, interval: u64, now: u64, same_boot: Option<bool>) -> ScheduleReport {
    let clock = clock(time.observed_at, now, same_boot);
    let due = matches!(clock, Clock::Current) && time.phase == Phase::Ready && now >= time.next_due;
    ScheduleReport {
        phase: time.phase,
        clock,
        interval_seconds: interval,
        next_due: time.next_due,
        last_saved_slot: time.last_saved_slot,
        missed_slots: time.missed_slots,
        unrecorded_missed_slots: if due {
            (now - time.next_due) / interval
        } else {
            0
        },
        due,
    }
}

/// Inspect the exact enrolled repository's schedule without any write. Errors
/// are intentionally generic so no private path or parser text is exposed.
pub(super) fn inspect(repo: &std::path::Path) -> anyhow::Result<super::ScheduleReport> {
    load(repo).map_err(|_| {
        anyhow!("Schedule journal is missing, malformed, unsafe, pending or for another profile; nothing was changed.")
    })
}

fn load(repo: &Path) -> Result<ScheduleReport> {
    let job = Job::open(repo)?;
    ensure!(job.policy.pins.profile == profile()?, "different profile");
    let same_boot = boot()
        .ok()
        .map(|current| current == job.time.renewed_boot.as_deref().unwrap_or(&job.policy.boot));
    let now = crate::utils::now_unix();
    // Reject a checkpoint that changed while it was being interpreted.
    job.verify()?;
    Ok(report(
        &job.time,
        job.policy.inputs.interval_seconds,
        now,
        same_boot,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 3600;

    fn ready() -> Timeline {
        Timeline {
            phase: Phase::Ready,
            enrolled_at: 1_000,
            observed_at: 1_000,
            next_due: 1_000 + HOUR,
            last_attempt_slot: None,
            last_saved_slot: None,
            missed_slots: 0,
            last_missed_slot: None,
            renewed_boot: None,
        }
    }

    #[test]
    fn clock_prefers_boot_evidence_then_high_water_mark() {
        assert!(matches!(clock(100, 100, Some(true)), Clock::Current));
        assert!(matches!(clock(100, 99, Some(true)), Clock::Backwards));
        assert!(matches!(clock(100, 99, Some(false)), Clock::BootChanged));
        assert!(matches!(clock(100, 500, None), Clock::Unavailable));
    }

    #[test]
    fn due_and_unrecorded_slots_are_separate_and_never_from_untrusted_time() {
        let t = ready();
        let early = report(&t, HOUR, t.next_due - 1, Some(true));
        assert!(!early.due && early.unrecorded_missed_slots == 0);
        let first = report(&t, HOUR, t.next_due, Some(true));
        assert!(first.due && first.unrecorded_missed_slots == 0);
        let late = report(&t, HOUR, t.next_due + 3 * HOUR + 5, Some(true));
        assert!(late.due && late.unrecorded_missed_slots == 3 && late.missed_slots == 0);
        let moved = report(&t, HOUR, t.next_due + 9 * HOUR, Some(false));
        assert!(!moved.due && moved.unrecorded_missed_slots == 0);
        assert!(matches!(moved.clock, Clock::BootChanged));
        let mut held = t.clone();
        held.phase = Phase::Intent;
        let r = report(&held, HOUR, held.next_due + HOUR, Some(true));
        assert!(!r.due && r.phase == Phase::Intent && r.unrecorded_missed_slots == 0);
    }

    #[test]
    fn timeline_order_is_enforced() {
        assert!(ready().validate(HOUR).is_ok());
        let mut t = ready();
        t.next_due += 1;
        assert!(t.validate(HOUR).is_err());
        let mut t = ready();
        t.last_attempt_slot = Some(1_000 + HOUR);
        assert!(t.validate(HOUR).is_err());
        let mut t = ready();
        t.next_due = 1_000 + 3 * HOUR;
        t.observed_at = t.next_due;
        t.last_attempt_slot = Some(1_000 + HOUR);
        t.last_saved_slot = Some(1_000 + 2 * HOUR);
        t.phase = Phase::Uncertain;
        assert!(t.validate(HOUR).is_err());
        let mut t = ready();
        t.missed_slots = 1;
        assert!(t.validate(HOUR).is_err());
        let mut t = ready();
        t.observed_at = 999;
        assert!(t.validate(HOUR).is_err());
        let mut t = ready();
        t.next_due = 1_000 + 50 * HOUR;
        assert!(t.validate(HOUR).is_err());
    }

    #[test]
    fn canonical_checksum_binds_every_visible_field() {
        let key = blake3::hash(b"key");
        let t = ready();
        assert!(serde_json::to_value(&t)
            .unwrap()
            .get("renewed_boot")
            .is_none());
        let base = checksum(key, &t, "g").unwrap();
        let mut changed = t.clone();
        changed.renewed_boot = Some("b".repeat(64));
        assert_ne!(base, checksum(key, &changed, "g").unwrap());
        changed = t.clone();
        changed.phase = Phase::Uncertain;
        assert_ne!(base, checksum(key, &changed, "g").unwrap());
        assert_ne!(base, checksum(key, &t, "h").unwrap());
        assert_ne!(base, checksum(blake3::hash(b"other"), &t, "g").unwrap());
    }

    #[test]
    fn unknown_fields_and_bad_digests_are_rejected() {
        let mut value = serde_json::to_value(ready()).unwrap();
        assert!(serde_json::from_value::<Timeline>(value.clone()).is_ok());
        value["extra"] = serde_json::json!(1);
        assert!(serde_json::from_value::<Timeline>(value).is_err());
        assert!(hex64(&"a".repeat(64)));
        assert!(!hex64(&"g".repeat(64)) && !hex64("abc"));
    }
}
