//! Synthetic R9 writer bytes and deterministic clock samples only.
use super::super::AlertKind;
use super::*;
use serde_json::json;

const STEP: u64 = 60;
const BOUNDS: &str = concat!(
    r#"{"window_start":1,"window_end":5,"expires_at":259200,"#,
    r#""max_source_bytes":987654321,"max_growth_bytes":null}"#
);

fn grant() -> Scope {
    serde_json::from_str(BOUNDS).unwrap()
}

fn ready() -> Timeline {
    Timeline {
        phase: Phase::Ready,
        enrolled_at: DAY,
        observed_at: DAY,
        next_due: DAY + STEP,
        last_attempt_slot: None,
        last_saved_slot: None,
        missed_slots: 0,
        last_missed_slot: None,
        renewed_boot: None,
    }
}

fn sample(t: &Timeline, s: &Scope, now: u64, boot: Option<bool>) -> ScheduleReport {
    let r = project(t, STEP, Some(s), now, boot).unwrap();
    assert!(r.valid());
    r
}

// Independent of the reader's Serialize impl, including declaration order.
fn policy_bytes() -> String {
    concat!(
        r#"{"format":2,"repo":"/fixture/repo","inputs":{"executable":"/fixture/tool","#,
        r#""sha256":"HASH","password_file":"/fixture/auth","source":"/fixture/source","#,
        r#""interval_seconds":60},"boot":"HASH","pins":{"profile":[1,2],"#,
        r#""repository":[1,3],"source":[1,4],"config":[1,5],"config_digest":"HASH","#,
        r#""executable":[1,6],"password_file":[1,7]},"scope":BOUNDS}"#
    )
    .replace("HASH", &"a".repeat(64))
    .replace("BOUNDS", BOUNDS)
}

#[test]
fn writer_layout_and_checkpoint_commitment_are_preserved() {
    let bytes = policy_bytes();
    let policy: Policy = serde_json::from_str(&bytes).unwrap();
    policy.validate(Path::new("/fixture/repo")).unwrap();
    assert_eq!(serde_json::to_string(&policy).unwrap(), bytes);
    let timeline = concat!(
        r#"{"phase":"scope-held","enrolled_at":86400,"observed_at":86460,"#,
        r#""next_due":86520,"last_attempt_slot":86460,"last_saved_slot":86460,"#,
        r#""missed_slots":0,"last_missed_slot":null}"#
    );
    let key = blake3::hash(b"synthetic binding");
    let generation = "b".repeat(64);
    let mut h = blake3::Hasher::new();
    h.update(key.as_bytes());
    h.update(format!(r#"[{timeline},"{generation}"]"#).as_bytes());
    let digest = h.finalize().to_hex();
    let state = format!(
        r#"{{"timeline":{timeline},"generation":"{generation}","checksum":"{digest}"}}"#
    );
    let c: Checkpoint = serde_json::from_str(&state).unwrap();
    assert_eq!(checksum(key, &c.timeline, &c.generation).unwrap(), c.checksum);
    let r = project(
        &c.timeline,
        policy.inputs.interval_seconds,
        policy.scope.as_ref(),
        86460,
        Some(true),
    )
    .unwrap();
    assert!(r.valid());
    assert_eq!(r.clock, Clock::WindowOpen);
    assert_eq!(r.alert(), AlertKind::ScopeHeld);
    assert_eq!(r.last_saved_slot, Some(86460));
}

#[test]
fn wrong_format_null_duplicate_unknown_and_missing_bounds_fail_closed() {
    let bytes = policy_bytes();
    let absent = bytes.replace(&format!(r#","scope":{BOUNDS}"#), "");
    for wrong in [bytes.replace("format\":2", "format\":1"), absent.clone()] {
        let policy: Policy = serde_json::from_str(&wrong).unwrap();
        assert!(policy.validate(Path::new("/fixture/repo")).is_err());
    }
    let legacy = absent.replace("format\":2", "format\":1");
    let v1: Policy = serde_json::from_str(&legacy).unwrap();
    v1.validate(Path::new("/fixture/repo")).unwrap();
    assert_eq!(serde_json::to_string(&v1).unwrap(), legacy);
    for malformed in [
        bytes.replace(BOUNDS, "null"),
        bytes.replace(BOUNDS, "[]"),
        bytes.replace("\"scope\":", "\"extra\":1,\"scope\":"),
        bytes.replace("\"window_end\":", "\"extra\":1,\"window_end\":"),
        bytes.replace("\"window_end\":", "\"window_end\":5,\"window_end\":"),
        bytes.replace("\"window_end\":5,", ""),
        bytes.replace("987654321", "-1"),
    ] {
        assert!(serde_json::from_str::<Policy>(&malformed).is_err());
    }
    // Serde alone accepts a missing Option. Job::open requires exact bytes.
    let omitted = bytes.replace(r#","max_growth_bytes":null"#, "");
    let policy: Policy = serde_json::from_str(&omitted).unwrap();
    assert_ne!(serde_json::to_string(&policy).unwrap(), omitted);
}

#[test]
fn half_open_windows_wrap_midnight_and_expiry_wins() {
    let t = ready();
    let s = grant();
    for (offset, clock, due, gaps) in [
        (59, Clock::OutsideWindow, false, 0),
        (60, Clock::WindowOpen, true, 0),
        (299, Clock::WindowOpen, true, 3),
        (300, Clock::OutsideWindow, false, 0),
        (DAY + 60, Clock::WindowOpen, true, 1440),
        (2 * DAY, Clock::Expired, false, 0),
    ] {
        let r = sample(&t, &s, DAY + offset, Some(true));
        assert_eq!((r.clock, r.due, r.unrecorded_missed_slots), (clock, due, gaps));
        assert_eq!(r.missed_slots, 0);
    }
    let wrap = Scope { window_start: 1439, window_end: 1, ..s };
    for (now, open) in [
        (2 * DAY - 61, false),
        (2 * DAY - 60, true),
        (2 * DAY - 1, true),
        (2 * DAY, true),
        (2 * DAY + 59, true),
        (2 * DAY + 60, false),
        (wrap.expires_at - 1, true),
    ] {
        let r = sample(&t, &wrap, now, Some(true));
        assert_eq!(r.clock == Clock::WindowOpen, open);
        assert_eq!(r.due, open);
    }
    let expired = sample(&t, &wrap, wrap.expires_at, Some(true));
    assert_eq!(expired.alert(), AlertKind::Expired);
    assert!(!expired.due && expired.unrecorded_missed_slots == 0);
}

fn claimed(phase: Phase) -> Timeline {
    Timeline {
        phase,
        observed_at: DAY + 120,
        next_due: DAY + 180,
        last_attempt_slot: Some(DAY + 120),
        missed_slots: 1,
        last_missed_slot: Some(DAY + 60),
        ..ready()
    }
}

#[test]
fn scope_hold_preserves_before_intent_and_reconciled_save() {
    let mut t = claimed(Phase::ScopeHeld);
    let s = grant();
    for saved in [None, t.last_attempt_slot] {
        t.last_saved_slot = saved;
        for (now, boot) in [(DAY + 240, Some(true)), (s.expires_at, Some(true)), (0, None)] {
            let r = sample(&t, &s, now, boot);
            assert_eq!(r.alert(), AlertKind::ScopeHeld);
            assert_eq!(r.last_saved_slot, saved);
            assert_eq!(r.missed_slots, 1);
            assert!(!r.due && r.unrecorded_missed_slots == 0);
            assert_eq!(r.alert_data()["automatic_retry"], false);
        }
    }
    assert!(project(&t, STEP, None, DAY, None).is_err());
    let impossible = Timeline { phase: Phase::ScopeHeld, ..ready() };
    assert!(project(&impossible, STEP, Some(&s), DAY, None).is_err());
}

#[test]
fn untrusted_clock_masks_scope_but_never_an_unconfirmed_write() {
    let s = grant();
    for (now, boot, clock) in [
        (DAY - 1, Some(true), Clock::Backwards),
        (s.expires_at, Some(false), Clock::BootChanged),
        (s.expires_at, None, Clock::Unavailable),
    ] {
        let r = sample(&ready(), &s, now, boot);
        assert_eq!((r.clock, r.alert()), (clock, AlertKind::Clock));
        assert!(!r.due && r.unrecorded_missed_slots == 0);
    }
    for phase in [Phase::Intent, Phase::Uncertain] {
        for (now, boot) in [(DAY + 300, Some(true)), (s.expires_at, Some(true)), (0, None)] {
            let r = sample(&claimed(phase), &s, now, boot);
            assert_eq!((r.phase, r.alert()), (phase, AlertKind::Unconfirmed));
            assert!(!r.due && r.unrecorded_missed_slots == 0);
        }
    }
}

#[test]
fn report_and_alert_do_not_disclose_bounds_or_boot() {
    let mut t = ready();
    t.renewed_boot = Some("d".repeat(64));
    let a = sample(&t, &grant(), DAY + STEP, Some(true));
    let other = Scope {
        window_start: 0,
        window_end: 777,
        expires_at: 199999,
        max_source_bytes: 123456789,
        max_growth_bytes: Some(55555555),
    };
    let b = sample(&t, &other, DAY + STEP, Some(true));
    assert_eq!(a, b);
    assert_eq!(a.alert_data(), b.alert_data());
    assert_eq!(serde_json::to_value(&a).unwrap(), json!({
        "phase":"ready", "clock":"window-open", "interval_seconds":60,
        "next_due":86460, "last_saved_slot":null, "missed_slots":0,
        "unrecorded_missed_slots":0, "due":true
    }));
    assert_eq!(a.alert_data(), json!({
        "schema":"rpool.schedule.alerts.v1", "kind":"due", "severity":"info",
        "action":"check_schedule_owner", "phase":"ready", "clock":"window-open",
        "last_saved_slot":null, "next_due":86460, "due":true, "missed_slots":0,
        "unrecorded_missed_slots":0, "automatic_retry":false,
        "remote_verified":false, "restore_verified":false
    }));
}

#[test]
fn invalid_scope_enrolment_claim_and_overflow_are_rejected() {
    let s = grant();
    let t = ready();
    for bad in [
        Scope { window_start: 1440, ..s },
        Scope { window_end: 1440, ..s },
        Scope { window_end: 1, ..s },
        Scope { expires_at: 0, ..s },
        Scope { expires_at: t.next_due, ..s },
        Scope { expires_at: DAY + MAX_LIFETIME + 1, ..s },
        Scope { max_source_bytes: 0, ..s },
        Scope { max_growth_bytes: Some(0), ..s },
    ] {
        assert!(project(&t, STEP, Some(&bad), DAY, Some(true)).is_err());
    }
    for expires_at in [t.next_due + 1, DAY + MAX_LIFETIME] {
        let valid = Scope { expires_at, ..s };
        assert!(sample(&t, &valid, t.next_due, Some(true)).due);
    }
    let at_claim = Scope { expires_at: DAY + 120, ..s };
    assert!(project(&claimed(Phase::Intent), STEP, Some(&at_claim), DAY, None).is_err());
    let far = Scope { expires_at: u64::MAX, ..s };
    assert!(!far.enrolled(u64::MAX - STEP - 1, STEP));
    assert!(!far.enrolled(u64::MAX, STEP));
    let high = Timeline { observed_at: u64::MAX, ..t };
    assert!(project(&high, STEP, Some(&s), u64::MAX, Some(true)).is_err());
    assert_eq!(sample(&ready(), &s, u64::MAX, Some(true)).clock, Clock::Expired);
    let mut gap = claimed(Phase::Ready);
    gap.last_saved_slot = gap.last_attempt_slot;
    gap.missed_slots = u64::MAX - 1;
    let edge = sample(&gap, &s, DAY + 240, Some(true));
    assert_eq!(edge.unrecorded_missed_slots, 1);
    gap.missed_slots = u64::MAX;
    let r = project(&gap, STEP, Some(&s), DAY + 240, Some(true)).unwrap();
    assert!(!r.valid()); // Job::project rejects an overflowing combined count.
}
