//! Pure state tests: selections, command lines, the strict reply reader and the
//! approval flow. No child process, file or UI is involved.

use super::super::runner::Failure;
use super::flow::*;
use std::ffi::OsString;

fn inputs() -> Inputs {
    Inputs {
        repo: "/data/live".into(),
        slot: "1700000000".into(),
        snapshot: "a".repeat(64),
        to: "/data/frozen".into(),
    }
}

fn selection() -> Selection {
    inputs().selection().unwrap()
}

fn summary() -> Summary {
    Summary {
        slot: 1_700_000_000,
        files: 12,
        snapshots: 3,
        bytes: 4096,
    }
}

fn approval() -> String {
    "b".repeat(64)
}

fn reply(approval: Option<String>) -> Reply {
    Reply {
        summary: summary(),
        approval,
    }
}

/// A flow holding a valid preview of the default selection.
fn ready() -> Flow {
    let mut flow = Flow::default();
    assert!(flow.begin_preview(selection()));
    flow.preview_done(Some(reply(Some(approval()))));
    assert!(matches!(flow.phase(), Phase::Ready(_)));
    flow
}

fn json(operation: &str, approval: Option<&str>) -> String {
    let approval = approval.map_or(String::new(), |a| format!(",\"approval\":\"{a}\""));
    format!(
        "{{\"schema\":\"rpool.restic.freeze.v1\",\"operation\":\"{operation}\",\"slot\":1700000000,\"files\":12,\"snapshots\":3,\"bytes\":4096,\"remote_verified\":false,\"restore_verified\":false{approval}}}"
    )
}

#[test]
fn only_exact_entries_make_a_selection() {
    assert!(inputs().selection().is_some());
    let cases: [fn(&mut Inputs); 14] = [
        |i| i.repo = "relative/live".into(),
        |i| i.repo = "/data/live/".into(),
        |i| i.repo = "/data//live".into(),
        |i| i.repo = "/data/../live".into(),
        |i| i.to = "/data/./frozen".into(),
        |i| i.to = "/data/fro\nzen".into(),
        |i| i.slot = "".into(),
        |i| i.slot = "0".into(),
        |i| i.slot = "+5".into(),
        |i| i.slot = "99999999999999999999999".into(),
        |i| i.snapshot = "a".repeat(63),
        |i| i.snapshot = "A".repeat(64),
        |i| i.to = "/data/live/inside".into(),
        |i| i.to = "/data".into(),
    ];
    for (n, change) in cases.iter().enumerate() {
        let mut i = inputs();
        change(&mut i);
        assert!(i.selection().is_none(), "case {n}");
    }
    let mut same = inputs();
    same.to = same.repo.clone();
    assert!(same.selection().is_none());
}

#[test]
fn command_lines_are_exact_and_never_use_a_shell() {
    let s = selection();
    let id = "a".repeat(64);
    let preview = s.spec(Kind::Preview, None);
    let expected: Vec<OsString> = [
        "protection".to_string(),
        "schedule".into(),
        "--repo=/data/live".into(),
        "freeze-preview".into(),
        "--expect-slot=1700000000".into(),
        format!("--snapshot={id}"),
        "--to=/data/frozen".into(),
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    assert_eq!(preview.args, expected);
    // The approval can never ride along with a preview.
    assert_eq!(s.spec(Kind::Preview, Some(&approval())).args, expected);
    let freeze = s.spec(Kind::Freeze, Some(&approval()));
    assert_eq!(freeze.args[3], OsString::from("freeze"));
    assert_eq!(freeze.args[..3], expected[..3]);
    assert_eq!(freeze.args[4..7], expected[4..7]);
    assert_eq!(
        freeze.args[7],
        OsString::from(format!("--confirm={}", approval()))
    );
    assert_eq!(freeze.args.len(), 8);
    assert!(freeze.timeout > preview.timeout);
    assert_eq!(s.target(), "/data/frozen/rpool-frozen-repo-v1");
}

#[test]
fn the_reader_accepts_only_the_documented_reply() {
    let a = approval();
    let ok = parse(
        json("freeze-preview", Some(&a)).as_bytes(),
        Kind::Preview,
        1_700_000_000,
    )
    .unwrap();
    assert!(ok.summary == summary() && ok.approval.as_deref() == Some(a.as_str()));
    let done = parse(json("frozen", None).as_bytes(), Kind::Freeze, 1_700_000_000).unwrap();
    assert!(done.approval.is_none());

    let good = json("freeze-preview", Some(&a));
    let bad: Vec<String> = vec![
        // Extra field, missing field, trailing data, wrong types.
        good.replace("}", ",\"path\":\"/x\"}"),
        good.replace("\"files\":12,", ""),
        format!("{good} x"),
        good.replace("\"files\":12", "\"files\":-1"),
        good.replace("\"files\":12", "\"files\":\"12\""),
        // Schema, operation, slot.
        good.replace("freeze.v1", "freeze.v2"),
        good.replace("freeze-preview", "frozen"),
        good.replace("1700000000", "1700000001"),
        // Verification claims and an empty repository.
        good.replace("\"remote_verified\":false", "\"remote_verified\":true"),
        good.replace("\"restore_verified\":false", "\"restore_verified\":true"),
        good.replace("\"snapshots\":3", "\"snapshots\":0"),
        // Approval: absent, short, uppercase, null.
        json("freeze-preview", None),
        json("freeze-preview", Some(&"b".repeat(63))),
        json("freeze-preview", Some(&"B".repeat(64))),
        good.replace(&format!("\"approval\":\"{a}\""), "\"approval\":null"),
        String::new(),
        "[]".into(),
    ];
    for (n, text) in bad.iter().enumerate() {
        assert!(
            parse(text.as_bytes(), Kind::Preview, 1_700_000_000).is_err(),
            "case {n}"
        );
    }
    // The write reply never carries an approval and must match the preview.
    assert!(parse(
        json("frozen", Some(&a)).as_bytes(),
        Kind::Freeze,
        1_700_000_000
    )
    .is_err());
    assert!(parse(
        json("freeze-preview", Some(&a)).as_bytes(),
        Kind::Freeze,
        1_700_000_000
    )
    .is_err());
    assert!(parse_frozen(json("frozen", None).as_bytes(), summary()).is_ok());
    let other = Summary {
        files: 13,
        ..summary()
    };
    assert!(parse_frozen(json("frozen", None).as_bytes(), other).is_err());
}

#[test]
fn nothing_can_be_confirmed_without_a_preview_and_an_acknowledgement() {
    let mut flow = Flow::default();
    flow.set_consent(true);
    assert!(!flow.consent());
    assert!(flow.begin_freeze(Some(&selection())).is_none());
    assert!(flow.begin_preview(selection()));
    flow.set_consent(true);
    assert!(!flow.consent(), "a running preview has nothing to approve");
    flow.preview_done(Some(reply(Some(approval()))));
    assert!(
        flow.begin_freeze(Some(&selection())).is_none(),
        "no acknowledgement yet"
    );
    flow.set_consent(true);
    assert!(flow.consent());
}

#[test]
fn a_preview_without_a_valid_matching_approval_is_a_failure() {
    for bad in [
        None,
        Some(reply(None)),
        Some(reply(Some("short".into()))),
        Some(Reply {
            summary: Summary {
                slot: 5,
                ..summary()
            },
            approval: Some(approval()),
        }),
    ] {
        let mut flow = Flow::default();
        assert!(flow.begin_preview(selection()));
        flow.preview_done(bad);
        assert!(matches!(flow.phase(), Phase::PreviewFailed));
    }
}

#[test]
fn the_approval_is_consumed_exactly_once() {
    let mut flow = ready();
    flow.set_consent(true);
    let (bound, expected, token) = flow.begin_freeze(Some(&selection())).unwrap();
    assert!(bound == selection() && expected == summary() && token == approval());
    assert!(matches!(flow.phase(), Phase::Freezing(_)));
    assert!(!flow.consent());
    assert!(flow.begin_freeze(Some(&selection())).is_none());
    // No second preview or freeze while the write is outstanding.
    assert!(!flow.can_preview());
    assert!(!flow.begin_preview(selection()));
}

#[test]
fn a_changed_selection_drops_the_approval() {
    let mut flow = ready();
    flow.set_consent(true);
    let mut other = inputs();
    other.slot = "1700000060".into();
    assert!(flow.sync(other.selection().as_ref()) == Effect::Nothing);
    assert!(matches!(flow.phase(), Phase::Idle) && !flow.consent());
    flow.set_consent(true);
    assert!(!flow.consent());
    assert!(flow.begin_freeze(other.selection().as_ref()).is_none());
    // Invalid entries are a change too.
    let mut flow = ready();
    flow.sync(None);
    assert!(matches!(flow.phase(), Phase::Idle));
    // An unchanged selection keeps everything.
    let mut flow = ready();
    flow.set_consent(true);
    flow.sync(Some(&selection()));
    assert!(matches!(flow.phase(), Phase::Ready(_)) && flow.consent());
}

#[test]
fn the_freeze_only_starts_for_the_selection_on_screen() {
    let mut flow = ready();
    flow.set_consent(true);
    let mut other = inputs();
    other.to = "/data/elsewhere".into();
    assert!(flow.begin_freeze(other.selection().as_ref()).is_none());
    assert!(flow.begin_freeze(None).is_none());
    assert!(matches!(flow.phase(), Phase::Ready(_)));
    assert!(flow.begin_freeze(Some(&selection())).is_some());
}

#[test]
fn leaving_or_a_context_change_discards_the_approval() {
    let mut flow = ready();
    flow.set_consent(true);
    assert!(flow.invalidate() == Effect::Nothing);
    assert!(matches!(flow.phase(), Phase::Idle) && !flow.consent());
    assert!(flow.begin_freeze(Some(&selection())).is_none());
}

#[test]
fn a_running_preview_is_cancelled_and_its_late_reply_is_private() {
    let mut flow = Flow::default();
    assert!(flow.begin_preview(selection()));
    assert!(flow.invalidate() == Effect::CancelPreview);
    flow.preview_done(Some(reply(Some(approval()))));
    assert!(matches!(flow.phase(), Phase::Idle));
    assert!(flow.begin_freeze(Some(&selection())).is_none());
}

#[test]
fn a_dispatched_freeze_is_never_cancelled_and_stays_private_when_detached() {
    for (outcome, previous) in [
        (FreezeOutcome::Done(summary()), Some(Previous::Frozen)),
        (FreezeOutcome::Unconfirmed, Some(Previous::Unconfirmed)),
        (FreezeOutcome::NotStarted, None),
        (
            FreezeOutcome::Done(Summary {
                bytes: 1,
                ..summary()
            }),
            Some(Previous::Unconfirmed),
        ),
    ] {
        let mut flow = ready();
        flow.set_consent(true);
        assert!(flow.begin_freeze(Some(&selection())).is_some());
        assert!(flow.sync(None) == Effect::Nothing);
        assert!(flow.stale() && matches!(flow.phase(), Phase::Freezing(_)));
        assert!(flow.invalidate() == Effect::Nothing);
        assert!(flow.stale());
        assert!(!flow.can_preview());
        flow.freeze_done(outcome);
        assert!(matches!(flow.phase(), Phase::Idle) && !flow.stale());
        assert!(flow.previous() == previous);
    }
}

#[test]
fn a_foreground_freeze_reports_its_outcome() {
    let run = |outcome: FreezeOutcome| {
        let mut flow = ready();
        flow.set_consent(true);
        flow.begin_freeze(Some(&selection())).unwrap();
        flow.freeze_done(outcome);
        flow
    };
    assert!(matches!(
        run(FreezeOutcome::Done(summary())).phase(),
        Phase::Frozen(_)
    ));
    assert!(matches!(
        run(FreezeOutcome::NotStarted).phase(),
        Phase::NotStarted
    ));
    assert!(matches!(
        run(FreezeOutcome::Unconfirmed).phase(),
        Phase::Unconfirmed
    ));
    let other = Summary {
        files: 99,
        ..summary()
    };
    assert!(matches!(
        run(FreezeOutcome::Done(other)).phase(),
        Phase::Unconfirmed
    ));
    // An unconfirmed write has to be acknowledged; no blind retry meanwhile.
    let mut flow = run(FreezeOutcome::Unconfirmed);
    assert!(!flow.can_preview());
    flow.dismiss();
    assert!(flow.can_preview());
    // Changing the selection keeps a content-free reminder instead of erasing it.
    let mut flow = run(FreezeOutcome::Unconfirmed);
    flow.sync(None);
    assert!(flow.previous() == Some(Previous::Unconfirmed));
    assert!(!flow.can_preview());
    flow.clear_previous();
    assert!(flow.can_preview());
}

#[test]
fn only_a_failure_to_start_proves_that_nothing_was_written() {
    let a = || Some(approval());
    assert!(matches!(classify(Ok(reply(None))), FreezeOutcome::Done(_)));
    // A reply carrying an approval is not a write reply.
    assert!(matches!(
        classify(Ok(reply(a()))),
        FreezeOutcome::Unconfirmed
    ));
    assert!(matches!(
        classify(Err(Failure::Start("x".into()))),
        FreezeOutcome::NotStarted
    ));
    for failure in [
        Failure::Exited {
            code: Some(1),
            message: String::new(),
        },
        Failure::Exited {
            code: None,
            message: String::new(),
        },
        Failure::TimedOut(1),
        Failure::TooLarge(1),
        Failure::Invalid("x"),
        Failure::Stopped,
        Failure::Cancelled,
    ] {
        assert!(matches!(classify(Err(failure)), FreezeOutcome::Unconfirmed));
    }
}

#[test]
fn a_failed_preview_is_retryable_and_a_finished_result_must_be_acknowledged() {
    let mut flow = Flow::default();
    assert!(flow.begin_preview(selection()));
    flow.preview_done(None);
    assert!(matches!(flow.phase(), Phase::PreviewFailed));
    assert!(flow.can_preview());
    // A held preview may be replaced by a fresh one, which drops the old approval.
    let mut flow = ready();
    flow.set_consent(true);
    assert!(flow.begin_preview(selection()));
    assert!(!flow.consent() && matches!(flow.phase(), Phase::Previewing));
    // A completed copy has to be acknowledged before another preview.
    let mut flow = ready();
    flow.set_consent(true);
    flow.begin_freeze(Some(&selection())).unwrap();
    flow.freeze_done(FreezeOutcome::Done(summary()));
    assert!(!flow.can_preview());
    flow.dismiss();
    assert!(flow.can_preview());
}

#[test]
fn slot_times_are_shown_in_utc() {
    assert_eq!(utc(0).as_deref(), Some("1970-01-01 00:00:00 UTC"));
    assert!(utc(u64::MAX).is_none());
}
