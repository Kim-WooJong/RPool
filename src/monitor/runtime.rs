//! The monitor thread of one mount process: registers the mount, samples the
//! traffic counters about once per second into `net-status.json`, appends
//! the per-minute history and cleans everything up on a clean exit.
use super::files::{history_dir, status_path, write_json_atomic};
#[cfg(test)]
use super::model::Backlog;
use super::model::{MountEntry, Publication};
use super::observation::{self, ObserveFn, Observed};
use super::sampler::{PendingItem, Sampler};
use super::{history, registry};
use crate::storage::rclone::traffic;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Sampling interval of the monitor thread.
const TICK: Duration = Duration::from_secs(1);
/// Stop-flag polling step while waiting for the next tick.
const STEP: Duration = Duration::from_millis(100);
/// Seconds between history prunes.
const PRUNE_EVERY: u64 = 3600;
/// Seconds between retries of the backend type lookup.
const BACKEND_RETRY: u64 = 60;

/// Last successful uploader pass in this process (0 = never).
static LAST_SYNC: AtomicU64 = AtomicU64::new(0);

/// A successful pass may only have woken the asynchronous publisher.
pub(crate) fn note_sync() {
    LAST_SYNC.fetch_max(traffic::now_unix(), Ordering::Relaxed);
}
/// Last uploader pass, or `None` before the first one.
fn last_sync() -> Option<u64> {
    Some(LAST_SYNC.load(Ordering::Relaxed)).filter(|at| *at != 0)
}

/// Latest metadata-compaction alert of this process's mount (`None`: fine).
static METADATA_ALERT: std::sync::Mutex<Option<super::model::Alert>> = std::sync::Mutex::new(None);

/// Records the outcome of the mount's last metadata compaction pass.
pub(crate) fn note_metadata(alert: Option<super::model::Alert>) {
    if let Ok(mut current) = METADATA_ALERT.lock() {
        // Keep the first time a still-present condition was seen.
        *current = match (current.take(), alert) {
            (Some(old), Some(mut new)) if old.kind == new.kind => {
                new.since_unix = old.since_unix;
                Some(new)
            }
            (_, alert) => alert,
        };
    }
}
/// Current metadata-compaction alert, if any.
fn metadata_alert() -> Option<super::model::Alert> {
    METADATA_ALERT.lock().ok().and_then(|a| a.clone())
}

/// A single observation. Failure must never issue an empty-queue sample.
/// Cannot say "busy"; the mount uses [`ObserveFn`] instead.
#[cfg(test)]
pub(crate) type QueueFn = Box<dyn FnMut() -> Option<(Vec<PendingItem>, Backlog)> + Send>;

/// What a mount tells its monitor.
pub(crate) struct Spec {
    /// Bound to exactly this drive, never a process-global aggregate.
    pub performance: Option<Arc<super::performance::Meter>>,
    /// Separate from the cached queue: a pull may fail without changing any files.
    pub reception: Option<(Arc<super::reception::Tracker>, u64)>,
    /// Hash of the optional GUI control path, never the path itself.
    pub control_key: Option<String>,
    /// Pool name.
    pub pool: String,
    /// Workspace folder (status and history live under `.rpool/`).
    pub workspace: PathBuf,
    /// Drive letter or mount path.
    pub mountpoint: String,
    /// `fuse`, `winfsp` or `dav`.
    pub frontend: String,
    /// Pool remote addresses, as in the pool definition.
    pub remotes: Vec<String>,
    /// rclone binary path (for backend type lookup).
    pub rclone: String,
}

/// Running monitor; stops, writes the last history and removes the status
/// file and registry entry when dropped.
pub(crate) struct MountMonitor {
    /// Set to ask the thread to stop.
    stop: Arc<AtomicBool>,
    /// Monitor thread; `None` when it could not be spawned.
    thread: Option<JoinHandle<()>>,
    /// Status file removed on drop.
    status: PathBuf,
    /// Busy note removed on drop (see `observation`).
    busy: PathBuf,
    /// Registry entry file removed on drop; `None` when registration failed.
    entry: Option<PathBuf>,
}

impl MountMonitor {
    pub(crate) fn registry_id(&self) -> Option<&str> {
        self.entry.as_ref()?.file_stem()?.to_str()
    }

    /// Starts the monitor. Monitoring problems never fail the mount; they
    /// are reported on stderr.
    pub(crate) fn start(spec: Spec, observe: ObserveFn) -> Self {
        let started = traffic::now_unix();
        let workspace = std::path::absolute(&spec.workspace).unwrap_or(spec.workspace.clone());
        let entry = MountEntry {
            id: registry::new_id(),
            pool: spec.pool.clone(),
            workspace: workspace.to_string_lossy().into_owned(),
            mountpoint: spec.mountpoint.clone(),
            frontend: spec.frontend.clone(),
            pid: std::process::id(),
            started_unix: started,
            process_identity: registry::own_process_identity(),
        };
        let entry = match registry::registry_dir().and_then(|dir| registry::register(&dir, &entry))
        {
            Ok(path) => Some(path),
            Err(error) => {
                eprintln!("Mount monitor registration unavailable: {error:#}");
                None
            }
        };
        Self::start_with_observed(spec, workspace, started, observe, entry, TICK)
    }

    /// `start_with_observed` for an observer that cannot report `Busy`.
    #[cfg(test)]
    pub(crate) fn start_with(
        spec: Spec,
        workspace: PathBuf,
        started: u64,
        queue: QueueFn,
        entry: Option<PathBuf>,
        tick: Duration,
    ) -> Self {
        Self::start_with_observed(
            spec,
            workspace,
            started,
            observation::from_queue(queue),
            entry,
            tick,
        )
    }

    /// Spawns the monitor thread with an explicit registry entry and tick
    /// (used by `start` and by tests).
    pub(crate) fn start_with_observed(
        spec: Spec,
        workspace: PathBuf,
        started: u64,
        observe: ObserveFn,
        entry: Option<PathBuf>,
        tick: Duration,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let status = status_path(&workspace);
        let busy = observation::busy_path(&workspace);
        let flag = stop.clone();
        let mount_id = entry
            .as_deref()
            .and_then(Path::file_stem)
            .and_then(|id| id.to_str())
            .map(str::to_owned);
        if let (Some(_), Some((tracker, _))) = (&mount_id, &spec.reception) {
            super::phase::bind(tracker);
        }
        let thread = std::thread::Builder::new()
            .name("rpool-monitor".into())
            .spawn(move || run_observed(spec, &workspace, started, observe, &flag, tick, mount_id))
            .map_err(|error| eprintln!("Mount monitor unavailable: {error}"))
            .ok();
        Self {
            stop,
            thread,
            status,
            busy,
            entry,
        }
    }
}

impl Drop for MountMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.status);
        let _ = std::fs::remove_file(&self.busy);
        if let Some(entry) = &self.entry {
            let _ = std::fs::remove_file(entry);
        }
    }
}

/// Bottom backend type of each remote from `rclone config dump` (20 s
/// deadline); `None` when the dump fails.
fn backends(rclone: &str, remotes: &[String]) -> Option<Vec<Option<String>>> {
    use crate::storage::traits::OperationContext;
    let context = crate::storage::rclone::RcloneContext::inherited(rclone);
    let ctx = OperationContext::with_deadline(std::time::Instant::now() + Duration::from_secs(20));
    let config = context.config_dump(&ctx).ok()?;
    Some(
        remotes
            .iter()
            .map(|remote| crate::speedtest::backend_type(&config, remote))
            .collect(),
    )
}

/// Modification time of `path`, Unix seconds.
fn mtime(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// Test adapter for observers that can only be ready or unavailable.
#[cfg(test)]
fn run(
    spec: Spec,
    workspace: &Path,
    started: u64,
    queue: QueueFn,
    stop: &AtomicBool,
    tick: Duration,
    mount_id: Option<String>,
) {
    run_observed(
        spec,
        workspace,
        started,
        observation::from_queue(queue),
        stop,
        tick,
        mount_id,
    );
}

/// Monitor loop: per tick, samples traffic and queue, writes the status file
/// and history, prunes old history hourly; flushes history on stop.
///
/// A busy namespace (a long writer holds its lock) is not a sample: the
/// status file is left exactly as the last valid tick wrote it, so it ages
/// and fails closed for every reader, a side note says why, and traffic
/// history keeps accumulating. Only a poisoned namespace ends the loop.
fn run_observed(
    spec: Spec,
    workspace: &Path,
    started: u64,
    mut observe: ObserveFn,
    stop: &AtomicBool,
    tick: Duration,
    mount_id: Option<String>,
) {
    let mut sampler = Sampler::new(&spec.pool, spec.remotes.clone(), started);
    let status = status_path(workspace);
    let history = history_dir(workspace);
    let mut next_prune = 0;
    let mut next_backends = 0;
    let mut reported = false;
    // The last queue actually read. While busy it only keeps the sampler's
    // clocks (first sighting, stall alert) going; it is never published.
    let mut held: Vec<PendingItem> = Vec::new();
    // `updated_unix` of the newest status this run wrote successfully.
    let mut published: Option<u64> = None;
    // Start of the current uninterrupted busy period.
    let mut busy_since: Option<u64> = None;
    loop {
        let now = traffic::now_unix();
        if !sampler.has_backends() && now >= next_backends {
            if let Some(found) = backends(&spec.rclone, sampler.remotes()) {
                sampler.set_backends(found);
            }
            next_backends = now + BACKEND_RETRY;
        }
        let counters: Vec<_> = sampler
            .remotes()
            .iter()
            .map(|remote| traffic::snapshot_at(remote, now))
            .collect();
        let result = match observe() {
            Observed::Unavailable => {
                // A poisoned namespace is not a transient empty queue. Stop sampling
                // and invalidate this transient observation, not the durable state.
                let _ = write_json_atomic(&status, &Option::<()>::None);
                observation::clear_busy(workspace);
                let _ = history::append(&history, &sampler.flush());
                eprintln!("Mount status unavailable: cannot sample the local namespace");
                break;
            }
            Observed::Busy => {
                let since = *busy_since.get_or_insert(now);
                let (_, points) = sampler.sample(now, &counters, &held, last_sync(), mtime);
                let noted = match &mount_id {
                    Some(id) => observation::note_busy(workspace, id, now, since, published),
                    None => Ok(()),
                };
                noted.and(history::append(&history, &points))
            }
            Observed::Ready(pending, unpublished) => {
                let (mut net, points) =
                    sampler.sample(now, &counters, &pending, last_sync(), mtime);
                net.publication = mount_id.as_ref().map(|id| Publication {
                    mount_id: id.clone(),
                    control_key: spec.control_key.clone(),
                    unpublished,
                });
                if net.publication.is_some() {
                    net.performance = spec.performance.as_ref().map(|meter| meter.snapshot());
                    net.reception = spec.reception.as_ref().and_then(|(tracker, interval)| tracker.snapshot(*interval));
                    net.phase_timing = spec.reception.as_ref()
                        .and_then(|(tracker, _)| super::phase::meter(tracker))
                        .map(|meter| meter.snapshot());
                }
                net.alerts.extend(metadata_alert());
                net.alerts
                    .extend(super::upload_limit::current(now, sampler.remotes()));
                let mut result = write_json_atomic(&status, &net);
                if result.is_ok() {
                    published = Some(now);
                    result = history::append(&history, &points);
                }
                // Status first, note second: a reader never sees "busy" next to
                // a newer status, and a missing note never hides a held sample.
                if busy_since.take().is_some() {
                    observation::clear_busy(workspace);
                }
                held = pending;
                result
            }
        };
        if now >= next_prune {
            let _ = history::prune(&history, now);
            next_prune = now + PRUNE_EVERY;
        }
        match result {
            Err(error) if !reported => {
                eprintln!("Mount monitor status write failed: {error}");
                reported = true;
            }
            Ok(()) => reported = false,
            Err(_) => {}
        }
        let mut waited = Duration::ZERO;
        while waited < tick {
            if stop.load(Ordering::Acquire) {
                let _ = history::append(&history, &sampler.flush());
                return;
            }
            std::thread::sleep(STEP.min(tick));
            waited += STEP.min(tick);
        }
    }
}

#[cfg(test)]
mod busy_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::files::read_status_at;
    use std::sync::Mutex;

    #[test]
    fn monitor_thread_writes_status_with_queue_and_cleans_up() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().to_path_buf();
        std::fs::create_dir_all(workspace.join(".rpool")).unwrap();
        let entry = root.path().join("entry.json");
        std::fs::write(&entry, b"{}").unwrap();
        let remote = "monitor-runtime-test:";
        let pending = Arc::new(Mutex::new(vec![PendingItem {
            id: "i".into(),
            path: "queued.bin".into(),
            operation: crate::monitor::model::QueueOperation::Write,
            size: 42,
            spool: None,
        }]));
        let shared = pending.clone();
        let op = traffic::Op::begin(Some("monitor-runtime-test"), traffic::Direction::Upload);
        op.sent(1234);
        op.acked(1234);
        op.finish(&Ok::<(), crate::storage::error::StorageError>(()));
        let monitor = MountMonitor::start_with(
            Spec {
                performance: None,
                reception: None,
                control_key: Some("session-key".into()),
                pool: "p".into(),
                workspace: workspace.clone(),
                mountpoint: "/mnt".into(),
                frontend: "dav".into(),
                remotes: vec![remote.into(), "monitor-runtime-idle:".into()],
                rclone: "/nonexistent/rclone".into(),
            },
            workspace.clone(),
            traffic::now_unix(),
            Box::new(move || {
                Some((
                    shared.lock().unwrap().clone(),
                    Backlog {
                        file_changes: 1,
                        folder_changes: 2,
                    },
                ))
            }),
            Some(entry.clone()),
            Duration::from_millis(50),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = read_status_at(&workspace, traffic::now_unix()) {
                if status.queue.pending_files == 0 {
                    break status;
                }
                assert_eq!(status.queue.pending_bytes, 42);
                pending.lock().unwrap().clear();
            }
            assert!(std::time::Instant::now() < deadline, "no status written");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.pool, "p");
        let publication = status.publication.as_ref().unwrap();
        assert_eq!(publication.mount_id, "entry");
        assert_eq!(publication.control_key.as_deref(), Some("session-key"));
        assert_eq!(publication.unpublished.file_changes, 1);
        assert_eq!(publication.unpublished.folder_changes, 2);
        assert_eq!(status.remotes.len(), 2);
        assert_eq!(status.remotes[0].sent_bytes, 1234);
        assert_eq!(status.remotes[0].acked_bytes, 1234);
        assert_eq!(status.remotes[0].ok_ops, 1);
        assert_eq!(status.remotes[1].ok_ops, 0);
        assert_eq!(status.remotes[0].backend, None);
        drop(monitor);
        assert!(!status_path(&workspace).exists());
        assert!(!entry.exists());
        // The unfinished minute was written on stop.
        let points = history::load(&history_dir(&workspace), 0);
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].remote, remote);
    }

    #[test]
    fn sampling_failure_invalidates_the_previous_status_instead_of_reporting_zero() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().to_path_buf();
        std::fs::create_dir_all(workspace.join(".rpool")).unwrap();
        let entry = MountEntry {
            id: "a1".into(),
            pool: "p".into(),
            workspace: workspace.display().to_string(),
            mountpoint: "/test".into(),
            frontend: "dav".into(),
            pid: 42,
            started_unix: traffic::now_unix(),
            process_identity: None,
        };
        let mut calls = 0;
        let observed = entry.clone();
        let queue: QueueFn = Box::new(move || {
            calls += 1;
            if calls == 1 {
                return Some((
                    vec![],
                    Backlog {
                        file_changes: 1,
                        folder_changes: 0,
                    },
                ));
            }
            let live = crate::monitor::read_status(&observed).unwrap();
            assert_eq!(live.publication.unwrap().unpublished.file_changes, 1);
            None
        });
        run(
            Spec {
                performance: None,
                reception: None,
                control_key: None,
                pool: entry.pool.clone(),
                workspace: workspace.clone(),
                mountpoint: entry.mountpoint.clone(),
                frontend: entry.frontend.clone(),
                remotes: vec![],
                rclone: "/nonexistent/rclone".into(),
            },
            &workspace,
            entry.started_unix,
            queue,
            &AtomicBool::new(false),
            Duration::ZERO,
            Some(entry.id.clone()),
        );
        assert_eq!(std::fs::read(status_path(&workspace)).unwrap(), b"null");
        assert!(crate::monitor::read_status(&entry).is_none());
    }

    #[test]
    fn metadata_alert_keeps_its_first_time_and_clears() {
        let alert = |since| crate::monitor::model::Alert {
            kind: crate::monitor::model::AlertKind::MetadataGrowing,
            remote: None,
            since_unix: since,
            message: "growing".into(),
        };
        note_metadata(Some(alert(100)));
        note_metadata(Some(alert(200)));
        assert_eq!(metadata_alert().unwrap().since_unix, 100);
        note_metadata(None);
        assert!(metadata_alert().is_none());
    }

    #[test]
    fn note_sync_is_reported() {
        note_sync();
        assert!(last_sync().is_some());
    }
}
