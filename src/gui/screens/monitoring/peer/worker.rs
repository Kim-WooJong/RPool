//! The one background thread per operation. The UI thread never reads the key
//! file or the workspace. The thread cannot be cancelled once started; the UI
//! only detaches from its result. The underlying error is dropped unread, so
//! no message of it can reach the screen or a log.
use crate::peer::{Request, ResultView};
use eframe::egui;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// How an operation ended.
pub(super) enum Outcome {
    /// Finished with a result.
    Done(Box<ResultView>),
    /// Finished and refused or failed; no details are kept.
    Failed,
    /// The thread ended without reporting; the outcome is unknown.
    Lost,
}

/// A started operation.
pub(super) struct Job {
    rx: Receiver<Outcome>,
    started: Instant,
}

impl Job {
    /// The outcome once, when finished; never blocks.
    pub(super) fn poll(&self) -> Option<Outcome> {
        match self.rx.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Outcome::Lost),
        }
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

/// Runs `crate::peer::run` on its own thread; `None` if no thread could be
/// started (then nothing ran). `repaint` wakes the UI when the result is ready.
pub(super) fn spawn(request: Request, repaint: Option<egui::Context>) -> Option<Job> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("peer-receipt".to_owned())
        .spawn(move || {
            let mut request = request;
            let outcome = match crate::peer::run(&request) {
                Ok(view) => Outcome::Done(Box::new(view)),
                Err(_) => Outcome::Failed,
            };
            super::wipe_request(&mut request);
            let _ = tx.send(outcome);
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        })
        .ok()?;
    Some(Job {
        rx,
        started: Instant::now(),
    })
}
