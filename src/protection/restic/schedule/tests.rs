use super::state::{Phase, Timeline};
use super::*;
use clap::Parser;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    options: Options,
}

fn parse(args: &str) -> Options {
    Cli::try_parse_from(
        ["schedule", "--repo", "/private-repository"]
            .into_iter()
            .chain(args.split_whitespace()),
    )
    .unwrap()
    .options
}

#[test]
fn gate_includes_status_and_requires_both_grants_before_io() {
    assert!(permit(true, &parse("renew-after-boot")).is_err());
    assert!(permit(true, &parse("renew-after-boot --confirm-renew")).is_ok());
    assert_eq!(ENABLED, cfg!(feature = "restic-scheduled") && LOCAL_WRITES);
    for args in [
        "status",
        "watch",
        "run-due",
        "retention-preview --keep-last 1",
    ] {
        let options = parse(args);
        assert!(permit(false, &options).is_err());
        assert!(permit(true, &options).is_ok());
        if !ENABLED {
            let err = run(options, "").unwrap_err();
            assert_eq!(err.downcast_ref::<Problem>(), Some(&Problem::Disabled));
        }
    }
    let args = "enrol --source /sensitive-source --executable /bin/restic --sha256 private-digest --password-file /private-file --interval-seconds 60";
    for grant in ["", "--confirm-dedicated", "--allow-unattended-backup"] {
        assert!(permit(true, &parse(&format!("{args} {grant}"))).is_err());
    }
    let all = parse(&format!(
        "{args} --confirm-dedicated --allow-unattended-backup"
    ));
    assert!(permit(false, &all).is_err());
    assert!(permit(true, &all).is_ok());
    assert_eq!(format!("{all:?}"), "ResticSchedule([private inputs])");
}

fn restart(time: &Timeline) -> Timeline {
    let bytes = serde_json::to_vec(time).unwrap();
    let mut reloaded: Timeline = serde_json::from_slice(&bytes).unwrap();
    reloaded.recover();
    reloaded
}

#[test]
fn interrupted_steps_are_terminal_even_after_multiple_restarts() {
    let mut time = Timeline::new(100, 60).unwrap();
    assert!(time.observe(160, Some(true)));
    time.start(60).unwrap();
    let mut before = restart(&time);
    assert_eq!(before.phase, Phase::PreviewFailed);
    assert!(before.start(60).is_err());
    time.intent(60).unwrap();
    let mut after = restart(&restart(&time));
    assert_eq!(after.phase, Phase::Uncertain);
    assert!(after.start(60).is_err());
    assert!(after.saved(60).is_err());
    assert_eq!(after.last_saved_slot, None);
}

#[test]
fn late_wake_claims_only_latest_and_long_save_does_not_requeue() {
    let mut time = Timeline::new(100, 60).unwrap();
    assert!(time.observe(159, Some(true)));
    time.start(60).unwrap();
    assert_eq!(time.phase, Phase::Ready);
    assert!(time.observe(341, Some(true)));
    time.start(60).unwrap();
    assert_eq!(time.last_attempt_slot, Some(340));
    assert_eq!(time.missed_slots, 3);
    assert_eq!(time.last_missed_slot, Some(280));
    assert!(time.observe(400, Some(true)));
    time.intent(60).unwrap();
    assert!(time.observe(523, Some(true)));
    time.saved(60).unwrap();
    let mut reloaded = restart(&time);
    reloaded.start(60).unwrap();
    assert_eq!(reloaded.phase, Phase::Ready);
    assert_eq!(reloaded.last_saved_slot, Some(340));
    assert_eq!(reloaded.missed_slots, 6);
    assert_eq!(reloaded.last_missed_slot, Some(520));
    assert_eq!(reloaded.next_due, 580);
}

#[test]
fn bad_clock_or_reboot_never_rearms_a_job() {
    for (boot, expected) in [
        (Some(true), Phase::ClockBackwards),
        (Some(false), Phase::BootChanged),
        (None, Phase::ClockUnavailable),
    ] {
        let mut time = Timeline::new(100, 60).unwrap();
        assert!(time.observe(150, Some(true)));
        let mut time = restart(&time);
        assert!(!time.observe(149, boot));
        assert_eq!(time.phase, expected);
        assert!(restart(&time).start(60).is_err());
    }
    let mut time = Timeline::new(100, 60).unwrap();
    assert!(time.observe(160, Some(true)));
    time.start(60).unwrap();
    time.intent(60).unwrap();
    assert!(!time.observe(159, Some(true)));
    assert_eq!(time.phase, Phase::Uncertain);
    assert!(Timeline::new(u64::MAX, 60).is_err());
    assert!(Timeline::new(100, 0).is_err());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn only_a_clean_reboot_can_renew_and_elapsed_slots_are_not_dispatched() {
    let mut time = Timeline::new(100, 60).unwrap();
    assert!(time.renew("boot-a", "boot-a".into(), 190, 60).is_err());
    assert!(!time.observe(280, Some(false)));
    time.renew("boot-a", "boot-b".into(), 281, 60).unwrap();
    assert_eq!(time.missed_slots, 3);
    assert_eq!(time.next_due, 340);
    assert_eq!(time.last_attempt_slot, None);
    assert_eq!(time.phase, Phase::Ready);
    assert!(time.renew("boot-a", "boot-b".into(), 300, 60).is_err());
    assert!(time.renew("boot-a", "boot-c".into(), 200, 60).is_err());
    for phase in [
        Phase::Intent,
        Phase::Preparing,
        Phase::PreviewFailed,
        Phase::PolicyChanged,
        Phase::Uncertain,
        Phase::ClockBackwards,
        Phase::ClockUnavailable,
    ] {
        let mut held = time.clone();
        held.phase = phase;
        assert!(held.renew("boot-a", "boot-c".into(), 301, 60).is_err());
        assert_eq!(held.phase, phase);
    }
    time.last_attempt_slot = Some(280);
    assert!(time.renew("boot-a", "boot-c".into(), 301, 60).is_err());
}

#[test]
fn checkpoint_rejects_policy_generation_and_slot_drift() {
    let mut time = Timeline::new(100, 60).unwrap();
    let key = blake3::hash(b"original policy");
    let original = journal::checksum(key, &time, "generation").unwrap();
    assert_ne!(
        original,
        journal::checksum(blake3::hash(b"changed policy"), &time, "generation").unwrap()
    );
    assert_ne!(original, journal::checksum(key, &time, "changed").unwrap());
    time.next_due += 60;
    assert_ne!(
        original,
        journal::checksum(key, &time, "generation").unwrap()
    );
    time.phase = Phase::PolicyChanged;
    assert!(restart(&time).start(60).is_err());
}

#[test]
fn frozen_copy_is_not_a_watch_verb_or_an_implicit_grant() {
    let args = format!(
        "freeze --expect-slot 60 --snapshot {} --to /target",
        "a".repeat(64)
    );
    let parse_selection = |s: &str| {
        Cli::try_parse_from(
            ["schedule", "--repo", "/private-repository"]
                .into_iter()
                .chain(s.split_whitespace()),
        )
    };
    assert!(parse_selection(&args).is_err());
    assert!(parse_selection("watch --to /target").is_err());
    let bad = parse(&format!("{args} --confirm nope"));
    assert!(permit(true, &bad).is_err());
    let complete = parse(&format!("{args} --confirm {}", "b".repeat(64)));
    assert!(permit(false, &complete).is_err());
    assert!(permit(true, &complete).is_ok());
    assert_eq!(format!("{complete:?}"), "ResticSchedule([private inputs])");
}
