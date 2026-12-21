//! One outstanding registry/status snapshot per UI state. Scheduling uses
//! dispatch time, not collection time (the next frame may be a second later).
use super::{MonitorSource, MonitoringState, MountEntry, NetStatus, MOUNTS_EVERY, STATUS_EVERY};
use crate::monitor::files::STATUS_STALE_SECONDS;
use crate::monitor::observation::NamespaceBusy;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_AGE: Duration = Duration::from_secs(STATUS_STALE_SECONDS);

struct Snapshot {
    entries: Option<Vec<MountEntry>>,
    statuses: Vec<(MountEntry, Option<NetStatus>, Option<NamespaceBusy>)>,
}

pub(super) struct Pending {
    started: Instant,
    source: Arc<dyn MonitorSource>,
    base: Vec<MountEntry>,
    pub(super) invalidated: bool,
    result: Receiver<Snapshot>,
}

impl MonitoringState {
    /// The app should keep ticking even before the first mount is discovered.
    pub(crate) fn poll_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn poll_current(&mut self, now: Instant) {
        let fixture = self.source.is_fixture();
        if !fixture {
            // A worker can block on a filesystem, or the UI can resume from
            // sleep. Expire cached data even when no new reply is available.
            let unix = crate::utils::now_unix();
            for mount in &mut self.mounts {
                if mount.busy_seconds(unix).is_none() {
                    mount.namespace_busy = None;
                }
                if mount
                    .status
                    .as_ref()
                    .is_some_and(|s| !s.matches_mount(&mount.entry, unix))
                {
                    mount.status = None;
                }
            }
        }
        if let Some(mut job) = self.pending.take() {
            let expired = now.duration_since(job.started) > MAX_AGE;
            job.invalidated |= !Arc::ptr_eq(&job.source, &self.source)
                || !self.mounts.iter().map(|m| &m.entry).eq(&job.base);
            if expired && !job.invalidated {
                // A slow status read is not evidence that the mount exited.
                // Only a new registry observation may remove a session.
                for mount in &mut self.mounts {
                    mount.status = None;
                    mount.namespace_busy = None;
                }
                job.invalidated = true;
            }
            match job.result.try_recv() {
                Err(TryRecvError::Empty) => {
                    // Even a timed-out job owns the slot until it exits.
                    self.pending = Some(job);
                    return;
                }
                Ok(snapshot) if !job.invalidated => {
                    if let Some(entries) = snapshot.entries {
                        self.reconcile(entries);
                    }
                    let unix = crate::utils::now_unix();
                    for (entry, status, note) in snapshot.statuses {
                        if let Some(mount) = self.mounts.iter_mut().find(|m| m.entry == entry) {
                            mount.record_observation(status, note, unix);
                        }
                    }
                }
                // Keep dispatch timers for backoff if the source panics.
                Ok(_) | Err(TryRecvError::Disconnected) => {}
            }
        }

        let registry = self
            .mounts_read
            .is_none_or(|t| now.duration_since(t) >= MOUNTS_EVERY);
        let statuses = self
            .status_read
            .is_none_or(|t| now.duration_since(t) >= STATUS_EVERY);
        if registry {
            self.mounts_read = Some(now);
        }
        if statuses {
            self.status_read = Some(now);
        }
        if !registry && (!statuses || self.mounts.is_empty()) {
            return;
        }
        if fixture {
            if registry {
                self.replace_entries(self.source.active_mounts(), !statuses);
            }
            if statuses {
                for mount in &mut self.mounts {
                    mount.record(self.source.read_status(&mount.entry));
                }
            }
            return;
        }

        let base: Vec<_> = self.mounts.iter().map(|m| m.entry.clone()).collect();
        let known = base.clone();
        let source = self.source.clone();
        let (send, result) = mpsc::sync_channel(1);
        // No join on drop: a blocked filesystem must not block GUI shutdown.
        let worker = std::thread::Builder::new()
            .name("monitor-read".into())
            .spawn(move || {
                let entries = registry.then(|| source.active_mounts());
                let statuses = entries
                    .as_ref()
                    .unwrap_or(&known)
                    .iter()
                    .filter(|entry| statuses || !known.contains(entry))
                    .map(|entry| (entry.clone(), source.read_status(entry), source.read_busy(entry)))
                    .collect();
                let _ = send.send(Snapshot { entries, statuses });
            });
        if worker.is_ok() {
            self.pending = Some(Pending {
                started: now,
                source: self.source.clone(),
                base,
                invalidated: false,
                result,
            });
        }
    }
}
