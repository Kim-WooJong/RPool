//! One query slot: the running job, the last success and the last failure.
//! A new run never erases the previous success, so a failed refresh keeps the
//! older evidence on screen with its age.

use super::request::Key;
use super::runner::{Failure, Job};
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use eframe::egui;
use std::time::Duration;

pub(super) struct Stored<T> {
    pub key: Key,
    pub finished_unix: u64,
    pub data: T,
}

pub(super) struct StoredErr {
    pub key: Key,
    pub finished_unix: u64,
    pub failure: Failure,
}

pub(super) struct Slot<T> {
    running: Option<(Key, Job<T>)>,
    ok: Option<Stored<T>>,
    err: Option<StoredErr>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self { running: None, ok: None, err: None }
    }
}

impl<T> Slot<T> {
    pub(super) fn running(&self) -> bool {
        self.running.is_some()
    }

    pub(super) fn elapsed(&self) -> Option<Duration> {
        self.running.as_ref().map(|(_, job)| job.elapsed())
    }

    pub(super) fn cancel(&self) {
        if let Some((_, job)) = &self.running {
            job.cancel();
        }
    }

    pub(super) fn ok(&self) -> Option<&Stored<T>> {
        self.ok.as_ref()
    }

    pub(super) fn err(&self) -> Option<&StoredErr> {
        self.err.as_ref()
    }

    /// Starts tracking a job. Ignored while another one runs.
    pub(super) fn start(&mut self, key: Key, job: Job<T>) {
        if self.running.is_none() {
            self.running = Some((key, job));
        }
    }

    /// Collects a finished job without blocking. True while one still runs.
    pub(super) fn poll(&mut self) -> bool {
        let polled = match &self.running {
            None => return false,
            Some((_, job)) => job.poll(),
        };
        let Some(done) = polled else {
            return true;
        };
        let Some((key, _job)) = self.running.take() else {
            return false;
        };
        match done.result {
            Ok(data) => {
                self.ok = Some(Stored { key, finished_unix: done.finished_unix, data });
                self.err = None;
            }
            Err(failure) => {
                self.err = Some(StoredErr { key, finished_unix: done.finished_unix, failure });
            }
        }
        false
    }
}

/// Failure banner shared by the result cards.
pub(super) fn show_failure(ui: &mut egui::Ui, err: &StoredErr, now: u64, kept_previous: bool) {
    let (_, color) = theme::error_colors(ui.visuals().dark_mode);
    ui.label(
        egui::RichText::new(trf(
            "The last attempt failed ({age}): {reason}",
            &[
                ("age", &super::text::age(now, err.finished_unix)),
                ("reason", &err.failure.text()),
            ],
        ))
        .color(color),
    );
    if kept_previous {
        theme::hint(ui, tr("The older successful result below is kept for reference."));
    }
}
