//! One background request at a time, shared with the label job through
//! `Panel::busy`. The owner is rechecked on the worker; replies for a revoked
//! view are dropped, but a dispatched removal is always recorded.
use super::job::{check_owner, Wake};
use super::{revert, Panel, Tab};
use crate::collections::organize::{content, undo, Outcome, Problem, Query, Row};
use eframe::egui;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
    Arc,
};
use std::time::{Duration, Instant};

/// Text findings and undo previews expire like a label preview.
pub(super) const LIFETIME: Duration = Duration::from_secs(600);
/// Same bound as a label review; a larger undo preview is not shown.
pub(super) const MAX_ROWS: usize = 64;

pub(super) enum Kind {
    /// `allow_text` is passed only for this exact, explicitly allowed query.
    Inspect(Query),
    /// The local reference being previewed, never logged.
    Preview(String),
    /// Exact reviewed rows retained for the removal receipt.
    Revert {
        reference: String,
        confirm: String,
        rows: Vec<Row>,
    },
}

enum Reply {
    Inspected(content::Report),
    Proposed(undo::Preview),
    /// The reference resolved to rows outside this pool folder; nothing is kept.
    Elsewhere,
    Reverted(Outcome),
    /// Rejected on the worker before the service was called.
    NotSent(Problem),
}

pub(super) struct Task {
    pool: String,
    folder: String,
    requested: Instant,
    kind: Kind,
    cancelled: Arc<AtomicBool>,
    rx: Receiver<Result<Reply, Problem>>,
}

impl Task {
    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

/// Exact, case-sensitive containment below the explicit folder view.
pub(super) fn inside(folder: &str, path: &str) -> bool {
    let folder = folder.trim_matches('/');
    let path = path.trim_start_matches('/');
    !folder.is_empty()
        && path.len() > folder.len() + 1
        && path.starts_with(folder)
        && path.as_bytes()[folder.len()] == b'/'
}

/// Only exact, distinct label removals below this folder are ever displayed.
fn bound(folder: &str, preview: &undo::Preview) -> Result<bool, Problem> {
    let mut numbers = std::collections::BTreeSet::new();
    if preview.id.is_empty() || preview.rows.len() > MAX_ROWS {
        return Err(Problem::Unavailable);
    }
    for row in &preview.rows {
        if row.number == 0
            || !numbers.insert(row.number)
            || row.destination.is_some()
            || row.label.as_deref().is_none_or(str::is_empty)
        {
            return Err(Problem::Unavailable);
        }
    }
    Ok(preview.rows.iter().all(|row| inside(folder, &row.path)))
}

impl Panel {
    /// Spawn one request for the current scope. False if nothing was started.
    pub(super) fn start(&mut self, ctx: &egui::Context, kind: Kind, requested: Instant) -> bool {
        if self.busy() {
            return false;
        }
        let Some(scope) = &self.scope else {
            return false;
        };
        let (tx, rx) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let ctx = ctx.clone();
        let rclone = scope.rclone.clone();
        let stamp = scope.stamp.clone();
        let pool = scope.pool.clone();
        let folder = scope.folder.clone();
        enum Call {
            Inspect(Query),
            Preview(String),
            Revert(String, String, Vec<usize>),
        }
        let call = match &kind {
            Kind::Inspect(q) => Call::Inspect(q.clone()),
            Kind::Preview(r) => Call::Preview(r.clone()),
            Kind::Revert {
                reference,
                confirm,
                rows,
            } => Call::Revert(
                reference.clone(),
                confirm.clone(),
                rows.iter().map(|r| r.number).collect(),
            ),
        };
        let (p, f) = (pool.clone(), folder.clone());
        let spawn = std::thread::Builder::new()
            .name("rpool-organize-side".into())
            .spawn(move || {
                let _wake = Wake(ctx);
                let tx = tx;
                let checked = check_owner(&p, stamp.as_ref()).and_then(|()| {
                    if stop.load(Ordering::Acquire) || requested.elapsed() >= LIFETIME {
                        return Err(Problem::Stale);
                    }
                    Ok(())
                });
                let result = match checked {
                    Err(e) => Ok(Reply::NotSent(e)),
                    Ok(()) => match call {
                        Call::Inspect(q) => {
                            content::inspect(&rclone, &q, true).map(Reply::Inspected)
                        }
                        Call::Preview(r) => undo::preview(&rclone, &p, &r).and_then(|preview| {
                            Ok(if bound(&f, &preview)? {
                                Reply::Proposed(preview)
                            } else {
                                Reply::Elsewhere
                            })
                        }),
                        Call::Revert(r, id, numbers) => {
                            undo::revert(&rclone, &p, &r, &id, &numbers).map(Reply::Reverted)
                        }
                    },
                };
                let _ = tx.send(result);
            });
        if spawn.is_err() {
            return false;
        }
        self.side = Some(Task {
            pool,
            folder,
            requested,
            kind,
            cancelled,
            rx,
        });
        true
    }

    /// Polled with the label job, even off-page.
    pub(super) fn poll_side(&mut self) {
        let result = match self.side.as_ref().map(|t| t.rx.try_recv()) {
            None | Some(Err(TryRecvError::Empty)) => return,
            Some(Err(TryRecvError::Disconnected)) => None,
            Some(Ok(result)) => Some(result),
        };
        let Some(task) = self.side.take() else {
            return;
        };
        if let Kind::Revert { rows, .. } = task.kind {
            // Recorded even after leaving: the service may have removed labels.
            let ended = match result {
                Some(Ok(Reply::Reverted(out))) => revert::Ended::Done(out),
                Some(Ok(Reply::NotSent(e))) => revert::Ended::NotSent(e),
                Some(Err(e)) => revert::Ended::Failed(e),
                Some(Ok(_)) | None => revert::Ended::Lost,
            };
            self.revert.drop_preview();
            self.undone
                .insert(task.pool, revert::Receipt::new(task.folder, rows, ended));
            return;
        }
        let current = self
            .scope
            .as_ref()
            .is_some_and(|s| s.pool == task.pool && s.folder == task.folder);
        if task.cancelled.load(Ordering::Acquire) || !current {
            return;
        }
        match task.kind {
            Kind::Inspect(query) => {
                if self.tab != Tab::Inspect || self.inspect_query().as_ref() != Some(&query) {
                    return;
                }
                match result {
                    Some(Ok(Reply::Inspected(report))) => {
                        self.inspect.found(query, report, task.requested)
                    }
                    Some(Ok(Reply::NotSent(e)) | Err(e)) => self.inspect.problem = Some(e),
                    _ => self.inspect.problem = Some(Problem::Unavailable),
                }
            }
            Kind::Preview(reference) => {
                if self.tab != Tab::Undo || self.revert.input.trim() != reference {
                    return;
                }
                match result {
                    Some(Ok(Reply::Proposed(preview))) => {
                        self.revert.loaded(reference, preview, task.requested)
                    }
                    Some(Ok(Reply::Elsewhere)) => self.revert.issue = Some(revert::Issue::Elsewhere),
                    Some(Ok(Reply::NotSent(e)) | Err(e)) => {
                        self.revert.issue = Some(revert::Issue::Problem(e))
                    }
                    _ => self.revert.issue = Some(revert::Issue::Problem(Problem::Unavailable)),
                }
            }
            Kind::Revert { .. } => (),
        }
    }
}
