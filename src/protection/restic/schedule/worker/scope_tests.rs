//! R9 dispatch boundary: a scope stop raised inside the `save_bound` barrier
//! is never a dispatch, never a success and never mistaken for a hold that a
//! review could clear after intent. Without a scope nothing changes.
use super::*;

const DAY: u64 = 86_400;

const SHORT: Fault = Fault::Short {
    required: 2,
    available: 1,
};

fn scope() -> Scope {
    Scope {
        window_start: 60,
        window_end: 300,
        expires_at: 10 * DAY,
        max_source_bytes: 1_000,
        max_growth_bytes: Some(500),
    }
}

/// 02:00 UTC on day 2: inside the window, before expiry.
const INSIDE: u64 = 2 * DAY + 2 * 3600;

fn receipt() -> Result<Data, Problem> {
    Ok(Data::Saved {
        snapshot: "a".repeat(64),
        files: 1,
        bytes: 1,
        data_added_packed: 1,
    })
}

/// Mirror of the documented `save_bound` contract: the barrier runs once,
/// immediately before dispatch; its error is returned unchanged and nothing is
/// dispatched unless it returns `Ok`.
fn dispatch_like<G: FnOnce() -> Result<(), Problem>>(barrier: G) -> (bool, Result<Data, Problem>) {
    match barrier() {
        Ok(()) => (true, receipt()),
        Err(problem) => (false, Err(problem)),
    }
}

#[test]
fn every_scope_stop_at_the_barrier_prevents_dispatch() {
    let big = Measure::previewed(1_001, 0, 0);
    let grown = Measure::previewed(1, 0, 501);
    let fits = Measure::previewed(1_000, 500, 500);
    for (now, measure, expected) in [
        (10 * DAY, fits, Stop::Expired),
        (2 * DAY + 6 * 3600, fits, Stop::Outside),
        (INSIDE, big, Stop::Source),
        (INSIDE, grown, Stop::Growth),
    ] {
        let mut stop = None;
        let mut armed = false;
        let (dispatched, saved) = dispatch_like(|| {
            admit(Some((scope(), measure)), now, &mut stop)?;
            armed = true;
            Ok(())
        });
        assert!(!dispatched && !armed, "{expected:?}");
        assert_eq!(stop, Some(expected));
        assert!(matches!(saved, Err(Problem::Consent)));
        assert_eq!(
            bounded(armed, Phase::Preparing, stop, saved),
            Settle::Scope(expected)
        );
    }
    // Within every bound the barrier proceeds exactly as unscoped.
    let mut stop = None;
    let (dispatched, saved) = dispatch_like(|| admit(Some((scope(), fits)), INSIDE, &mut stop));
    assert!(dispatched && stop.is_none());
    assert_eq!(
        bounded(true, Phase::Intent, stop, saved),
        Settle::Saved("a".repeat(64))
    );
}

#[test]
fn unscoped_barrier_and_disposition_are_unchanged() {
    for now in [0, INSIDE, u64::MAX] {
        let mut stop = None;
        assert_eq!(admit(None, now, &mut stop), Ok(()));
        assert!(stop.is_none());
    }
    let cases: [(bool, Phase, fn() -> Result<Data, Problem>); 5] = [
        (false, Phase::Preparing, || Err(Problem::Space(SHORT))),
        (false, Phase::Preparing, || Err(Problem::Changed)),
        (false, Phase::ClockBackwards, || Err(Problem::Changed)),
        (true, Phase::Intent, || Err(Problem::Unconfirmed)),
        (true, Phase::Intent, receipt),
    ];
    for (armed, phase, saved) in cases {
        assert_eq!(
            bounded(armed, phase, None, saved()),
            settle(armed, phase, saved())
        );
    }
}

#[test]
fn a_stop_never_overrides_armed_intent_or_a_receipt() {
    for stop in [Stop::Expired, Stop::Outside, Stop::Source, Stop::Growth] {
        // After arming, nothing but a receipt is resolved, and not even that
        // once our barrier claimed to refuse.
        assert_eq!(
            bounded(true, Phase::Intent, Some(stop), Err(Problem::Consent)),
            Settle::Hold(Phase::Uncertain)
        );
        assert_eq!(
            bounded(true, Phase::Intent, Some(stop), receipt()),
            Settle::Hold(Phase::Uncertain)
        );
        assert_eq!(
            bounded(false, Phase::Preparing, Some(stop), receipt()),
            Settle::Hold(Phase::Uncertain)
        );
        // A stop is only raised after a trusted clock sample; any other phase
        // with a stop is an impossible combination and stays unresolved.
        assert_eq!(
            bounded(false, Phase::BootChanged, Some(stop), Err(Problem::Changed)),
            Settle::Hold(Phase::Uncertain)
        );
    }
}

#[test]
fn barrier_refusal_is_not_a_space_skip() {
    // Space pressure at the barrier keeps priority over a scope stop: room is
    // checked first, so a shortage never reaches the scope check at all.
    assert_eq!(
        bounded(false, Phase::Preparing, None, Err(Problem::Space(SHORT))),
        Settle::Skipped(SHORT)
    );
    let mut stop = None;
    assert_eq!(
        admit(
            Some((scope(), Measure::previewed(1, 0, 0))),
            2 * DAY,
            &mut stop
        ),
        Err(Problem::Consent)
    );
    assert_eq!(stop, Some(Stop::Outside));
    assert!(!matches!(
        bounded(false, Phase::Preparing, stop, Err(Problem::Consent)),
        Settle::Skipped(_)
    ));
}
