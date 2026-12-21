//! One shard download, shared by all its readers. A cancelled waiter does
//! not cancel a download belonging to a different reader.
use super::index::Admission;
use crate::prelude::*;
use crate::storage::reader::check_read_context;
use crate::storage::traits::OperationContext;
use std::sync::Condvar;
use std::time::Duration;

#[derive(Clone)]
pub(super) enum Outcome {
    Published,
    Failed { message: String, cause: Option<crate::storage::error::StorageError>, retry: bool },
}

#[derive(Default)]
struct Progress {
    partial: Option<Arc<File>>,
    written: u64,
    /// Earliest prefix a sleeper needs. No per-reader queue: after a wake,
    /// readers still waiting for a longer prefix arm the next threshold.
    wake_at: Option<u64>,
    served: bool,
    closed: bool,
    outcome: Option<Outcome>,
}

pub(super) struct Flight {
    pub(super) mode: Admission,
    /// Count speculative bytes from registration, before disk reservation.
    pub(super) size: u64,
    /// Only verified publication is shareable across sources and revisions.
    pub(super) source: blake3::Hash,
    progress: Mutex<Progress>,
    changed: Condvar,
}

pub(super) enum Ready {
    Done(Outcome),
    Prefix(Arc<File>),
}

impl Flight {
    pub(super) fn new(mode: Admission, size: u64, source: blake3::Hash) -> Self {
        Self {
            mode, size, source,
            progress: Mutex::new(Progress::default()),
            changed: Condvar::new(),
        }
    }

    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn stream_to(&self, partial: File) {
        let mut p = self.progress();
        p.partial = Some(Arc::new(partial));
        p.written = 0;
    }

    pub(super) fn advance(&self, bytes: u64) {
        let mut p = self.progress();
        p.written += bytes;
        if p.wake_at.is_some_and(|end| p.written >= end) {
            p.wake_at = None;
            drop(p);
            self.changed.notify_all();
        }
    }

    /// Stop unverified serving even if group reconstruction is still running.
    pub(super) fn stop_stream(&self) -> bool {
        let mut p = self.progress();
        p.partial = None;
        p.written = 0;
        p.closed = true;
        p.served
    }

    pub(super) fn closed(&self) -> bool {
        self.progress().closed
    }

    pub(super) fn written(&self) -> u64 {
        self.progress().written
    }

    pub(super) fn try_mark_served(&self) -> bool {
        let mut p = self.progress();
        if p.closed {
            return false;
        }
        p.served = true;
        true
    }

    pub(super) fn finish(&self, outcome: Outcome) {
        let mut p = self.progress();
        p.partial = None;
        p.closed = true;
        p.outcome = Some(outcome);
        drop(p);
        self.changed.notify_all();
    }

    pub(super) fn wait(&self, end: u64, early: bool, context: &OperationContext) -> Result<Ready> {
        let mut p = self.progress();
        loop {
            check_read_context(context)?;
            if let Some(outcome) = &p.outcome {
                return Ok(Ready::Done(outcome.clone()));
            }
            if early && p.written >= end {
                if let Some(file) = p.partial.as_ref().map(Arc::clone) {
                    p.served = true;
                    return Ok(Ready::Prefix(file));
                }
            }
            if early && !p.closed && p.written < end {
                // A cancelled waiter may leave one harmless early wake.
                p.wake_at = Some(p.wake_at.map_or(end, |old| old.min(end)));
            }
            p = self.changed.wait_timeout(p, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// Publish progress only after the corresponding file writes complete.
pub(super) struct ProgressSink<'a> {
    pub(super) file: &'a mut File,
    pub(super) flight: &'a Flight,
}
impl Write for ProgressSink<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.file.write_all(bytes)?;
        self.flight.advance(bytes.len() as u64);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}
