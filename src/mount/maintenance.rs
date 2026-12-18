//! Background upkeep of a mounted drive. Uploads, the metadata pull and
//! capacity reporting run in separate workers, so a long upload never leaves
//! the capacity snapshot (and with it the OS free-space report) stale, and an
//! acknowledged write never waits for a metadata pull or the interval: the
//! uploader (`upload_worker`) is woken by the write itself. Each periodic
//! worker runs at most once at a time.
//! A read-only native mount polls only the metadata pull. An idle writable
//! mount therefore downloads only metadata each interval: the event
//! listings of the pull (records other PCs added are fetched once) and the
//! capacity `about` call. Uploaded shards are read back once; later re-checks in
//! the same process only stat them (`storage::verified`).
use super::virtual_drive::VirtualDrive;
use crate::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Capacity snapshots expire after 120 s; refresh well inside that window.
const CAPACITY_INTERVAL_MAX: Duration = Duration::from_secs(60);
/// How often idle accounts are checked for an automatic keep-alive (the
/// interval itself is the `keepalive_days` account-limit setting).
const KEEPALIVE_CHECK: Duration = Duration::from_secs(3600);
/// How often waiting drive history requests (`rpool drive …`) are picked up.
const HISTORY_REQUESTS: Duration = Duration::from_secs(2);
/// Retry local reclamation independently of the network and history cleanup.
const SPOOL_RECLAIM_INTERVAL: Duration = Duration::from_secs(15);
/// Automatic drive cleanup (`drive_history::cleanup`): daily, the first pass
/// a while after the mount starts (not during the start-up sync).
const CLEANUP_INTERVAL: Duration = Duration::from_secs(24 * 3600);
/// Delay before the first automatic cleanup after mount start.
const CLEANUP_FIRST: Duration = Duration::from_secs(30 * 60);

/// Uploader restarts tolerated within `RESTART_WINDOW` before the mount stops.
const MAX_RESTARTS: usize = 5;
/// Window over which uploader restarts are counted.
const RESTART_WINDOW: Duration = Duration::from_secs(600);

/// The message of a thread panic, for the log.
fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "unknown panic".into())
}

/// Schedule of one periodic background job (at most one run at a time).
struct Periodic {
    /// Time between runs.
    interval: Duration,
    /// When the last run started; `None` before the first.
    last: Option<Instant>,
    /// Running job thread, if any.
    job: Option<JoinHandle<()>>,
    /// Creation time, base of the first-run delay.
    created: Instant,
    /// Wait before the first run (when `last` is `None`).
    first: Duration,
}
impl Periodic {
    /// Due immediately, then every `interval`.
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            last: None,
            job: None,
            created: Instant::now(),
            first: Duration::ZERO,
        }
    }
    /// First run `first` after creation, then every `interval`.
    fn first_after(first: Duration, interval: Duration) -> Self {
        Self {
            first,
            ..Self::new(interval)
        }
    }
    /// True when the next run may start.
    fn due(&self) -> bool {
        match self.last {
            Some(t) => t.elapsed() >= self.interval,
            None => self.created.elapsed() >= self.first,
        }
    }
    /// First run one interval after creation.
    fn delayed(interval: Duration) -> Self {
        Self {
            last: Some(Instant::now()),
            ..Self::new(interval)
        }
    }
    /// Reaps a finished job, then starts `start()` when due and nothing is running.
    fn poll(&mut self, start: impl FnOnce() -> JoinHandle<()>) -> Result<()> {
        self.poll_if(|| true, start)
    }
    /// Reap before admission so a just-finished failure cannot race the check.
    fn poll_if(
        &mut self,
        ready: impl FnOnce() -> bool,
        start: impl FnOnce() -> JoinHandle<()>,
    ) -> Result<()> {
        if self.job.as_ref().is_some_and(|j| j.is_finished()) {
            self.join()?;
        }
        if self.job.is_none() && self.due() && ready() {
            self.job = Some(start());
            self.last = Some(Instant::now());
        }
        Ok(())
    }
    /// Waits for the finished job. A panic is logged and the job runs again
    /// at its next due time: background upkeep failing must never unmount
    /// the drive (all data stays in the workspace).
    fn join(&mut self) -> Result<()> {
        if let Some(job) = self.job.take() {
            if let Err(panic) = job.join() {
                eprintln!(
                    "Background maintenance failed ({}); it will run again. Local data retained.",
                    panic_text(&*panic)
                );
            }
        }
        Ok(())
    }
}

/// Background workers of one mounted drive, driven by `poll` from the mount loop
/// (`frontend::run`, `virtual_drive::run`).
pub(super) struct Maintenance {
    /// Mount sync interval; pull and upkeep cadence derive from it.
    interval: Duration,
    /// Long-lived uploader thread (`upload_worker`), started on the first poll.
    uploader: Option<JoinHandle<()>>,
    /// Long-lived metadata publisher thread (`publisher`).
    publisher: Option<JoinHandle<()>>,
    /// Recent uploader restarts after a panic (`RESTART_WINDOW`).
    uploader_restarts: Vec<Instant>,
    /// Metadata pull of other PCs' changes (formerly the first step of every sync).
    pull: Periodic,
    /// Last pull error, logged once per change.
    pull_error: Arc<Mutex<Option<String>>>,
    /// Capacity refresh (at most every `CAPACITY_INTERVAL_MAX`).
    capacity: Periodic,
    /// Metadata checkpoint/compaction pass (`metadata_compaction`).
    compaction: Periodic,
    /// Idle-account keep-alive check (`KEEPALIVE_CHECK`).
    keepalive: Periodic,
    /// Drive history requests of other processes (`drive_history::request`).
    history: Periodic,
    /// Only the running writable native frontend can provide its core here.
    local_copy: Option<(Arc<super::fs_core::FsCore>, String)>,
    /// Local cleanup of published, unused spool images.
    reclaim_spool: Periodic,
    /// Daily drive cleanup pass (`drive_history::cleanup::auto`).
    cleanup: Periodic,
}
impl Maintenance {
    /// Schedules for a mount with sync `interval`; the compaction interval comes from the
    /// saved `metadata_compaction::Config`.
    pub(super) fn new(interval: Duration) -> Self {
        let minutes = super::metadata_compaction::Config::load()
            .map(|c| c.interval_minutes)
            .unwrap_or(super::metadata_compaction::Config::default().interval_minutes);
        Self {
            interval,
            uploader: None,
            publisher: None,
            uploader_restarts: Vec::new(),
            // The mount already pulled before it became ready.
            pull: Periodic::delayed(interval),
            pull_error: Arc::new(Mutex::new(None)),
            capacity: Periodic::new(interval.min(CAPACITY_INTERVAL_MAX)),
            compaction: Periodic::delayed(Duration::from_secs(minutes.saturating_mul(60))),
            keepalive: Periodic::new(KEEPALIVE_CHECK),
            history: Periodic::new(HISTORY_REQUESTS),
            local_copy: None,
            reclaim_spool: Periodic::new(SPOOL_RECLAIM_INTERVAL),
            cleanup: Periodic::first_after(CLEANUP_FIRST, CLEANUP_INTERVAL),
        }
    }
    pub(super) fn enable_local_copy(&mut self, core: Arc<super::fs_core::FsCore>, id: String) {
        self.local_copy = Some((core, id));
    }

    /// The only periodic work for a read-only native mount. Refresh the local
    /// namespace without syncing pending writes or running any other upkeep.
    pub(super) fn poll_pull(
        &mut self,
        drive: &Arc<VirtualDrive>,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<()> {
        // Never turn a held required replica into a successful empty list.
        // No new worker, attempt, error count or cadence advance while held;
        // the mount loop can still cancel or run unrelated upkeep immediately.
        let ready = || !cancelled.load(Ordering::Acquire) && drive.reception.periodic_ready();
        self.pull.poll_if(ready, || {
            let (drive, cancelled) = (drive.clone(), cancelled.clone());
            let last = self.pull_error.clone();
            std::thread::spawn(move || {
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                let error = drive.pull().err().map(|e| format!("{e:#}"));
                let mut last = last.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(text) = &error {
                    if last.as_ref() != Some(text) {
                        eprintln!("Cloud metadata refresh pending: {text}");
                    }
                }
                *last = error;
            })
        })?;
        drive.reception.schedule(self.pull.last, self.pull.interval);
        Ok(())
    }

    /// Writable sync shared by OS mounts and the app-only worker. Reclaim only
    /// verified, published local images so the bounded spool can be reused.
    /// No mount history queue, compaction, keep-alive or remote cleanup here.
    pub(super) fn poll_sync(
        &mut self,
        drive: &Arc<VirtualDrive>,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<()> {
        self.reclaim_spool.poll(|| {
            let (drive, cancelled) = (drive.clone(), cancelled.clone());
            std::thread::spawn(move || reclaim_spool(&drive, &cancelled))
        })?;
        if self.uploader.as_ref().is_some_and(|j| j.is_finished()) {
            // It only returns on cancellation; anything else is a panic. The
            // drive stays mounted and a new uploader resumes the queue (the
            // pending saves are in the workspace); only a crash loop stops it.
            if let Some(job) = self.uploader.take() {
                if let Err(panic) = job.join() {
                    let now = Instant::now();
                    self.uploader_restarts
                        .retain(|t| now.duration_since(*t) < RESTART_WINDOW);
                    self.uploader_restarts.push(now);
                    eprintln!(
                        "Background upload failed ({}); restarting it. Local data retained.",
                        panic_text(&*panic)
                    );
                    if self.uploader_restarts.len() > MAX_RESTARTS {
                        bail!("background upload keeps failing; local data retained");
                    }
                }
            }
        }
        if !drive.pool_sync_roots.is_empty() {
            if self.publisher.as_ref().is_some_and(|j| j.is_finished()) {
                if let Some(Err(panic)) = self.publisher.take().map(JoinHandle::join) {
                    eprintln!(
                        "Background metadata publication failed ({}); restarting it. Local data retained.",
                        panic_text(&*panic)
                    );
                }
            }
            if self.publisher.is_none() && !cancelled.load(Ordering::Acquire) {
                self.publisher = Some(super::publisher::spawn(
                    drive.clone(),
                    cancelled.clone(),
                    self.interval,
                ));
            }
        }
        if self.uploader.is_none() && !cancelled.load(Ordering::Acquire) {
            self.uploader = Some(super::upload_worker::spawn(
                drive.clone(),
                cancelled.clone(),
                self.interval,
            ));
        }
        self.poll_pull(drive, cancelled)
    }

    /// Starts whichever worker is due; `report` refreshes and publishes capacity.
    pub(super) fn poll(
        &mut self,
        drive: &Arc<VirtualDrive>,
        report: &Arc<dyn Fn() + Send + Sync>,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<()> {
        self.poll_sync(drive, cancelled)?;
        self.capacity.poll(|| {
            let (report, cancelled) = (report.clone(), cancelled.clone());
            // Quota is optional for reads and must never block the control loop.
            std::thread::spawn(move || {
                if !cancelled.load(Ordering::Acquire) {
                    report();
                }
            })
        })?;
        self.keepalive.poll(|| {
            let (drive, cancelled) = (drive.clone(), cancelled.clone());
            std::thread::spawn(move || {
                if !cancelled.load(Ordering::Acquire) {
                    let kept = crate::provider::keepalive::run_due(
                        &drive.rclone,
                        &drive.policy.remotes,
                        &cancelled,
                    );
                    if kept > 0 {
                        println!("Kept {kept} idle cloud account(s) alive");
                    }
                }
            })
        })?;
        self.compaction.poll(|| {
            let (drive, cancelled) = (drive.clone(), cancelled.clone());
            std::thread::spawn(move || {
                if !cancelled.load(Ordering::Acquire) {
                    compact(&drive);
                }
            })
        })?;
        if drive.pool_sync_roots.is_empty() {
            return Ok(());
        }
        self.cleanup.poll(|| {
            let (drive, cancelled) = (drive.clone(), cancelled.clone());
            std::thread::spawn(move || {
                if !cancelled.load(Ordering::Acquire) {
                    cleanup(&drive, cancelled);
                }
            })
        })?;
        self.history.poll(|| {
            let (drive, cancelled) = (drive.clone(), cancelled.clone());
            let local_copy = self.local_copy.clone();
            std::thread::spawn(move || {
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                match crate::drive_history::dispatch::serve_mount_with_copy(
                    &drive,
                    local_copy.as_ref(),
                    &cancelled,
                ) {
                    Ok(0) => {}
                    Ok(n) => println!("Answered {n} drive history request(s)"),
                    Err(e) => eprintln!("Drive history request failed: {e:#}"),
                }
            })
        })
    }
    /// Waits for running workers (after cancellation was requested).
    pub(super) fn join(mut self, drive: &VirtualDrive) -> Result<()> {
        // The uploader may be waiting for a wake-up; it sees the cancellation.
        drive.upload.notify();
        drive.publish.notify();
        if let Some(job) = self.publisher.take() {
            if let Err(panic) = job.join() {
                eprintln!(
                    "Background metadata publication failed ({}).",
                    panic_text(&*panic)
                );
            }
        }
        let upload = match self.uploader.take() {
            Some(job) => job
                .join()
                .map_err(|_| anyhow!("background upload panicked; local data retained")),
            None => Ok(()),
        };
        let sync = self.pull.join().and(upload);
        let capacity = self.capacity.join();
        let compaction = self.compaction.join();
        let keepalive = self.keepalive.join();
        let history = self.history.join();
        let cleanup = self.cleanup.join();
        let reclaim = self.reclaim_spool.join();
        sync.and(capacity)
            .and(compaction)
            .and(keepalive)
            .and(history)
            .and(cleanup)
            .and(reclaim)
    }
}

/// Run on startup and periodically, without waiting for remote publication.
fn reclaim_spool(drive: &VirtualDrive, cancelled: &AtomicBool) {
    match drive.reclaim_committed_spool(cancelled) {
        Ok(0) => {}
        Ok(bytes) => println!("Reclaimed committed local spool: {bytes} bytes"),
        Err(error) => eprintln!("Committed spool cleanup pending: {error:#}"),
    }
}

#[cfg(test)]
#[test]
fn mounted_reclaim_runs_while_remote_publication_is_locked() {
    use super::spool::tests::{commit, write};
    let dir = tempfile::tempdir().unwrap();
    let drive = Arc::new(super::virtual_drive::fixture(dir.path()));
    let uploaded = write(&drive, b"uploaded");
    commit(&drive, &uploaded);
    let cancelled = Arc::new(AtomicBool::new(false));
    let mut maintenance = Maintenance::new(Duration::from_secs(30));
    let publishing = drive.publish_gate.lock().unwrap();
    let report: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    maintenance.poll(&drive, &report, &cancelled).unwrap();
    let job = maintenance
        .reclaim_spool
        .job
        .take()
        .expect("startup reclaim");
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let waiter = std::thread::spawn(move || {
        let _ = tx.send(job.join().is_ok());
    });
    let reclaimed_before_publication = rx.recv_timeout(Duration::from_secs(5));
    cancelled.store(true, Ordering::Release);
    drop(publishing);
    waiter.join().unwrap();
    maintenance.join(&drive).unwrap();
    assert_eq!(reclaimed_before_publication, Ok(true));
    assert!(!drive.spool_path(&uploaded).exists());
}

/// One automatic drive cleanup pass; never fails the mount (errors and
/// postponements are only logged; the next pass retries).
fn cleanup(drive: &VirtualDrive, cancelled: Arc<AtomicBool>) {
    match crate::drive_history::cleanup::auto(drive, cancelled) {
        None => {}
        Some(Err(e)) => eprintln!("Drive cleanup pending: {e:#}"),
        Some(Ok(report)) => {
            if let Some(line) = crate::drive_history::cleanup::log_line(&report) {
                eprintln!("{line}");
            }
        }
    }
}

/// One automatic compaction pass; never fails the mount.
fn compact(drive: &VirtualDrive) {
    let result = drive.compact_metadata();
    let now = crate::storage::rclone::traffic::now_unix();
    crate::monitor::runtime::note_metadata(super::metadata_pool::growth_alert(
        &drive.pool,
        &result,
        now,
    ));
    match result {
        Err(e) => eprintln!("Metadata compaction pending: {e:#}"),
        Ok(Some(report)) if report.checkpoint.is_some() || report.deleted > 0 => eprintln!(
            "Metadata compaction: {} records checkpointed, {} covered records deleted",
            report.checkpointed_records, report.deleted
        ),
        Ok(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_pull_does_not_spawn_advance_or_count_a_failure() {
        use crate::monitor::reception::{Cause, Issue};
        let dir = tempfile::tempdir().unwrap();
        let drive = Arc::new(crate::mount::virtual_drive::fixture(dir.path()));
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut maintenance = Maintenance::new(Duration::ZERO);
        drive.reception.begin().finish(false, BTreeSet::from([
            Issue::unlocated(Cause::RequestLimit),
        ]));
        let before = maintenance.pull.last;
        for _ in 0..3 {
            maintenance.poll_pull(&drive, &cancelled).unwrap();
            assert!(maintenance.pull.job.is_none());
            assert_eq!(maintenance.pull.last, before);
        }
        let status = drive.reception.snapshot(0).unwrap();
        assert_eq!(status.failure.unwrap().consecutive, 1);
        assert!(status.last_success_unix.is_none());
        cancelled.store(true, Ordering::Release);
        maintenance.poll_pull(&drive, &cancelled).unwrap();
        maintenance.join(&drive).unwrap();
    }

    #[test]
    fn read_only_pull_retries_on_schedule_and_respects_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let mut drive = Arc::new(crate::mount::virtual_drive::fixture(dir.path()));
        // Invalid syntax fails before any transport operation. Empty roots on
        // the same fixture then give us a successful, entirely local retry.
        Arc::get_mut(&mut drive).unwrap().pool_sync_roots = vec!["invalid".into()];
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut maintenance = Maintenance::new(Duration::from_secs(3600));
        let error = maintenance.pull_error.clone();
        maintenance.poll_pull(&drive, &cancelled).unwrap();
        assert!(maintenance.pull.job.is_none(), "already pulled at startup");

        // Advance to the first deadline without sleeping.
        maintenance.pull.last = None;
        maintenance.poll_pull(&drive, &cancelled).unwrap();
        maintenance.pull.join().unwrap();
        assert!(error.lock().unwrap().is_some());
        Arc::get_mut(&mut drive).unwrap().pool_sync_roots.clear();
        maintenance.poll_pull(&drive, &cancelled).unwrap();
        assert!(maintenance.pull.job.is_none(), "no busy retry on failure");

        maintenance.pull.interval = Duration::ZERO;
        maintenance.poll_pull(&drive, &cancelled).unwrap();
        maintenance.pull.join().unwrap();
        assert!(error.lock().unwrap().is_none(), "retry succeeded");

        Arc::get_mut(&mut drive).unwrap().pool_sync_roots = vec!["invalid".into()];
        cancelled.store(true, Ordering::Release);
        maintenance.poll_pull(&drive, &cancelled).unwrap();
        maintenance.join(&drive).unwrap();
        assert!(
            error.lock().unwrap().is_none(),
            "cancelled pull did not run"
        );
    }

    #[test]
    fn read_only_pull_leaves_spool_and_other_workers_alone() {
        use crate::mount::spool::tests::{commit, write};
        let dir = tempfile::tempdir().unwrap();
        let drive = Arc::new(crate::mount::virtual_drive::fixture(dir.path()));
        let committed = write(&drive, b"committed");
        commit(&drive, &committed);
        let pending = write(&drive, b"pending");
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut maintenance = Maintenance::new(Duration::ZERO);
        maintenance.compaction = Periodic::new(Duration::ZERO);
        maintenance.cleanup = Periodic::new(Duration::ZERO);
        maintenance.poll_pull(&drive, &cancelled).unwrap();
        assert!(maintenance.pull.job.is_some());
        maintenance.pull.join().unwrap();
        assert!(maintenance.pull_error.lock().unwrap().is_none());
        assert!(maintenance.uploader.is_none() && maintenance.publisher.is_none());
        for other in [
            &maintenance.capacity,
            &maintenance.compaction,
            &maintenance.keepalive,
            &maintenance.history,
            &maintenance.cleanup,
            &maintenance.reclaim_spool,
        ] {
            assert!(other.due() && other.job.is_none() && other.last.is_none());
        }
        cancelled.store(true, Ordering::Release);
        maintenance.join(&drive).unwrap();
        assert_eq!(drive.state.lock().unwrap().pending[0].id, pending.id);
        assert_eq!(fs::read(drive.spool_path(&pending)).unwrap(), b"pending");
        assert_eq!(
            fs::read(drive.spool_path(&committed)).unwrap(),
            b"committed"
        );
    }

    #[test]
    fn capacity_refresh_stays_inside_the_snapshot_lifetime() {
        assert_eq!(
            Maintenance::new(Duration::from_secs(30)).capacity.interval,
            Duration::from_secs(30)
        );
        assert_eq!(
            Maintenance::new(Duration::from_secs(3600))
                .capacity
                .interval,
            CAPACITY_INTERVAL_MAX
        );
        let pull = Maintenance::new(Duration::from_secs(3600)).pull;
        assert_eq!(pull.interval, Duration::from_secs(3600));
        assert!(!pull.due(), "the mount pulled before it became ready");
        // Cleanup runs daily, the first pass half an hour after the start.
        let cleanup = &Maintenance::new(Duration::from_secs(30)).cleanup;
        assert_eq!(
            (cleanup.interval, cleanup.first, cleanup.last),
            (CLEANUP_INTERVAL, CLEANUP_FIRST, None)
        );
        assert!(!cleanup.due());
        let mut started = Periodic::first_after(Duration::ZERO, CLEANUP_INTERVAL);
        assert!(started.due());
        started.last = Some(Instant::now());
        assert!(!started.due(), "then it waits a day");
        // Compaction never runs at mount start; it waits one interval.
        assert!(Maintenance::new(Duration::from_secs(30))
            .compaction
            .last
            .is_some());
    }

    #[test]
    fn a_long_sync_does_not_hold_back_capacity_reports() {
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let reports = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut sync = Periodic::new(Duration::from_millis(1));
        let mut capacity = Periodic::new(Duration::from_millis(1));
        sync.poll(|| {
            std::thread::spawn(move || {
                let _ = blocked.recv();
            })
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while reports.load(Ordering::SeqCst) < 3 && Instant::now() < deadline {
            let counter = reports.clone();
            capacity
                .poll(|| {
                    std::thread::spawn(move || {
                        counter.fetch_add(1, Ordering::SeqCst);
                    })
                })
                .unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            reports.load(Ordering::SeqCst) >= 3,
            "capacity kept refreshing"
        );
        assert!(
            sync.job.as_ref().is_some_and(|j| !j.is_finished()),
            "the long sync is still running"
        );
        release.send(()).unwrap();
        sync.join().unwrap();
        capacity.join().unwrap();
    }
}
