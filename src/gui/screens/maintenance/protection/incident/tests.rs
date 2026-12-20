//! Pure state tests: selections, the exact command line, the count check of the
//! reply reader and the three-step flow with its local checklist. No child
//! process, file or UI is involved.

use super::flow::*;
use super::plan::Check;
use crate::protection::readiness::{Clock, Phase, ScheduleReport};
use std::ffi::OsString;
use std::time::Duration;

fn checkpoint(phase: Phase) -> ScheduleReport {
    ScheduleReport {
        phase,
        clock: Clock::Current,
        interval_seconds: 3600,
        next_due: 7200,
        last_saved_slot: Some(3600),
        missed_slots: 0,
        unrecorded_missed_slots: 0,
        due: false,
    }
}

fn facts() -> Facts {
    Facts::from_parts(false, checkpoint(Phase::Ready), None, Lock::NoneObserved, false, None)
        .unwrap()
}

fn selection() -> Selection {
    Selection::of("/data/repo", false).unwrap()
}

fn os(text: &str) -> OsString {
    OsString::from(text)
}

#[test]
fn only_an_absolute_clean_local_path_is_selected() {
    assert!(Selection::of("/data/repo", false).is_some());
    assert!(Selection::of("/data/repo with space", true).is_some());
    for bad in [
        "",
        "repo",
        "./repo",
        "relative/path",
        "/",
        " /data/repo",
        "/data/repo ",
        "/data/../repo",
        "/data/re\npo",
        "/data/re\u{7}po",
    ] {
        assert!(Selection::of(bad, false).is_none(), "{bad:?}");
    }
    let long = format!("/{}", "a".repeat(4096));
    assert!(Selection::of(&long, false).is_none());
}

#[test]
fn the_command_line_is_exact_and_read_only() {
    let plain = selection().spec();
    assert_eq!(
        plain.args,
        vec![
            os("protection"),
            os("readiness"),
            os("incident"),
            os("--repo=/data/repo")
        ]
    );
    let counted = Selection::of("/data/repo", true).unwrap().spec();
    assert_eq!(counted.args.last(), Some(&os("--count-snapshots")));
    assert_eq!(counted.args.len(), plain.args.len() + 1);
    assert!(counted.timeout > plain.timeout);
    assert!(plain.timeout <= Duration::from_secs(60));
    assert!(plain.stdout_cap <= 16 * 1024);
}

#[test]
fn an_option_like_value_stays_one_assigned_argument() {
    let spec = Selection::of("/--count-snapshots", false).unwrap().spec();
    assert_eq!(spec.args.len(), 4);
    assert_eq!(spec.args[3], os("--repo=/--count-snapshots"));
}

#[test]
fn selections_differ_by_path_and_by_count() {
    assert!(Selection::of("/a", false) == Selection::of("/a", false));
    assert!(Selection::of("/a", false) != Selection::of("/b", false));
    assert!(Selection::of("/a", false) != Selection::of("/a", true));
}

#[test]
fn the_count_must_match_the_request() {
    assert_eq!(count_of(false, false, None), Some(Count::NotRequested));
    assert_eq!(count_of(true, true, Some(7)), Some(Count::Objects(7)));
    assert_eq!(count_of(true, true, None), Some(Count::Unavailable));
    // Echoes another request, or holds a count nobody asked for.
    assert_eq!(count_of(true, false, None), None);
    assert_eq!(count_of(true, false, Some(1)), None);
    assert_eq!(count_of(false, true, None), None);
    assert_eq!(count_of(false, true, Some(1)), None);
    assert_eq!(count_of(false, false, Some(1)), None);
}

#[test]
fn facts_are_built_only_from_a_matching_reply() {
    let built = Facts::from_parts(
        true,
        checkpoint(Phase::Intent),
        Some(3600),
        Lock::Present,
        true,
        Some(4),
    )
    .unwrap();
    assert_eq!(built.count, Count::Objects(4));
    assert_eq!(built.lock, Lock::Present);
    assert_eq!(built.last_attempt_slot, Some(3600));
    assert!(Facts::from_parts(
        false,
        checkpoint(Phase::Ready),
        None,
        Lock::Unknown,
        true,
        Some(4)
    )
    .is_none());
}

#[test]
fn anything_but_the_exact_reply_is_rejected() {
    let asked = selection();
    let cases: [&[u8]; 6] = [
        b"",
        b"\n",
        b"not json",
        b"{}",
        b"{\"schema\":\"rpool.readiness.v1\"}",
        b"null\n",
    ];
    for bytes in cases {
        assert!(read(bytes, &asked).is_none());
    }
    assert!(read(&vec![b'x'; 1 << 20], &asked).is_none());
}

#[test]
fn nothing_is_chosen_at_first() {
    let flow = Flow::default();
    assert_eq!(flow.choice(), None);
    assert_eq!(flow.step(), Step::Choose);
    assert!(flow.evidence().is_none());
    assert!(!flow.can_continue());
}

#[test]
fn original_unavailable_has_its_evidence_at_once_and_runs_nothing() {
    let mut flow = Flow::default();
    flow.choose(Choice::Unavailable);
    assert_eq!(flow.evidence(), Some(&Evidence::Unavailable));
    assert!(flow.can_continue());
    flow.next();
    assert_eq!(flow.step(), Step::Actions);
    assert!(!flow.can_continue());
    flow.next();
    assert_eq!(flow.step(), Step::Checklist);
    flow.next();
    assert_eq!(flow.step(), Step::Checklist);
    flow.back();
    assert_eq!(flow.step(), Step::Actions);
    flow.back();
    assert_eq!(flow.step(), Step::Choose);
    assert_eq!(flow.evidence(), Some(&Evidence::Unavailable));
}

#[test]
fn the_local_choice_needs_a_result_before_it_goes_on() {
    let mut flow = Flow::default();
    flow.choose(Choice::Local);
    assert!(flow.evidence().is_none());
    assert!(!flow.can_continue());
    flow.next();
    assert_eq!(flow.step(), Step::Choose);
    flow.record(Evidence::Record(facts()));
    assert!(flow.can_continue());
    flow.next();
    assert_eq!(flow.step(), Step::Actions);
}

#[test]
fn a_failed_check_is_unreadable_evidence_never_a_pass() {
    let mut flow = Flow::default();
    flow.choose(Choice::Local);
    flow.record(Evidence::Unreadable);
    assert_eq!(flow.evidence(), Some(&Evidence::Unreadable));
    assert!(flow.can_continue());
}

#[test]
fn a_result_is_taken_once_and_only_for_the_local_choice() {
    let mut flow = Flow::default();
    flow.record(Evidence::Unreadable);
    assert!(flow.evidence().is_none(), "no choice yet");
    flow.choose(Choice::Unavailable);
    flow.record(Evidence::Unreadable);
    assert_eq!(flow.evidence(), Some(&Evidence::Unavailable));
    flow.choose(Choice::Local);
    flow.record(Evidence::Unavailable);
    assert!(flow.evidence().is_none(), "unavailable is not a check result");
    flow.record(Evidence::Unreadable);
    flow.record(Evidence::Record(facts()));
    assert_eq!(flow.evidence(), Some(&Evidence::Unreadable));
}

#[test]
fn another_choice_drops_evidence_progress_and_ticks() {
    let mut flow = Flow::default();
    flow.choose(Choice::Local);
    flow.record(Evidence::Record(facts()));
    flow.next();
    flow.next();
    flow.set_mark(Check::Pool, true);
    flow.choose(Choice::Unavailable);
    assert_eq!(flow.step(), Step::Choose);
    assert_eq!(flow.evidence(), Some(&Evidence::Unavailable));
    assert!(!flow.marked(Check::Pool));
    flow.choose(Choice::Local);
    assert!(flow.evidence().is_none());
}

#[test]
fn choosing_the_same_again_keeps_progress() {
    let mut flow = Flow::default();
    flow.choose(Choice::Unavailable);
    flow.next();
    flow.set_mark(Check::KeepAsIs, true);
    flow.choose(Choice::Unavailable);
    assert_eq!(flow.step(), Step::Actions);
    assert!(flow.marked(Check::KeepAsIs));
}

#[test]
fn invalidate_keeps_the_choice_but_nothing_else() {
    let mut flow = Flow::default();
    flow.choose(Choice::Local);
    flow.record(Evidence::Record(facts()));
    flow.next();
    flow.set_mark(Check::Snapshot, true);
    flow.invalidate();
    assert_eq!(flow.choice(), Some(Choice::Local));
    assert_eq!(flow.step(), Step::Choose);
    assert!(flow.evidence().is_none());
    assert!(!flow.marked(Check::Snapshot));
}

#[test]
fn clear_leaves_nothing_chosen() {
    let mut flow = Flow::default();
    flow.choose(Choice::Unavailable);
    flow.next();
    flow.set_mark(Check::Pool, true);
    flow.clear();
    assert_eq!(flow.choice(), None);
    assert_eq!(flow.step(), Step::Choose);
    assert!(flow.evidence().is_none());
    assert!(!flow.marked(Check::Pool));
}

#[test]
fn ticks_are_local_and_counted_per_list() {
    let mut flow = Flow::default();
    let list = [Check::Pool, Check::Archive, Check::Snapshot];
    assert_eq!(flow.ticked(&list), 0);
    flow.set_mark(Check::Pool, true);
    flow.set_mark(Check::Snapshot, true);
    flow.set_mark(Check::KeepAsIs, true);
    assert_eq!(flow.ticked(&list), 2);
    flow.set_mark(Check::Pool, false);
    assert_eq!(flow.ticked(&list), 1);
    assert!(flow.marked(Check::KeepAsIs));
}

#[test]
fn step_numbers_follow_the_screens() {
    assert_eq!(Step::Choose.number(), 1);
    assert_eq!(Step::Actions.number(), 2);
    assert_eq!(Step::Checklist.number(), 3);
}
