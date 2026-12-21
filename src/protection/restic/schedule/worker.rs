//! Single-owner foreground loop. Only R2 preview and its exact one-use
//! approval can reach a local save. No approval or snapshot IDs in output.
use super::super::{capture, execute, session::Session, Action, Data, Problem};
use super::journal::{Journal, DIRECTORY};
use super::policy::{boot, parent, Policy};
use super::scope::{Measure, Scope, Stop};
use super::state::{Phase, Timeline};
use super::write_error::Pressure;
use super::{Command, Inputs, Options};
use crate::backup::transfer::space::{self, Fault};
use crate::utils::now_unix;
use anyhow::{bail, ensure, Result};
use serde_json::json;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// Missing proof is distinct from a known reboot; both stop dispatch.
fn same_boot(job: &Journal) -> Option<bool> {
    boot()
        .ok()
        .map(|current| current == job.time.renewed_boot.as_deref().unwrap_or(&job.policy.boot))
}

/// Project only progress, alerts and clock validity onto stdout.
fn status(job: &Journal) -> Result<()> {
    let mut view = job.time.clone();
    let interval = job.policy.inputs.interval_seconds;
    // Status never changes a checkpoint or mistakes an active owner's intent
    // for an abandoned dispatch. Report unrecorded gaps separately.
    let clock_ok = view.observe(now_unix(), same_boot(job));
    // A closed or expired grant does not claim a slot. Use the same final
    // admission for due and the projected gap, never the durable miss count.
    let now = clock_ok.then_some(view.observed_at);
    let admitted = job.policy.scope.as_ref().is_none_or(|scope| {
        now.is_some_and(|n| scope.check(n, None).is_ok())
    });
    let due = clock_ok && admitted && job.time.phase == Phase::Ready && view.observed_at >= view.next_due;
    let overdue = if due {
        (view.observed_at - view.next_due) / interval
    } else {
        0
    };
    let mut public = job.time.clone();
    public.renewed_boot = None;
    let mut report = json!({
        "schema": "rpool.restic.schedule.v1",
        "interval_seconds": interval,
        "journal": public,
        "clock_ok": clock_ok,
        "due": due,
        "unrecorded_missed_slots": overdue,
    });
    // A distinct schema, so a v1 consumer never reads a scoped job as unbounded.
    if let Some(scope) = &job.policy.scope {
        report["schema"] = json!("rpool.restic.schedule.scoped.v1");
        report["scope"] = scope.public(now, job.time.phase == Phase::ScopeHeld);
    }
    writeln!(io::stdout().lock(), "{report}")?;
    Ok(())
}

/// Qualify a new dedicated repository without accepting an existing schedule.
fn enrol(repo: PathBuf, inputs: Inputs, scope: Option<Scope>) -> Result<()> {
    let base = parent(&repo)?;
    ensure!(
        crate::mount::offline::inspection::metadata(&base.path().join(DIRECTORY))?.is_none(),
        "existing job"
    );
    // Early, before the preview; repeated just before creation.
    space::journal(&base).map_err(Problem::Space)?;
    let policy = Policy::new(repo, inputs, scope)?;
    policy.validate(&policy.repo)?;
    let generation = policy.generation()?;
    let req = policy.preview();
    let cancel = AtomicBool::new(false);
    let session = Session::open(&req, &cancel)?;
    // Authenticate and qualify the source now, discarding this approval. A
    // later slot always repeats R2 preview, even if the tree looks unchanged.
    let Data::Preview {
        total_bytes_processed,
        data_added,
        data_added_packed,
        ..
    } = capture::preview(&session)?
    else {
        bail!("preview");
    };
    // The first save of the empty repository must already fit the scope.
    let measure = Measure::previewed(total_bytes_processed, data_added, data_added_packed);
    let interval = policy.inputs.interval_seconds;
    if let Some(scope) = &policy.scope {
        scope.enrolment(now_unix(), interval, measure)?;
    }
    let _repo_lock = session.exclusive()?;
    let _lease = crate::config_sync::location_use::acquire(false)?;
    crate::backup::transfer::allow_capture(session.selection.repository())?;
    ensure!(session.ids()?.is_empty(), "not a new dedicated repository");
    ensure!(
        policy.generation()? == generation && boot()? == policy.boot,
        "drift"
    );
    let now = now_unix();
    if let Some(scope) = &policy.scope {
        scope.enrolment(now, interval, measure)?;
    }
    let time = Timeline::new(now, interval)?;
    let job = Journal::enrol(policy, time, generation)?;
    status(&job)
}

/// A count-only preview against an authenticated inventory, never a deletion
/// plan, space estimate or authorization. No output of individual IDs.
fn retention(job: &Journal, keep_last: u64) -> Result<()> {
    ensure!(job.time.phase == Phase::Ready && keep_last > 0, "held job");
    let mut view = job.time.clone();
    ensure!(view.observe(now_unix(), same_boot(job)), "clock");
    ensure!(job.policy.generation()? == job.generation, "drift");
    let req = job.policy.preview();
    let cancel = AtomicBool::new(false);
    let session = Session::open(&req, &cancel)?;
    let _repo_lock = session.exclusive()?;
    let count = session.ids()?.len() as u64;
    ensure!(job.policy.generation()? == job.generation, "drift");
    job.verify()?;
    let preview = json!({
        "operation": "retention-preview",
        "snapshots": count,
        "keep_last": keep_last,
        "beyond_keep_last": count.saturating_sub(keep_last),
    });
    writeln!(io::stdout().lock(), "{preview}")?;
    Ok(())
}

/// Fail closed, first attempting to persist the sanitized failure category.
fn hold<T>(job: &mut Journal, reason: Phase) -> Result<T> {
    job.time.phase = reason;
    if let Err(error) = job.commit() {
        let _ = writeln!(
            io::stderr().lock(),
            "schedule alert: hold record unconfirmed ({reason:?}); preserve the journal"
        );
        return Err(error);
    }
    let _ = writeln!(
        io::stderr().lock(),
        "schedule alert: held ({reason:?}); inspect before writing"
    );
    bail!("held job")
}

/// Turn a clock violation into a persistent barrier, not a later retry.
fn observe(job: &mut Journal) -> Result<()> {
    let matches_boot = same_boot(job);
    if !job.time.observe(now_unix(), matches_boot) {
        let reason = job.time.phase;
        return hold(job, reason);
    }
    Ok(())
}

/// Report only newly missed slots after persisting the cumulative count.
fn checkpoint(job: &mut Journal, previous_missed: u64) -> Result<()> {
    job.commit()?;
    let missed = job.time.missed_slots - previous_missed;
    if missed > 0 {
        let _ = writeln!(io::stderr().lock(), "schedule alert: missed slots={missed}");
    }
    Ok(())
}

/// Any inability to prove continuity is a failed policy check.
fn stable(job: &Journal) -> bool {
    job.policy.generation().is_ok_and(|g| g == job.generation)
}

/// A heartbeat that neither failed nor held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    /// Checkpoint committed, possibly after a reconciled save.
    Done,
    /// Journal room short before the heartbeat: nothing claimed or recorded.
    Deferred(Fault),
    /// Room proven short before intent: the claim is durably recorded missed.
    Skipped(Fault),
    /// Scoped job due outside its UTC window: nothing claimed.
    Outside,
    /// Window closed or grant expired before intent: claim recorded missed.
    Closed,
}

/// Disposition of one capture call, decided from local facts only.
#[derive(Debug, PartialEq, Eq)]
enum Settle {
    /// Reconcile and record this exact snapshot.
    Saved(String),
    /// Clean pre-intent capacity refusal.
    Skipped(Fault),
    /// Persist this barrier.
    Hold(Phase),
    /// A scope stop raised by our barrier before arming: never a dispatch.
    Scope(Stop),
}

/// `armed` is set just before the intent commit is attempted. Once armed, or
/// whenever intent is present in memory, anything but a receipt is Uncertain.
/// Before that, only a proven shortage is a clean skip; all else holds.
fn settle(armed: bool, phase: Phase, saved: Result<Data, Problem>) -> Settle {
    if armed || phase == Phase::Intent {
        return match saved {
            Ok(Data::Saved { snapshot, .. }) if armed && phase == Phase::Intent => {
                Settle::Saved(snapshot)
            }
            _ => Settle::Hold(Phase::Uncertain),
        };
    }
    match saved {
        // Never expected: any receipt without our barrier is unresolved.
        Ok(_) => Settle::Hold(Phase::Uncertain),
        // A clock or boot failure observed at the barrier.
        Err(_) if phase != Phase::Preparing => Settle::Hold(phase),
        Err(Problem::Space(fault @ Fault::Short { .. })) => Settle::Skipped(fault),
        Err(_) => Settle::Hold(Phase::PreviewFailed),
    }
}

/// Without a scope stop the unscoped disposition applies unchanged. A stop
/// counts only if our barrier raised it before arming and nothing was received;
/// any contradiction is unresolved and never becomes a skip or a success.
fn bounded(armed: bool, phase: Phase, stop: Option<Stop>, saved: Result<Data, Problem>) -> Settle {
    match stop {
        None => settle(armed, phase, saved),
        Some(found) if !armed && phase == Phase::Preparing && saved.is_err() => {
            Settle::Scope(found)
        }
        Some(_) => Settle::Hold(Phase::Uncertain),
    }
}

/// R9 re-check inside the barrier against a trusted clock sample. The measure
/// is from the preview whose approved tree `save_bound` has just re-verified.
fn admit(
    bound: Option<(Scope, Measure)>,
    now: u64,
    stop: &mut Option<Stop>,
) -> Result<(), Problem> {
    if let Some((scope, measure)) = bound {
        if let Err(found) = scope.check(now, Some(measure)) {
            *stop = Some(found);
            return Err(Problem::Consent);
        }
    }
    Ok(())
}

/// One-shot barrier called by `save_bound` after its final room check. Journal
/// room is checked first; nothing dispatches unless intent is durable.
fn intent(
    job: &mut Journal,
    interval: u64,
    bound: Option<(Scope, Measure)>,
    armed: &mut bool,
    pressure: &mut Option<Pressure>,
    stop: &mut Option<Stop>,
) -> Result<(), Problem> {
    job.room().map_err(Problem::Space)?;
    let missed = job.time.missed_slots;
    let matches_boot = same_boot(job);
    if !job.time.observe(now_unix(), matches_boot) {
        return Err(Problem::Changed);
    }
    admit(bound, job.time.observed_at, stop)?;
    job.time.intent(interval).map_err(|_| Problem::Failed)?;
    *armed = true;
    checkpoint(job, missed).map_err(|error| {
        *pressure = error.downcast_ref::<Pressure>().copied();
        Problem::Unconfirmed
    })
}

/// Preserve the initial errno even if persisting a hold succeeds. Never let
/// a diagnostic prevent the hold attempt or turn an armed write into a skip.
fn held(job: &mut Journal, reason: Phase, cause: Option<Pressure>) -> Result<Pass> {
    hold(job, reason).map_err(|error| match cause {
        Some(pressure) => anyhow::Error::new(pressure),
        None => error,
    })
}

/// Persist a clean refusal. A failed commit is an error, never a claimed skip;
/// the on-disk claim then recovers as a hold.
fn refuse(job: &mut Journal, fault: Fault) -> Result<Pass> {
    let missed = job.time.missed_slots;
    observe(job)?;
    job.time.refused(job.policy.inputs.interval_seconds)?;
    checkpoint(job, missed)?;
    Ok(Pass::Skipped(fault))
}

/// Pre-intent scope stop. A cap breach holds for human review; an expired
/// grant or a closed window records the claimed slot missed. Never a dispatch.
fn out_of_scope(job: &mut Journal, stop: Stop) -> Result<Pass> {
    if stop.review() {
        let _ = writeln!(io::stderr().lock(), "schedule alert: {stop}");
        return hold(job, Phase::ScopeHeld);
    }
    let missed = job.time.missed_slots;
    observe(job)?;
    job.time.refused(job.policy.inputs.interval_seconds)?;
    checkpoint(job, missed)?;
    Ok(Pass::Closed)
}

/// One heartbeat or one fresh R2 capture, never a catch-up loop.
fn tick(job: &mut Journal, rclone: &str) -> Result<Pass> {
    job.verify()?;
    if job.time.phase != Phase::Ready {
        let previous = job.time.phase;
        job.time.recover();
        let reason = job.time.phase;
        if previous != reason {
            return hold(job, reason);
        }
        if reason == Phase::ScopeHeld {
            let _ = writeln!(
                io::stderr().lock(),
                "schedule alert: scope cap exceeded; human review required (scope-review --confirm-reviewed)"
            );
        }
        let _ = writeln!(io::stderr().lock(), "schedule alert: held ({reason:?})");
        bail!("held job");
    }
    // A low-space heartbeat must still detect clock or boot discontinuity.
    // Only the ordinary ready commit is deferred; holds and post-intent
    // persistence must always be attempted.
    observe(job)?;
    match job.room() {
        Ok(()) => (),
        Err(fault @ Fault::Short { .. }) => return Ok(Pass::Deferred(fault)),
        Err(fault) => return Err(Problem::Space(fault).into()),
    }
    let interval = job.policy.inputs.interval_seconds;
    let missed = job.time.missed_slots;
    // R9: an active scope gates the claim itself. The heartbeat is committed
    // first, so a later clock rollback cannot revive an expired grant.
    if let Some(scope) = job.policy.scope {
        match scope.check(job.time.observed_at, None) {
            Ok(()) => (),
            Err(Stop::Outside) if job.time.observed_at < job.time.next_due => (),
            Err(Stop::Outside) => {
                checkpoint(job, missed)?;
                return Ok(Pass::Outside);
            }
            Err(stop) => {
                checkpoint(job, missed)?;
                return Err(stop.into());
            }
        }
    }
    job.time.start(interval)?;
    checkpoint(job, missed)?;
    if job.time.phase == Phase::Ready {
        return Ok(Pass::Done);
    }

    if !stable(job) {
        return hold(job, Phase::PolicyChanged);
    }
    let cancel = AtomicBool::new(false);
    let mut request = job.policy.preview();
    let (approval, estimate, measure) = match execute(&request, rclone, &cancel).map(|r| r.data) {
        Ok(Data::Preview {
            approval,
            total_bytes_processed,
            data_added,
            data_added_packed,
            ..
        }) if super::super::report::object_id(&approval) => (
            approval,
            capture::Estimate::Previewed {
                added: data_added,
                packed: data_added_packed,
            },
            Measure::previewed(total_bytes_processed, data_added, data_added_packed),
        ),
        _ => return hold(job, Phase::PreviewFailed),
    };
    if !stable(job) {
        return hold(job, Phase::PolicyChanged);
    }
    // R9 preview check; the identical check is repeated inside the barrier.
    let bound = job.policy.scope.map(|scope| (scope, measure));
    if let Some((scope, measure)) = bound {
        observe(job)?;
        if let Err(stop) = scope.check(job.time.observed_at, Some(measure)) {
            return out_of_scope(job, stop);
        }
    }
    request.action = Action::Backup {
        source: job.policy.inputs.source.clone(),
        confirm: approval,
    };
    // Intent is committed by the barrier inside save_bound after its final
    // checks. Failures before it hold (or skip on proven shortage); from it on
    // everything is unresolved, and durable intent itself blocks restarts.
    let profile = job.policy.profile();
    let mut armed = false;
    let mut pressure = None;
    let mut stop = None;
    let saved = Session::open(&request, &cancel).and_then(|session| match &request.action {
        Action::Backup { source, confirm } if super::ENABLED => capture::save_bound(
            &session,
            source,
            confirm,
            Some(profile),
            estimate,
            |bytes| {
                let measured = bound.map(|(scope, measure)| (scope, measure.with_scan(bytes)));
                intent(
                    job,
                    interval,
                    measured,
                    &mut armed,
                    &mut pressure,
                    &mut stop,
                )?;
                let Some((scope, _)) = measured else {
                    return Ok(None);
                };
                let sampled = job.time.observed_at;
                let exclusive_end = scope.closes_at(sampled).ok_or(Problem::Unconfirmed)?;
                Ok(Some(super::super::process::DispatchWindow {
                    sampled,
                    exclusive_end,
                }))
            },
        ),
        _ => Err(Problem::Disabled),
    });
    let actual = match &saved {
        Ok(Data::Saved {
            bytes,
            data_added_packed,
            ..
        }) => Some(Measure::saved(*bytes, *data_added_packed)),
        _ => None,
    };
    let snapshot = match bounded(armed, job.time.phase, stop, saved) {
        Settle::Saved(snapshot) => snapshot,
        Settle::Skipped(fault) => return refuse(job, fault),
        Settle::Hold(reason) => return held(job, reason, pressure),
        Settle::Scope(found) => return out_of_scope(job, found),
    };
    let Ok(generation) = job.policy.generation() else {
        return hold(job, Phase::Uncertain);
    };
    let missed = job.time.missed_slots;
    observe(job)?;
    if let Err(error) = job.record_saved(&generation, &snapshot) {
        return held(
            job,
            Phase::Uncertain,
            error.downcast_ref::<Pressure>().copied(),
        );
    }
    job.time.saved(interval)?;
    job.generation = generation;
    // R9: the reconciled receipt must also fit. Otherwise the save stays
    // recorded and the job is held for human review in the same commit.
    let exceeded = match (job.policy.scope, actual) {
        (None, _) => None,
        (Some(scope), Some(measure)) => scope.caps(measure).err(),
        (Some(_), None) => Some(Stop::Source),
    };
    if exceeded.is_some() {
        job.time.phase = Phase::ScopeHeld;
    }
    checkpoint(job, missed)?;
    if let Some(found) = exceeded {
        let _ = writeln!(io::stderr().lock(), "schedule alert: {found}");
        return Err(found.into());
    }
    Ok(Pass::Done)
}

/// Redacted: no path, byte count, ID or approval.
fn warn(pass: Pass) {
    let text = match pass {
        Pass::Done => return,
        Pass::Deferred(_) => "schedule alert: journal space low; nothing claimed or recorded",
        Pass::Skipped(_) => "schedule alert: insufficient space; slot recorded missed, no save started; next regular slot kept",
        Pass::Outside => "schedule notice: due slot outside the allowed UTC window; nothing claimed",
        Pass::Closed => "schedule alert: window closed or grant expired before dispatch; slot recorded missed, no save started",
    };
    let _ = writeln!(io::stderr().lock(), "{text}");
}

/// Enter only after the build and consent checks in the CLI entry point.
pub(super) fn dispatch(options: Options, rclone: &str) -> Result<()> {
    let repo = options.repo;
    match options.command {
        Command::Enrol { inputs, .. } => enrol(repo, inputs, None),
        Command::EnrolScoped { inputs, scope, .. } => enrol(repo, inputs, Some(scope)),
        Command::ScopeReview { .. } => {
            let mut job = Journal::open(&repo, true)?;
            ensure!(
                super::ASSURANCE
                    && job.policy.scope.is_some()
                    && job.time.phase == Phase::ScopeHeld
                    && job.policy.profile() == super::profile()?,
                "no reviewable scope hold"
            );
            ensure!(stable(&job), "changed grant");
            job.room().map_err(Problem::Space)?;
            let missed = job.time.missed_slots;
            let matches_boot = same_boot(&job);
            let interval = job.policy.inputs.interval_seconds;
            job.time.reviewed(interval, now_unix(), matches_boot)?;
            checkpoint(&mut job, missed)?;
            status(&job)
        }
        Command::FreezePreview(selection) => {
            let result = super::freeze::prepare(
                &repo,
                selection.expect_slot,
                &selection.snapshot,
                &selection.to,
                None,
            )?;
            writeln!(io::stdout().lock(), "{result}")?;
            Ok(())
        }
        Command::Freeze { selection, confirm } => {
            let result = super::freeze::prepare(
                &repo,
                selection.expect_slot,
                &selection.snapshot,
                &selection.to,
                Some(&confirm),
            )?;
            writeln!(io::stdout().lock(), "{result}")?;
            Ok(())
        }
        Command::Status => status(&Journal::open(&repo, false)?),
        Command::RenewAfterBoot { .. } => {
            let mut job = Journal::open(&repo, true)?;
            ensure!(
                job.policy.scope.is_none() || super::ASSURANCE,
                Problem::Disabled
            );
            ensure!(
                same_boot(&job) == Some(false) && stable(&job),
                "no eligible boot change"
            );
            let req = job.policy.preview();
            let cancel = AtomicBool::new(false);
            let session = Session::open(&req, &cancel)?;
            let _lock = session.exclusive()?;
            let _lease = crate::config_sync::location_use::acquire(false)?;
            crate::backup::transfer::allow_capture(session.selection.repository())?;
            session.ids()?;
            session.stable()?;
            job.verify()?;
            ensure!(stable(&job), "changed grant");
            job.room().map_err(Problem::Space)?;
            let missed = job.time.missed_slots;
            job.time.renew(
                &job.policy.boot,
                boot()?,
                now_unix(),
                job.policy.inputs.interval_seconds,
            )?;
            checkpoint(&mut job, missed)?;
            status(&job)
        }
        Command::RetentionPreview { keep_last } => {
            retention(&Journal::open(&repo, true)?, keep_last)
        }
        command @ (Command::RunDue | Command::Watch) => {
            let mut job = Journal::open(&repo, true)?;
            ensure!(
                job.policy.scope.is_none() || super::ASSURANCE,
                Problem::Disabled
            );
            ensure!(
                job.policy.profile() == super::profile()?,
                "different scheduling profile"
            );
            let watch = matches!(command, Command::Watch);
            let mut first = true;
            let mut deferred = false;
            let mut outside = false;
            loop {
                let saved = job.time.last_saved_slot;
                let pass = tick(&mut job, rclone)?;
                let low_journal = matches!(pass, Pass::Deferred(_));
                let waiting = matches!(pass, Pass::Outside);
                if first
                    || saved != job.time.last_saved_slot
                    || matches!(pass, Pass::Skipped(_) | Pass::Closed)
                {
                    status(&job)?;
                    first = false;
                }
                if (!deferred || !low_journal) && (!outside || !waiting) {
                    warn(pass);
                }
                deferred = low_journal;
                outside = waiting;
                let short = match pass {
                    Pass::Done | Pass::Outside | Pass::Closed => None,
                    Pass::Deferred(fault) | Pass::Skipped(fault) => Some(fault),
                };
                if !watch {
                    return match short {
                        None => Ok(()),
                        Some(fault) => Err(Problem::Space(fault).into()),
                    };
                }
                // A deferred heartbeat is due again at once; back off instead.
                let wait = if low_journal || waiting {
                    30
                } else {
                    job.time.next_due.saturating_sub(now_unix()).clamp(1, 30)
                };
                std::thread::sleep(Duration::from_secs(wait));
            }
        }
    }
}

#[cfg(test)]
mod scope_tests;

#[cfg(test)]
mod settle_tests {
    use super::*;

    const SHORT: Fault = Fault::Short {
        required: 2,
        available: 1,
    };

    fn receipt() -> Result<Data, Problem> {
        Ok(Data::Saved {
            snapshot: "a".repeat(64),
            files: 1,
            bytes: 1,
            data_added_packed: 1,
        })
    }

    #[test]
    fn only_a_clean_pre_intent_shortage_is_a_skip() {
        let pre = Phase::Preparing;
        assert_eq!(
            settle(false, pre, Err(Problem::Space(SHORT))),
            Settle::Skipped(SHORT)
        );
        for other in [
            Problem::Space(Fault::Unknown),
            Problem::Busy,
            Problem::Changed,
            Problem::Unconfirmed,
            Problem::Failed,
        ] {
            assert_eq!(
                settle(false, pre, Err(other)),
                Settle::Hold(Phase::PreviewFailed)
            );
        }
        // A clock or boot failure at the barrier keeps its own category.
        for clock in [
            Phase::ClockBackwards,
            Phase::BootChanged,
            Phase::ClockUnavailable,
        ] {
            assert_eq!(
                settle(false, clock, Err(Problem::Space(SHORT))),
                Settle::Hold(clock)
            );
        }
        // A receipt that bypassed the barrier is never accepted.
        assert_eq!(
            settle(false, pre, receipt()),
            Settle::Hold(Phase::Uncertain)
        );
    }

    #[test]
    fn anything_after_the_barrier_is_uncertain_even_a_shortage() {
        for phase in [Phase::Intent, Phase::Preparing] {
            for armed in [true, false] {
                if !armed && phase == Phase::Preparing {
                    continue;
                }
                assert_eq!(
                    settle(armed, phase, Err(Problem::Space(SHORT))),
                    Settle::Hold(Phase::Uncertain)
                );
                assert_eq!(
                    settle(armed, phase, Err(Problem::Unconfirmed)),
                    Settle::Hold(Phase::Uncertain)
                );
            }
        }
        assert_eq!(
            settle(true, Phase::Intent, receipt()),
            Settle::Saved("a".repeat(64))
        );
        assert_eq!(
            settle(false, Phase::Intent, receipt()),
            Settle::Hold(Phase::Uncertain)
        );
        assert_eq!(
            settle(true, Phase::Preparing, receipt()),
            Settle::Hold(Phase::Uncertain)
        );
    }
}
