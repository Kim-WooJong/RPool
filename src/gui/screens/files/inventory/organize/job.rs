use super::{Panel, Review};
use crate::collections::organize::{self, undo, Insights, Outcome, Plan, Problem, Query, Row};
use crate::drive_history::app_session;
use crate::pool::browse_local::MountedStamp;
use eframe::egui;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
    Arc,
};
use std::time::Instant;

enum Reply {
    Preview(Plan, Insights),
    Applied(Outcome),
    /// A label batch plus its private local undo reference, returned only
    /// for confirmed owned additions. Kept in memory, never logged.
    Recorded(Outcome, Option<String>),
}

pub(super) struct Job {
    query: Query,
    requested: Instant,
    // Only an Apply job retains exact identities, never a Preview job.
    selected: Vec<Row>,
    cancelled: Arc<AtomicBool>,
    rx: Receiver<Result<Reply, Problem>>,
}

impl Job {
    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub(super) struct Receipt {
    pub(super) folder: String,
    pub(super) moving: bool,
    pub(super) selected: Vec<Row>,
    // A disconnected worker cannot establish whether it wrote anything.
    pub(super) result: Option<Result<Outcome, Problem>>,
    // Private, opaque and local to this profile. Only for confirmed additions;
    // shown on an explicit click, dropped when the receipt is acknowledged.
    pub(super) reference: Option<String>,
    pub(super) reveal: bool,
}

#[derive(PartialEq, Eq, Debug)]
pub(super) enum RowState {
    Verified,
    NotAttempted,
    Unknown,
}

impl Receipt {
    pub(super) fn row_state(&self, number: usize) -> RowState {
        match &self.result {
            Some(Ok(out)) if out.uncertain == Some(number) => RowState::Unknown,
            Some(Ok(out)) if out.confirmed.contains(&number) => RowState::Verified,
            Some(Ok(out)) if out.remaining.contains(&number) => RowState::NotAttempted,
            // Apply's typed errors are returned before any item is dispatched.
            Some(Err(_)) => RowState::NotAttempted,
            _ => RowState::Unknown,
        }
    }

    fn forget_verified_batch(&mut self) {
        if let Some(Ok(out)) = &self.result {
            if out.uncertain.is_none()
                && out.remaining.is_empty()
                && self
                    .selected
                    .iter()
                    .all(|r| self.row_state(r.number) == RowState::Verified)
            {
                self.selected.clear();
            }
        }
    }
}

// Wake the GUI even if the worker unwinds before sending a reply.
pub(super) struct Wake(pub(super) egui::Context);

impl Drop for Wake {
    fn drop(&mut self) {
        self.0.request_repaint();
    }
}

// Recheck the live owner on the worker, not just the GUI's last listing.
// The service still has to validate the exact plan/revisions at commit.
pub(super) fn check_owner(pool: &str, stamp: Option<&MountedStamp>) -> Result<(), Problem> {
    let owners = app_session::owners(pool).map_err(|_| Problem::Workspace)?;
    match (owners.as_slice(), stamp) {
        ([], None) => Ok(()),
        ([entry], Some(s)) if entry.pool == pool && s.matches(entry) => Ok(()),
        _ => Err(Problem::Workspace),
    }
}

impl Panel {
    pub(super) fn submit(&mut self, ctx: &egui::Context, apply: bool) {
        if self.busy() {
            return;
        }
        let Some(scope) = &self.scope else {
            return;
        };
        if self.receipts.contains_key(&scope.pool) {
            return;
        }
        let review = self.review.take();
        let Some(query) = self.rules.query(scope) else {
            return;
        };
        let (confirm, selected, requested) = if apply {
            let Some(r) = review else {
                return;
            };
            if !r.armed
                || !r.valid(Some(&query))
                || r.selected.is_empty()
                || r.selected.len() > 64
                || (query.move_to.is_some() && r.selected.len() != 1)
                || !r
                    .selected
                    .iter()
                    .all(|n| r.plan.rows.iter().any(|row| row.number == *n))
            {
                self.problem = Some(Problem::Stale);
                return;
            }
            (
                Some(r.plan.id),
                r.plan
                    .rows
                    .into_iter()
                    .filter(|row| r.selected.contains(&row.number))
                    .collect::<Vec<_>>(),
                r.requested,
            )
        } else {
            (None, Vec::new(), Instant::now())
        };
        let (tx, rx) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let ctx = ctx.clone();
        let q = query.clone();
        let numbers = selected.iter().map(|r| r.number).collect::<Vec<_>>();
        let rclone = scope.rclone.clone();
        let stamp = scope.stamp.clone();
        self.problem = None;
        let spawn = std::thread::Builder::new()
            .name("rpool-organize".into())
            .spawn(move || {
                let _wake = Wake(ctx);
                // Drop the sender before repaint on unwind, too.
                let tx = tx;
                let result = check_owner(&q.pool, stamp.as_ref()).and_then(|()| {
                    if stop.load(Ordering::Acquire) || requested.elapsed().as_secs() >= 600 {
                        return Err(Problem::Stale);
                    }
                    match confirm {
                        None => organize::preview(&rclone, &q).map(|(p, i)| Reply::Preview(p, i)),
                        // Moves (LAB only) are not label additions and have no undo record.
                        Some(id) if q.move_to.is_some() => {
                            organize::apply(&rclone, &q, &id, &numbers).map(Reply::Applied)
                        }
                        Some(id) => undo::apply(&rclone, &q, &id, &numbers)
                            .map(|(out, reference)| Reply::Recorded(out, reference)),
                    }
                });
                let _ = tx.send(result);
            });
        if spawn.is_err() {
            self.problem = Some(Problem::Unavailable);
            return;
        }
        self.job = Some(Job {
            query,
            requested,
            selected,
            cancelled,
            rx,
        });
    }

    /// Polled even off-page. Invalidate the local listing after any attempted move.
    pub(crate) fn poll(&mut self) -> Option<String> {
        // Inspection and undo never change paths; no listing refresh.
        self.poll_side();
        let result = match self.job.as_ref()?.rx.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => None,
            Ok(result) => Some(result),
        };
        let job = self.job.take()?;
        if !job.selected.is_empty() {
            let moving = job.query.move_to.is_some();
            let pool = job.query.pool;
            let (result, reference) = match result {
                Some(Ok(Reply::Applied(outcome))) => (Some(Ok(outcome)), None),
                Some(Ok(Reply::Recorded(outcome, reference))) => {
                    // Never offer an undo for a batch without a confirmed addition.
                    let reference = reference
                        .filter(|r| !moving && !r.is_empty() && !outcome.confirmed.is_empty());
                    (Some(Ok(outcome)), reference)
                }
                Some(Err(e)) => (Some(Err(e)), None),
                _ => (None, None),
            };
            let mut receipt = Receipt {
                folder: job.query.folder,
                moving,
                selected: job.selected,
                result,
                reference,
                reveal: false,
            };
            receipt.forget_verified_batch();
            self.receipts.insert(pool.clone(), receipt);
            // Do not misreport the expected post-move listing refresh as
            // a context failure. The receipt stays visible in Explorer.
            if moving {
                self.leave();
            }
            return moving.then_some(pool);
        }
        if job.cancelled.load(Ordering::Acquire)
            || self
                .scope
                .as_ref()
                .and_then(|s| self.rules.query(s))
                .as_ref()
                != Some(&job.query)
        {
            return None;
        }
        match result {
            Some(Ok(Reply::Preview(plan, insights))) if plan.rows.len() <= 64 => {
                // The same worker-side check protects CLI and Explorer previews.
                self.review = Some(Review {
                    query: job.query,
                    plan,
                    insights,
                    requested: job.requested,
                    selected: Default::default(),
                    armed: false,
                });
            }
            Some(Err(e)) => self.problem = Some(e),
            _ => self.problem = Some(Problem::Unavailable),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(number: usize) -> Row {
        Row {
            number,
            path: format!("Inbox/file-{number}.txt"),
            revision: format!("{number:064x}"),
            size: 10,
            label: Some("Documents".into()),
            destination: None,
            duplicate: false,
        }
    }

    fn pending(selected: Vec<Row>, moving: bool) -> (Panel, mpsc::Sender<Result<Reply, Problem>>) {
        let (tx, rx) = mpsc::channel();
        let panel = Panel {
            job: Some(Job {
                query: Query {
                    pool: "original".into(),
                    folder: "Inbox".into(),
                    move_to: moving.then(|| "Done".into()),
                    ..Default::default()
                },
                requested: Instant::now(),
                selected,
                cancelled: Arc::new(AtomicBool::new(false)),
                rx,
            }),
            ..Default::default()
        };
        (panel, tx)
    }

    #[test]
    fn partial_receipt_preserves_each_selected_identity_and_status() {
        let (mut panel, tx) = pending(vec![row(2), row(4), row(6)], false);
        assert!(tx
            .send(Ok(Reply::Applied(Outcome {
                confirmed: vec![2],
                uncertain: Some(4),
                remaining: vec![6],
                moved: false,
            })))
            .is_ok());
        assert!(panel.poll().is_none());
        let receipt = &panel.receipts["original"];
        assert_eq!(receipt.folder, "Inbox");
        assert_eq!(
            receipt
                .selected
                .iter()
                .map(|r| r.number)
                .collect::<Vec<_>>(),
            [2, 4, 6]
        );
        assert_eq!(receipt.row_state(2), RowState::Verified);
        assert_eq!(receipt.row_state(4), RowState::Unknown);
        assert_eq!(receipt.row_state(6), RowState::NotAttempted);
        let unknown = &receipt.selected[1];
        assert_eq!(unknown.path, "Inbox/file-4.txt");
        assert_eq!(unknown.revision, row(4).revision);
        assert_eq!(unknown.label.as_deref(), Some("Documents"));
    }

    #[test]
    fn disconnect_after_leaving_keeps_move_identity_only_in_original_pool() {
        let selected = Row {
            label: None,
            destination: Some("Done/file-3.txt".into()),
            ..row(3)
        };
        let (mut panel, tx) = pending(vec![selected], true);
        panel.leave();
        drop(tx);
        assert_eq!(panel.poll().as_deref(), Some("original"));
        assert!(!panel.receipts.contains_key("other"));
        let receipt = &panel.receipts["original"];
        assert_eq!(receipt.row_state(3), RowState::Unknown);
        assert_eq!(
            receipt.selected[0].destination.as_deref(),
            Some("Done/file-3.txt")
        );
    }

    #[test]
    fn fully_verified_receipt_does_not_retain_identity() {
        let (mut panel, tx) = pending(vec![row(2)], false);
        assert!(tx
            .send(Ok(Reply::Applied(Outcome {
                confirmed: vec![2],
                uncertain: None,
                remaining: vec![],
                moved: false,
            })))
            .is_ok());
        panel.poll();
        assert!(panel.receipts["original"].selected.is_empty());
    }
}
