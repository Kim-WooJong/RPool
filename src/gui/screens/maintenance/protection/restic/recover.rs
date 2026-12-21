//! Pure state and transitions of the new-PC recovery wizard (R6).
//!
//! The wizard only sequences existing, separately approved Protection center
//! jobs: record verification, R4 `PoolRecover`, then an R2 `Restore`. It holds
//! the verified selection in memory for this session only. Nothing here logs,
//! persists or formats a record, key, ticket or request.

use super::form::exact_id;
use super::{Job, Outcome};
use crate::protection::restic::recovery::{open_record, Verified};
use crate::protection::restic::{
    Action, Data, Problem, Report, Request, Target, LOCAL_WRITES, POOL_WRITES,
};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;

/// The portable facts of a verified record. Deliberately has no `Debug`.
pub(super) struct Selection {
    /// Exact pool label the record was written for.
    pub pool: String,
    /// Full restic snapshot ID.
    pub snapshot: String,
    /// Canonical transfer ticket; never displayed or copied by the wizard.
    pub ticket: String,
    /// RPool index ID bound by the ticket.
    pub archive: String,
}

impl From<Verified> for Selection {
    fn from(v: Verified) -> Self {
        Self {
            pool: v.pool,
            snapshot: v.snapshot,
            ticket: v.ticket,
            archive: v.archive,
        }
    }
}

/// Explicit local inputs. None is ever read from the record or the pool.
#[derive(Default)]
pub(super) struct Inputs {
    /// Trusted restic executable.
    pub executable: Option<PathBuf>,
    /// Independently obtained digest of that executable.
    pub sha256: String,
    /// Protected repository password file.
    pub password_file: Option<PathBuf>,
    /// Protected strict SFTP route file.
    pub routes: Option<PathBuf>,
    /// Existing parent of the NEW recovered repository.
    pub repo_parent: Option<PathBuf>,
    /// Existing parent of the NEW restore folder.
    pub restore_parent: Option<PathBuf>,
}

/// Why a step cannot currently be offered. Informational, never a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Block {
    /// The build lacks the required write gate.
    Disabled,
    /// No saved pool is selected in the Protection center.
    NoPool,
    /// The selected saved pool differs from the verified record's pool.
    PoolMismatch,
    /// The verified selection is incomplete or malformed.
    Selection,
    /// A path or digest is missing or malformed.
    Inputs,
    /// No successful R4 recovery exists in the current context.
    NotRecovered,
    /// The recovery receipt belongs to a different pool, snapshot or archive.
    WrongReceipt,
    /// The restore folder would overlap the recovered repository.
    Overlap,
}

/// Progress of one dispatchable step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Phase {
    /// Never dispatched, or only a definite pre-flight rejection.
    #[default]
    Open,
    /// A worker owns the step.
    Running,
    /// A write may have occurred; this wizard never repeats the step.
    Spent,
}

/// Evidence that this selection's repository replica was recovered.
pub(super) struct Receipt {
    /// The exact recovery request that produced it (repository, tool, password).
    pub request: Request,
    /// Archive the backend reported.
    pub archive: String,
    /// Snapshot the backend reported.
    pub snapshot: String,
}

impl Receipt {
    /// Only an R4 recovery request together with `Data::Recovered` qualifies.
    pub(super) fn from_outcome(request: &Request, data: &Data) -> Option<Self> {
        match (&request.action, data) {
            (Action::PoolRecover { .. }, Data::Recovered { archive, snapshot }) => Some(Self {
                request: request.clone(),
                archive: archive.clone(),
                snapshot: snapshot.clone(),
            }),
            _ => None,
        }
    }
}

/// Visible stage, derived purely from the state.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Step {
    /// Choose and verify a record.
    Record,
    /// Pool confirmation, inputs and recovery approval.
    Recover,
    /// Matching receipt exists; restore approval.
    Restore,
    /// Restore has been dispatched.
    Finished,
}

/// Which slot a completed outcome belongs in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Place {
    /// Context changed while it ran: review only, never usable.
    Previous,
    /// The recovery result of this flow.
    Recover,
    /// The restore result of this flow.
    Restore,
}

/// A definite rejection before any write may be retried after editing inputs.
pub(super) fn retryable(problem: Problem) -> bool {
    matches!(
        problem,
        Problem::Disabled
            | Problem::Consent
            | Problem::Path
            | Problem::Binary
            | Problem::Password
            | Problem::Version
    )
}

/// Success and every ambiguous failure close the step.
pub(super) fn phase_after(result: Result<&Data, Problem>) -> Phase {
    match result {
        Err(problem) if retryable(problem) => Phase::Open,
        _ => Phase::Spent,
    }
}

/// All wizard jobs write, so a lost or cancelled reply proves nothing.
pub(super) fn settle<T>(result: Result<T, Problem>) -> Result<T, Problem> {
    match result {
        Err(Problem::Cancelled) => Err(Problem::Unconfirmed),
        other => other,
    }
}

/// Exact, case-sensitive match against a configured, selected pool.
pub(super) fn pool_state(selection: &Selection, pool: &str) -> Result<(), Block> {
    if pool.is_empty() {
        Err(Block::NoPool)
    } else if selection.pool != pool {
        Err(Block::PoolMismatch)
    } else {
        Ok(())
    }
}

/// Memory-only sanity checks; the backend repeats the real ones.
fn complete(selection: &Selection) -> bool {
    !selection.pool.is_empty()
        && exact_id(&selection.snapshot)
        && !selection.ticket.trim().is_empty()
        && !selection.archive.is_empty()
}

/// Trusted-binary triple, or `None` when anything is malformed.
fn trusted(inputs: &Inputs) -> Option<(PathBuf, String, PathBuf)> {
    let executable = inputs.executable.as_ref().filter(|p| p.is_absolute())?;
    let password = inputs.password_file.as_ref().filter(|p| p.is_absolute())?;
    let digest = inputs.sha256.trim();
    (digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())).then(|| {
        (
            executable.clone(),
            digest.to_ascii_lowercase(),
            password.clone(),
        )
    })
}

/// Fresh child for the recovered repository, shown and submitted identically.
pub(super) fn recover_destination(inputs: &Inputs, selection: &Selection) -> Option<PathBuf> {
    let parent = inputs.repo_parent.as_ref().filter(|p| p.is_absolute())?;
    exact_id(&selection.snapshot).then(|| parent.join(format!("repository-{}", selection.snapshot)))
}

/// Fresh child for restored files, shown and submitted identically.
pub(super) fn restore_destination(inputs: &Inputs, selection: &Selection) -> Option<PathBuf> {
    let parent = inputs.restore_parent.as_ref().filter(|p| p.is_absolute())?;
    exact_id(&selection.snapshot).then(|| parent.join(format!("restore-{}", selection.snapshot)))
}

/// R4 hand-off request without the build gate (the gate is applied separately).
pub(super) fn plan_recover(
    selection: &Selection,
    inputs: &Inputs,
    pool: &str,
) -> Result<Request, Block> {
    pool_state(selection, pool)?;
    if !complete(selection) {
        return Err(Block::Selection);
    }
    let (executable, sha256, password_file) = trusted(inputs).ok_or(Block::Inputs)?;
    let routes = inputs
        .routes
        .as_ref()
        .filter(|p| p.is_absolute())
        .ok_or(Block::Inputs)?;
    let repository = recover_destination(inputs, selection).ok_or(Block::Inputs)?;
    Ok(Request {
        executable,
        sha256,
        repository,
        password_file,
        action: Action::PoolRecover {
            target: Target {
                pool: selection.pool.clone(),
                routes: routes.clone(),
                snapshot: selection.snapshot.clone(),
            },
            ticket: selection.ticket.clone(),
            confirm_recover: true,
        },
    })
}

/// Gated R4 hand-off request.
pub(super) fn recover_request(
    selection: &Selection,
    inputs: &Inputs,
    pool: &str,
) -> Result<Request, Block> {
    if !POOL_WRITES {
        return Err(Block::Disabled);
    }
    plan_recover(selection, inputs, pool)
}

/// R2 restore request without the build gate. It is derived only from a
/// receipt that matches this exact selection; tool and credentials are those
/// the recovery itself used, so nothing can drift between the two steps.
pub(super) fn plan_restore(
    selection: &Selection,
    inputs: &Inputs,
    pool: &str,
    receipt: Option<&Receipt>,
) -> Result<Request, Block> {
    pool_state(selection, pool)?;
    if !complete(selection) {
        return Err(Block::Selection);
    }
    let receipt = receipt.ok_or(Block::NotRecovered)?;
    let Action::PoolRecover { target, ticket, .. } = &receipt.request.action else {
        return Err(Block::WrongReceipt);
    };
    if target.pool != selection.pool
        || target.snapshot != selection.snapshot
        || *ticket != selection.ticket
        || receipt.archive != selection.archive
        || receipt.snapshot != selection.snapshot
    {
        return Err(Block::WrongReceipt);
    }
    let to = restore_destination(inputs, selection).ok_or(Block::Inputs)?;
    let repository = &receipt.request.repository;
    if to.starts_with(repository) || repository.starts_with(&to) {
        return Err(Block::Overlap);
    }
    Ok(Request {
        executable: receipt.request.executable.clone(),
        sha256: receipt.request.sha256.clone(),
        repository: repository.clone(),
        password_file: receipt.request.password_file.clone(),
        action: Action::Restore {
            snapshot: selection.snapshot.clone(),
            to,
            confirm_restore: true,
        },
    })
}

/// Gated R2 restore request.
pub(super) fn restore_request(
    selection: &Selection,
    inputs: &Inputs,
    pool: &str,
    receipt: Option<&Receipt>,
) -> Result<Request, Block> {
    if !LOCAL_WRITES {
        return Err(Block::Disabled);
    }
    plan_restore(selection, inputs, pool, receipt)
}

/// A restore receipt for another snapshot is never accepted as this one.
pub(super) fn restore_matches(selection: &Selection, data: &Data) -> bool {
    matches!(data, Data::Restored { snapshot, .. } if *snapshot == selection.snapshot)
}

/// Session-only wizard state. Deliberately has no `Debug`.
#[derive(Default)]
pub(super) struct Flow {
    /// Chosen record file (never read until the explicit verify step).
    pub record: Option<PathBuf>,
    /// Independently held key file.
    pub key: Option<PathBuf>,
    /// Result of an authenticated record verification.
    pub selection: Option<Selection>,
    /// Pending verification; the worker is detached and side-effect free.
    pub verifying: Option<mpsc::Receiver<Result<Verified, Problem>>>,
    /// Last verification failure, shown generically.
    pub verify_problem: Option<Problem>,
    /// Local trusted inputs.
    pub inputs: Inputs,
    /// Operator confirmation for this computer and this route, not a device certificate.
    pub target_review: Option<Request>,
    /// One-shot approval for exactly one recovery request.
    pub recover_consent: Option<Request>,
    /// One-shot approval for exactly one restore request.
    pub restore_consent: Option<Request>,
    /// At most one worker for either write step.
    pub job: Option<Job>,
    /// Recovery step progress.
    pub recover: Phase,
    /// Restore step progress.
    pub restore: Phase,
    /// Matching recovery evidence for the current context only.
    pub receipt: Option<Receipt>,
    /// Recovery outcome for the current context.
    pub recover_shown: Option<Outcome>,
    /// Restore outcome for the current context.
    pub restore_shown: Option<Outcome>,
    /// Outcomes from a context that no longer applies; review only.
    pub previous: Vec<Outcome>,
    /// Pool and environment fingerprint last seen.
    pub context: (String, String),
}

impl Flow {
    /// Whether verification or a write step has yet to finish.
    pub(super) fn busy(&self) -> bool {
        self.verifying.is_some() || self.job.as_ref().is_some_and(|job| !job.settled)
    }

    /// Visible step; a receipt is required to reach restore.
    pub(super) fn step(&self) -> Step {
        if self.selection.is_none() {
            Step::Record
        } else if self.receipt.is_none() {
            Step::Recover
        } else if self.restore == Phase::Open {
            Step::Restore
        } else {
            Step::Finished
        }
    }

    /// Drops every unconsumed approval.
    pub(super) fn revoke(&mut self) {
        self.target_review = None;
        self.recover_consent = None;
        self.restore_consent = None;
    }

    /// Leaving the page revokes approvals but never interrupts a running job.
    pub(super) fn leave(&mut self) {
        self.revoke();
    }

    /// Any input edit revokes approvals and clears a retryable rejection.
    pub(super) fn edited(&mut self) {
        self.revoke();
        self.verify_problem = None;
        if self.recover == Phase::Open {
            self.recover_shown = None;
        }
        if self.restore == Phase::Open {
            self.restore_shown = None;
        }
    }

    /// A pool or environment change keeps results for review but removes every
    /// way to act on them.
    pub(super) fn invalidate(&mut self) {
        self.revoke();
        self.receipt = None;
        if let Some(job) = &mut self.job {
            job.stale = true;
        }
        self.previous.extend(self.recover_shown.take());
        self.previous.extend(self.restore_shown.take());
    }

    /// Explicit restart. Refused while anything runs; earlier results stay.
    pub(super) fn reset(&mut self) {
        if self.busy() {
            return;
        }
        let mut previous = std::mem::take(&mut self.previous);
        previous.extend(self.recover_shown.take());
        previous.extend(self.restore_shown.take());
        let context = std::mem::take(&mut self.context);
        *self = Self {
            previous,
            context,
            ..Self::default()
        };
    }

    /// Starts the explicit, non-blocking record verification.
    pub(super) fn begin_verify(&mut self) {
        if !POOL_WRITES || self.busy() || self.selection.is_some() {
            return;
        }
        let (Some(record), Some(key)) = (self.record.clone(), self.key.clone()) else {
            return;
        };
        if !record.is_absolute() || !key.is_absolute() {
            return;
        }
        self.revoke();
        self.verify_problem = None;
        let (tx, rx) = mpsc::channel();
        let spawned = thread::Builder::new().spawn(move || {
            let _ = tx.send(open_record(&record, &key));
        });
        match spawned {
            Ok(_) => self.verifying = Some(rx),
            Err(_) => self.verify_problem = Some(Problem::Failed),
        }
    }

    /// Dispatches one already approved request on a worker.
    pub(super) fn start(&mut self, request: Request, rclone: &str) {
        let target_reviewed = self.target_review.as_ref() == Some(&request);
        self.revoke();
        let recovering = matches!(request.action, Action::PoolRecover { .. });
        if recovering && !target_reviewed {
            self.verify_problem = Some(Problem::Consent);
            return;
        }
        let (Some(record), Some(key), Some(selection)) = (
            self.record.clone(),
            self.key.clone(),
            self.selection.as_ref(),
        ) else {
            self.verify_problem = Some(Problem::Consent);
            return;
        };
        let expected = Verified {
            pool: selection.pool.clone(),
            snapshot: selection.snapshot.clone(),
            ticket: selection.ticket.clone(),
            archive: selection.archive.clone(),
        };
        match Job::start_checked(request.clone(), rclone.to_owned(), move |request| {
            crate::protection::restic::recovery::recheck_wizard(record, key, &expected, request)
        }) {
            Ok(job) => {
                self.job = Some(job);
                if recovering {
                    self.recover = Phase::Running;
                    self.recover_shown = None;
                } else {
                    self.restore = Phase::Running;
                    self.restore_shown = None;
                }
            }
            Err(_) => {
                // No thread existed, so nothing was written; keep the step open.
                let shown = Some((request, Err(Problem::Failed)));
                if recovering {
                    self.recover_shown = shown;
                } else {
                    self.restore_shown = shown;
                }
            }
        }
    }

    /// Receives results without blocking; true while work is active.
    pub(super) fn poll(&mut self) -> bool {
        if let Some(rx) = &self.verifying {
            match rx.try_recv() {
                Ok(Ok(verified)) => self.selection = Some(verified.into()),
                Ok(Err(problem)) => self.verify_problem = Some(problem),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.verify_problem = Some(Problem::Failed)
                }
                Err(mpsc::TryRecvError::Empty) => return true,
            }
            self.verifying = None;
        }
        let Some(job) = self.job.as_mut().filter(|job| !job.settled) else {
            return false;
        };
        let result = match job.rx.try_recv() {
            Ok(result) => settle(result),
            Err(mpsc::TryRecvError::Empty) => return true,
            Err(mpsc::TryRecvError::Disconnected) => Err(Problem::Unconfirmed),
        };
        job.settled = true;
        let (request, stale) = (job.request.clone(), job.stale);
        self.finish(request, stale, result);
        false
    }

    /// Applies a settled outcome and files it under the right slot.
    fn finish(&mut self, request: Request, stale: bool, result: Result<Report, Problem>) {
        let place = self.apply(
            &request,
            stale,
            result.as_ref().map(|r| &r.data).map_err(|p| *p),
        );
        let outcome = (request, result);
        match place {
            Place::Previous => self.previous.push(outcome),
            Place::Recover => self.recover_shown = Some(outcome),
            Place::Restore => self.restore_shown = Some(outcome),
        }
    }

    /// State transition for one settled write step. A stale outcome (context
    /// changed while it ran) closes its step and never creates a receipt.
    pub(super) fn apply(
        &mut self,
        request: &Request,
        stale: bool,
        result: Result<&Data, Problem>,
    ) -> Place {
        let recovering = matches!(request.action, Action::PoolRecover { .. });
        let phase = if stale {
            Phase::Spent
        } else {
            phase_after(result)
        };
        if recovering {
            self.recover = phase;
        } else {
            self.restore = phase;
        }
        if stale {
            return Place::Previous;
        }
        if recovering {
            self.receipt = result
                .ok()
                .and_then(|data| Receipt::from_outcome(request, data));
            Place::Recover
        } else {
            Place::Restore
        }
    }
}
