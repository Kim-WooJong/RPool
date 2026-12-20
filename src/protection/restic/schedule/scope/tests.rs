use super::super::{assured, permit, Options, Problem};
use super::*;
use clap::Parser;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    options: Options,
}

fn parse(args: &str) -> Result<Options, clap::Error> {
    Cli::try_parse_from(
        ["schedule", "--repo", "/private-repository"]
            .into_iter()
            .chain(args.split_whitespace()),
    )
    .map(|cli| cli.options)
}

const INPUTS: &str = "--source /sensitive-source --executable /bin/restic --sha256 private-digest --password-file /private-file --interval-seconds 86400";
const BOUNDS: &str = "--window-start-utc 01:00 --window-end-utc 05:00 --expires-at 2000000000 --max-source-bytes 1000";
const GRANTS: &str = "--confirm-dedicated --allow-unattended-backup";

fn scope() -> Scope {
    Scope {
        window_start: 60,
        window_end: 300,
        expires_at: 10 * DAY,
        max_source_bytes: 1_000,
        max_growth_bytes: Some(500),
    }
}

/// Unix seconds on day `day` at UTC `hh:mm`.
fn at(day: u64, hh: u64, mm: u64) -> u64 {
    day * DAY + hh * 3600 + mm * 60
}

#[test]
fn scoped_verbs_need_explicit_grants_assurance_and_valid_bounds() {
    for grant in ["", "--confirm-dedicated", "--allow-unattended-backup"] {
        let options = parse(&format!("enrol-scoped {INPUTS} {BOUNDS} {grant}")).unwrap();
        assert!(permit(true, &options).is_err());
    }
    let all = parse(&format!("enrol-scoped {INPUTS} {BOUNDS} {GRANTS}")).unwrap();
    assert!(permit(false, &all).is_err());
    assert!(permit(true, &all).is_ok());
    let off = assured(false, &all).unwrap_err();
    assert_eq!(off.downcast_ref::<Problem>(), Some(&Problem::Disabled));
    assert!(assured(true, &all).is_ok());
    assert_eq!(format!("{all:?}"), "ResticSchedule([private inputs])");
    // The alias is the same explicit verb, not a shortcut around the grants.
    assert!(permit(
        true,
        &parse(&format!("enroll-scoped {INPUTS} {BOUNDS}")).unwrap()
    )
    .is_err());
    // Every bound is mandatory except the growth bound.
    for missing in [
        "--window-start-utc 01:00",
        "--window-end-utc 05:00",
        "--expires-at 2000000000",
        "--max-source-bytes 1000",
    ] {
        let partial = BOUNDS.replace(missing, "");
        assert!(parse(&format!("enrol-scoped {INPUTS} {partial} {GRANTS}")).is_err());
    }
    let grown = format!("enrol-scoped {INPUTS} {BOUNDS} --max-growth-bytes 7 {GRANTS}");
    assert!(permit(true, &parse(&grown).unwrap()).is_ok());
    // Review is explicit and also exists only in the assurance build.
    assert!(permit(true, &parse("scope-review").unwrap()).is_err());
    let review = parse("scope-review --confirm-reviewed").unwrap();
    assert!(permit(true, &review).is_ok());
    assert!(assured(false, &review).is_err());
    assert!(assured(true, &review).is_ok());
    // Unscoped verbs are unaffected by the assurance gate.
    for args in [
        "status",
        "run-due",
        "watch",
        "renew-after-boot --confirm-renew",
    ] {
        assert!(assured(false, &parse(args).unwrap()).is_ok());
    }
}

#[test]
fn malformed_or_unbounded_values_are_rejected_before_io() {
    // Substitute one value at a time; a repeated flag would fail for another reason.
    for (current, bad) in [
        ("--window-start-utc 01:00", "--window-start-utc 24:00"),
        ("--window-start-utc 01:00", "--window-start-utc 1:00"),
        ("--window-start-utc 01:00", "--window-start-utc 01:60"),
        ("--window-start-utc 01:00", "--window-start-utc 0100"),
        ("--window-start-utc 01:00", "--window-start-utc 01:00:00"),
        ("--window-start-utc 01:00", "--window-start-utc +1:00"),
        ("--window-end-utc 05:00", "--window-end-utc 05:0"),
        ("--expires-at 2000000000", "--expires-at 0"),
        ("--max-source-bytes 1000", "--max-source-bytes 0"),
        ("--max-source-bytes 1000", "--max-source-bytes 1e3"),
        (
            "--max-source-bytes 1000",
            "--max-source-bytes 1000 --max-growth-bytes 0",
        ),
    ] {
        let bounds = BOUNDS.replace(current, bad);
        assert_ne!(bounds, BOUNDS);
        assert!(
            parse(&format!("enrol-scoped {INPUTS} {bounds} {GRANTS}")).is_err(),
            "{bad}"
        );
    }
    let valid = parse(&format!("enrol-scoped {INPUTS} {BOUNDS} {GRANTS}"));
    assert!(valid.is_ok());
    // An empty (or all-day) window is ambiguous and refused.
    let same = BOUNDS.replace("05:00", "01:00");
    let options = parse(&format!("enrol-scoped {INPUTS} {same} {GRANTS}")).unwrap();
    let err = permit(true, &options).unwrap_err();
    assert_eq!(err.downcast_ref::<Problem>(), Some(&Problem::Consent));
}

#[test]
fn window_is_half_open_utc_and_may_wrap_midnight() {
    let day = scope();
    assert!(!day.open(at(3, 0, 59)));
    assert!(day.open(at(3, 1, 0)));
    assert!(day.open(at(3, 4, 59) + 59));
    assert!(!day.open(at(3, 5, 0)));
    let night = Scope {
        window_start: 22 * 60,
        window_end: 2 * 60,
        ..scope()
    };
    assert!(night.open(at(3, 22, 0)));
    assert!(night.open(at(3, 23, 59)));
    assert!(night.open(at(4, 0, 0)));
    assert!(night.open(at(4, 1, 59)));
    assert!(!night.open(at(4, 2, 0)));
    assert!(!night.open(at(4, 21, 59)));
}

#[test]
fn check_orders_expiry_then_window_then_caps() {
    let s = scope();
    let fits = Measure::previewed(1_000, 500, 400);
    let inside = at(2, 2, 0);
    assert_eq!(s.check(inside, Some(fits)), Ok(()));
    assert_eq!(s.check(inside, None), Ok(()));
    // Expiry outranks a closed window and any size.
    let big = Measure::previewed(1_001, 501, 0);
    assert_eq!(s.check(s.expires_at, Some(big)), Err(Stop::Expired));
    assert_eq!(s.check(s.expires_at + 1, None), Err(Stop::Expired));
    assert_eq!(s.check(at(2, 6, 0), Some(big)), Err(Stop::Outside));
    assert_eq!(s.check(inside, Some(big)), Err(Stop::Source));
    // Growth uses the larger estimate.
    assert_eq!(
        s.check(inside, Some(Measure::previewed(1, 0, 501))),
        Err(Stop::Growth)
    );
    assert_eq!(
        s.check(inside, Some(Measure::previewed(1, 501, 0))),
        Err(Stop::Growth)
    );
    // A reconciled receipt is checked on actual sizes.
    assert_eq!(s.caps(Measure::saved(1_000, 500)), Ok(()));
    assert_eq!(s.caps(Measure::saved(1_001, 0)), Err(Stop::Source));
    assert_eq!(s.caps(Measure::saved(1, 501)), Err(Stop::Growth));
    // Without a growth bound only the logical cap applies.
    let open = Scope {
        max_growth_bytes: None,
        ..s
    };
    assert_eq!(
        open.check(inside, Some(Measure::previewed(1_000, u64::MAX, u64::MAX))),
        Ok(())
    );
    // A scope that could not be validated never admits anything.
    let broken = Scope {
        window_end: s.window_start,
        ..s
    };
    assert_eq!(broken.check(inside, Some(fits)), Err(Stop::Expired));
}

#[test]
fn enrolment_requires_a_bounded_future_expiry_and_a_fitting_source() {
    let now = 5 * DAY;
    let fits = Measure::previewed(10, 10, 10);
    let s = Scope {
        expires_at: now + DAY + 1,
        ..scope()
    };
    assert!(s.enrolment(now, DAY, fits).is_ok());
    for expires_at in [now - 1, now, now + DAY, now + MAX_LIFETIME + 1] {
        let late = Scope { expires_at, ..s };
        let err = late.enrolment(now, DAY, fits).unwrap_err();
        assert!(err.downcast_ref::<Rejected>().is_some(), "{expires_at}");
    }
    let edge = Scope {
        expires_at: now + MAX_LIFETIME,
        ..s
    };
    assert!(edge.enrolment(now, DAY, fits).is_ok());
    assert!(s.enrolment(u64::MAX - 1, DAY, fits).is_err());
    let err = s
        .enrolment(now, DAY, Measure::previewed(1_001, 0, 0))
        .unwrap_err();
    assert!(err.downcast_ref::<Rejected>().is_some());
    assert!(err.downcast_ref::<Stop>().is_none());
    assert!(s
        .enrolment(now, DAY, Measure::previewed(1, 501, 0))
        .is_err());
}

#[test]
fn only_cap_breaches_need_review_and_reasons_are_redacted() {
    assert!(Stop::Source.review() && Stop::Growth.review());
    assert!(!Stop::Expired.review() && !Stop::Outside.review());
    for stop in [Stop::Expired, Stop::Outside, Stop::Source, Stop::Growth] {
        let text = stop.to_string();
        assert!(!text.bytes().any(|b| b.is_ascii_digit()), "{text}");
        assert!(text.contains("No save started") || text.contains("No further save"));
    }
    assert!(Stop::Source
        .to_string()
        .contains("scope-review --confirm-reviewed"));
    assert!(!Rejected.to_string().contains('/'));
}

#[test]
fn persisted_scope_is_strict_and_round_trips() {
    let value = serde_json::to_value(scope()).unwrap();
    let back: Scope = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(back, scope());
    let mut extra = value.clone();
    extra["max_files"] = serde_json::json!(1);
    assert!(serde_json::from_value::<Scope>(extra).is_err());
    let mut missing = value;
    missing.as_object_mut().unwrap().remove("max_source_bytes");
    assert!(serde_json::from_value::<Scope>(missing).is_err());
    let public = scope().public(Some(at(1, 2, 0)), true);
    assert_eq!(public["window_start_utc"], "01:00");
    assert_eq!(public["window_end_utc"], "05:00");
    assert_eq!(public["window_open"], true);
    assert_eq!(public["review_required"], true);
    let untrusted = scope().public(None, false);
    assert!(untrusted["window_open"].is_null() && untrusted["expired"].is_null());
}
