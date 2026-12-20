//! Pure state tests: selections, the exact command line, the strict reply reader,
//! the reading's classification and the card's confirmation and binding rules.
//! No child process, file or UI is involved (the runner refuses to start a
//! child in test builds).

use super::flow::*;
use super::{Card, Outcome};
use std::ffi::OsString;
use std::time::Duration;

const STARTED: u64 = 1_700_000_000;
const NOW: u64 = STARTED + 5;
const POOL: &str = "Lab-01";

fn os(text: &str) -> OsString {
    OsString::from(text)
}

fn inputs() -> Inputs {
    Inputs {
        executable: "/opt/restic/restic".into(),
        sha256: "ab".repeat(32),
        repo: "/data/repo".into(),
        password_file: "/secure/pass.txt".into(),
        evidence_dir: "/data/evidence".into(),
        evidence_key_file: "/secure/evidence.key".into(),
    }
}

fn selection() -> Selection {
    inputs().selection(POOL).unwrap()
}

/// A reply body from its parts, as the command prints it.
fn json(
    checked: u64,
    snapshots: u64,
    newest: Option<u64>,
    remote: Option<u64>,
    drill: Option<u64>,
    remote_matches: bool,
    drill_matches: bool,
) -> String {
    let time = |value: Option<u64>| value.map_or("null".to_string(), |v| v.to_string());
    format!(
        "{{\"schema\":\"rpool.restic.assurance.v1\",\"checked_at\":{checked},\"snapshots\":{snapshots},\"newest_local_snapshot_at\":{},\"last_remote_verified_at\":{},\"last_rehearsed_at\":{},\"remote_matches_newest\":{remote_matches},\"rehearsal_matches_newest\":{drill_matches}}}",
        time(newest),
        time(remote),
        time(drill),
    )
}

fn full() -> String {
    json(
        STARTED + 2,
        3,
        Some(STARTED - 3600),
        Some(STARTED - 1800),
        Some(STARTED - 900),
        true,
        true,
    )
}

fn read(text: &str) -> Result<Reading, &'static str> {
    parse(text.as_bytes(), STARTED, NOW)
}

// ---- selection and command line -------------------------------------------

#[test]
fn a_complete_valid_entry_set_is_selected() {
    assert!(inputs().selection(POOL).is_some());
    assert!(inputs().any());
    assert!(!Inputs::default().any());
    assert!(Inputs::default().selection(POOL).is_none());
}

#[test]
fn the_pool_must_be_a_valid_saved_pool_name() {
    for bad in ["", "bad pool", "a/b", "pool;rm", "pool\n", "päl"] {
        assert!(inputs().selection(bad).is_none(), "{bad:?}");
    }
    for good in ["Lab-01", "my_pool.2", "-odd"] {
        assert!(inputs().selection(good).is_some(), "{good:?}");
    }
}

#[test]
fn every_path_must_be_an_absolute_clean_local_path() {
    let long = format!("/{}", "a".repeat(4096));
    let bad = [
        "",
        "/",
        "repo",
        "./repo",
        "relative/path",
        " /data/repo",
        "/data/repo ",
        "/data/repo/",
        "/data//repo",
        "/data/./repo",
        "/data/../repo",
        "/data/re\npo",
        "/data/re\u{7}po",
        long.as_str(),
    ];
    let set: [fn(&mut Inputs, String); 5] = [
        |i, v| i.executable = v,
        |i, v| i.repo = v,
        |i, v| i.password_file = v,
        |i, v| i.evidence_dir = v,
        |i, v| i.evidence_key_file = v,
    ];
    for apply in set {
        for value in bad {
            let mut entries = inputs();
            apply(&mut entries, value.to_owned());
            assert!(entries.selection(POOL).is_none(), "{value:?}");
        }
        // A path with a space is still one exact argument.
        let mut entries = inputs();
        apply(&mut entries, "/data/with space/x".to_owned());
        assert!(entries.selection(POOL).is_some());
    }
}

#[test]
fn only_a_full_hex_digest_is_accepted_and_it_is_normalized() {
    let bad: Vec<String> = vec![
        String::new(),
        "a".repeat(63),
        "a".repeat(65),
        "g".repeat(64),
        format!("{}-", "a".repeat(63)),
        format!("0x{}", "a".repeat(62)),
    ];
    for bad in bad {
        let mut entries = inputs();
        entries.sha256 = bad.clone();
        assert!(entries.selection(POOL).is_none(), "{bad:?}");
    }
    let mut upper = inputs();
    upper.sha256 = format!("  {}\n", "AB".repeat(32));
    let upper = upper.selection(POOL).unwrap();
    assert!(upper == selection(), "digest case and padding are normalized");
    assert!(upper.spec().args.contains(&os(&format!("--sha256={}", "ab".repeat(32)))));
}

#[test]
fn the_command_line_is_exact_in_order_and_read_only() {
    let spec = selection().spec();
    assert_eq!(
        spec.args,
        vec![
            os("protection"),
            os("assurance"),
            os("--executable=/opt/restic/restic"),
            os(&format!("--sha256={}", "ab".repeat(32))),
            os("--repo=/data/repo"),
            os("--password-file=/secure/pass.txt"),
            os("--pool=Lab-01"),
            os("--evidence-dir=/data/evidence"),
            os("--evidence-key-file=/secure/evidence.key"),
            os("--confirm-idle"),
            os("status"),
        ]
    );
    assert!(spec.timeout <= Duration::from_secs(10 * 60));
    assert!(spec.stdout_cap <= 4 * 1024);
}

#[test]
fn no_writer_verb_or_extra_option_can_be_built() {
    let spec = selection().spec();
    assert_eq!(spec.args.first(), Some(&os("protection")));
    assert_eq!(spec.args.last(), Some(&os("status")));
    let text: Vec<String> = spec
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    for arg in &text[..2] {
        assert!(["protection", "assurance"].contains(&arg.as_str()));
    }
    // Everything between is an assigned option with a fixed name, or the one flag.
    let names = [
        "--executable",
        "--sha256",
        "--repo",
        "--password-file",
        "--pool",
        "--evidence-dir",
        "--evidence-key-file",
    ];
    for (arg, name) in text[2..9].iter().zip(names) {
        assert!(arg.starts_with(&format!("{name}=")), "{arg}");
    }
    assert_eq!(text[9], "--confirm-idle");
    assert_eq!(text.len(), 11);
}

#[test]
fn an_option_like_pool_stays_one_assigned_argument() {
    let spec = inputs().selection("-odd").unwrap().spec();
    assert!(spec.args.contains(&os("--pool=-odd")));
    assert!(!spec.args.contains(&os("-odd")));
}

#[test]
fn a_selection_differs_when_any_entry_or_the_pool_differs() {
    let base = selection();
    let edits: [fn(&mut Inputs); 6] = [
        |i| i.executable = "/opt/restic/other".into(),
        |i| i.sha256 = "cd".repeat(32),
        |i| i.repo = "/data/other".into(),
        |i| i.password_file = "/secure/other.txt".into(),
        |i| i.evidence_dir = "/data/other-evidence".into(),
        |i| i.evidence_key_file = "/secure/other.key".into(),
    ];
    for edit in edits {
        let mut entries = inputs();
        edit(&mut entries);
        assert!(entries.selection(POOL).unwrap() != base);
    }
    assert!(inputs().selection("Lab-02").unwrap() != base);
    assert!(inputs().selection(POOL).unwrap() == base);
}

// ---- strict reply reader ---------------------------------------------------

#[test]
fn a_documented_reply_is_read_exactly() {
    let reading = read(&full()).unwrap();
    assert_eq!(
        reading,
        Reading {
            checked_at: STARTED + 2,
            snapshots: 3,
            newest_local: Some(STARTED - 3600),
            remote_verified: Some(STARTED - 1800),
            rehearsed: Some(STARTED - 900),
            remote_matches: true,
            rehearsal_matches: true,
        }
    );
    // One final newline of the line is part of the reply.
    assert_eq!(read(&format!("{}\n", full())), Ok(reading));
}

#[test]
fn a_reply_without_records_is_a_valid_unknown_reading() {
    let empty = json(STARTED + 1, 0, None, None, None, false, false);
    let reading = read(&empty).unwrap();
    assert_eq!(reading.snapshots, 0);
    assert!(reading.newest_local.is_none());
    assert_eq!(reading.headline(NOW), Headline::NoSnapshot);
    let none = json(STARTED + 1, 2, Some(STARTED - 10), None, None, false, false);
    let reading = read(&none).unwrap();
    assert_eq!(reading.remote(), Coverage::NoRecord);
    assert_eq!(reading.drill(), Coverage::NoRecord);
    assert_eq!(reading.headline(NOW), Headline::Gap);
}

#[test]
fn shape_deviations_are_rejected_whole() {
    let good = full();
    assert!(read(&good).is_ok());
    for bad in [
        String::new(),
        "\n".to_string(),
        "{}".to_string(),
        "null".to_string(),
        "[]".to_string(),
        "not json".to_string(),
        good[..good.len() - 1].to_string(),
        format!("{good}{good}"),
        format!("{good}\n{good}"),
        format!("{good}\n\n"),
        format!("{good}\r\n"),
        format!(" {good}"),
        format!("{good} "),
        format!("\n{good}"),
        format!("{good}x"),
        good.replace(",\"snapshots\"", ", \"snapshots\""),
        good.replace(":", ": "),
        good.replace("{\"schema\"", "{\t\"schema\""),
        good.replace("}", ",\"extra\":1}"),
        good.replace("}", ",\"message\":\"restic: repo /secret/path\"}"),
        good.replace("rpool.restic.assurance.v1", "rpool.restic.assurance.v2"),
        good.replace("rpool.restic.assurance.v1", "RPOOL.RESTIC.ASSURANCE.V1"),
        good.replace("rpool.restic.assurance.v1", ""),
        good.replace("\"snapshots\":3", "\"snapshots\":\"3\""),
        good.replace("\"snapshots\":3", "\"snapshots\":3.0"),
        good.replace("\"snapshots\":3", "\"snapshots\":-3"),
        good.replace("\"snapshots\":3", "\"snapshots\":null"),
        good.replace("\"snapshots\":3", "\"snapshots\":99999999999999999999999"),
        good.replace("\"remote_matches_newest\":true", "\"remote_matches_newest\":1"),
        good.replace("\"remote_matches_newest\":true", "\"remote_matches_newest\":\"true\""),
        good.replace("\"remote_matches_newest\":true", "\"remote_matches_newest\":null"),
        good.replace("\"snapshots\":3,", "\"snapshots\":3,\"snapshots\":3,"),
    ] {
        assert!(read(&bad).is_err(), "{bad:?}");
    }
    assert!(parse(&[0xff, 0xfe, b'{', b'}'], STARTED, NOW).is_err());
    let huge = format!("{{\"pad\":\"{}\"}}", "a".repeat(4096));
    assert!(read(&huge).is_err());
}

#[test]
fn every_documented_key_is_required_even_when_nullable() {
    for key in [
        "schema",
        "checked_at",
        "snapshots",
        "newest_local_snapshot_at",
        "last_remote_verified_at",
        "last_rehearsed_at",
        "remote_matches_newest",
        "rehearsal_matches_newest",
    ] {
        let value: serde_json::Value = serde_json::from_str(&full()).unwrap();
        let mut map = value.as_object().unwrap().clone();
        assert!(map.remove(key).is_some());
        let without = serde_json::to_string(&map).unwrap();
        assert!(read(&without).is_err(), "missing {key}");
    }
}

#[test]
fn times_must_be_fresh_plausible_and_not_in_the_future() {
    let ok = |checked: u64| read(&json(checked, 1, Some(STARTED - 10), None, None, false, false));
    assert!(ok(STARTED).is_ok());
    assert!(ok(NOW).is_ok());
    // Inside the clock tolerance on both sides.
    assert!(ok(STARTED - SKEW).is_ok());
    assert!(ok(NOW + SKEW).is_ok());
    // A reply from before this query started, or from the future, is not trusted.
    assert!(ok(STARTED - SKEW - 1).is_err());
    assert!(ok(NOW + SKEW + 1).is_err());
    assert!(ok(0).is_err());
    assert!(ok(1).is_err());
    assert!(ok(u64::MAX).is_err());

    let at = STARTED + 2;
    // A record dated after the reading, or at the epoch, is rejected.
    for (newest, remote, drill) in [
        (Some(at + SKEW + 1), None, None),
        (Some(STARTED - 1), Some(at + SKEW + 1), None),
        (Some(STARTED - 1), None, Some(at + SKEW + 1)),
        (Some(0), None, None),
        (Some(STARTED - 1), Some(0), None),
        (Some(STARTED - 1), None, Some(0)),
    ] {
        assert!(
            read(&json(at, 1, newest, remote, drill, false, false)).is_err(),
            "{newest:?} {remote:?} {drill:?}"
        );
    }
}

#[test]
fn counts_flags_and_times_must_agree() {
    let at = STARTED + 2;
    let old = STARTED - 3600;
    // An inventory with snapshots has a newest time, an empty one has none.
    assert!(read(&json(at, 3, None, None, None, false, false)).is_err());
    assert!(read(&json(at, 0, Some(old), None, None, false, false)).is_err());
    // "Covers the newest snapshot" needs a snapshot and a record.
    assert!(read(&json(at, 0, None, None, None, true, false)).is_err());
    assert!(read(&json(at, 0, None, None, None, false, true)).is_err());
    assert!(read(&json(at, 3, Some(old), None, None, true, false)).is_err());
    assert!(read(&json(at, 3, Some(old), None, None, false, true)).is_err());
    // ...made at or after that snapshot (within the clock tolerance).
    assert!(read(&json(at, 3, Some(old), Some(old - SKEW - 1), None, true, false)).is_err());
    assert!(read(&json(at, 3, Some(old), None, Some(old - SKEW - 1), false, true)).is_err());
    assert!(read(&json(at, 3, Some(old), Some(old - SKEW), None, true, false)).is_ok());
    assert!(read(&json(at, 3, Some(old), None, Some(old), false, true)).is_ok());
    // A check older than the newest snapshot may exist, as long as it claims no cover.
    assert!(read(&json(at, 3, Some(old), Some(old - 7200), Some(old - 7200), false, false)).is_ok());
}

// ---- classification ----------------------------------------------------------

#[test]
fn coverage_and_headline_never_turn_unknown_into_success() {
    let at = STARTED + 2;
    let old = STARTED - 3600;
    let reading = |remote, drill, rm, dm| {
        read(&json(at, 2, Some(old), remote, drill, rm, dm)).unwrap()
    };
    let both = reading(Some(old + 10), Some(old + 20), true, true);
    assert_eq!(both.remote(), Coverage::Covers);
    assert_eq!(both.drill(), Coverage::Covers);
    assert_eq!(both.headline(NOW), Headline::Covered);

    let behind = reading(Some(old - 600), Some(old + 20), false, true);
    assert_eq!(behind.remote(), Coverage::Behind);
    assert_eq!(behind.headline(NOW), Headline::Gap);

    let no_drill = reading(Some(old + 10), None, true, false);
    assert_eq!(no_drill.drill(), Coverage::NoRecord);
    assert_eq!(no_drill.headline(NOW), Headline::Gap);

    let nothing = reading(None, None, false, false);
    assert_eq!(nothing.headline(NOW), Headline::Gap);

    let empty = read(&json(at, 0, None, None, None, false, false)).unwrap();
    assert_eq!(empty.headline(NOW), Headline::NoSnapshot);
}

#[test]
fn an_old_reading_or_a_moved_clock_is_unknown() {
    let reading = read(&full()).unwrap();
    assert_eq!(reading.headline(NOW), Headline::Covered);
    let at = reading.checked_at;
    assert!(reading.fresh(at + FRESH));
    assert!(!reading.fresh(at + FRESH + 1));
    assert_eq!(reading.headline(at + FRESH + 1), Headline::Stale);
    assert_eq!(reading.headline(at + 24 * 3600), Headline::Stale);
    // The clock moved back by more than the tolerance: the age is not trusted.
    assert!(reading.fresh(at));
    assert!(reading.fresh(at - SKEW));
    assert!(!reading.fresh(at - SKEW - 1));
    assert_eq!(reading.headline(at - SKEW - 1), Headline::Stale);
    assert_eq!(reading.headline(0), Headline::Stale);
}

#[test]
fn utc_is_explicit() {
    assert_eq!(utc(0).as_deref(), Some("1970-01-01 00:00:00 UTC"));
    assert_eq!(utc(1_700_000_000).as_deref(), Some("2023-11-14 22:13:20 UTC"));
    assert!(utc(u64::MAX).is_none());
}

// ---- card: confirmation, binding, late replies -------------------------------

fn card() -> Card {
    let mut card = Card::default();
    card.inputs = inputs();
    card.context.0 = POOL.to_owned();
    card
}

/// Waits for the worker of a test-build child (which refuses to start).
fn settle(card: &mut Card) {
    for _ in 0..500 {
        if !card.poll() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the query did not finish");
}

fn arm(card: &mut Card) -> Selection {
    let selection = card.current().unwrap();
    card.armed = Some(selection.clone());
    selection
}

#[test]
fn a_new_card_is_off_and_starts_nothing() {
    let mut card = Card::default();
    assert!(!card.enabled);
    assert!(!card.busy());
    assert!(!card.poll());
    assert!(card.outcome.is_none());
    assert!(card.job.is_none());
    assert!(card.armed.is_none());
}

#[test]
fn a_query_needs_the_idle_statement_for_exactly_that_selection() {
    let mut card = card();
    let selection = card.current().unwrap();
    assert!(!card.start("rclone", selection.clone()), "no statement yet");
    assert!(!card.busy());

    let other = inputs().selection("Lab-02").unwrap();
    card.armed = Some(other);
    assert!(!card.start("rclone", selection), "statement is for another pool");
    assert!(!card.busy());
}

#[test]
fn the_idle_statement_is_spent_by_one_query() {
    let mut card = card();
    let selection = arm(&mut card);
    assert!(card.start("rclone", selection.clone()));
    assert!(card.armed.is_none());
    assert!(card.busy());
    assert!(card.bound.is_some());
    // No second query while one runs, and none without a fresh statement.
    assert!(!card.start("rclone", selection.clone()));
    settle(&mut card);
    assert!(!card.start("rclone", selection.clone()));
    card.armed = Some(selection.clone());
    assert!(card.start("rclone", selection));
    settle(&mut card);
}

#[test]
fn a_failed_query_is_unknown_and_carries_no_message() {
    let mut card = card();
    let selection = arm(&mut card);
    assert!(card.start("rclone", selection));
    settle(&mut card);
    assert!(matches!(card.outcome, Some(Outcome::Unreadable)));
    assert!(card.bound.is_some());
    assert!(!card.busy());
}

#[test]
fn a_matching_reading_is_kept_for_the_bound_selection() {
    let mut card = card();
    card.bound = Some(card.current().unwrap());
    let reading = read(&full()).unwrap();
    card.accept(Some(reading));
    assert!(matches!(card.outcome, Some(Outcome::Reading(r)) if r == reading));
}

#[test]
fn a_late_reply_for_changed_entries_is_dropped() {
    let edits: [fn(&mut Inputs); 4] = [
        |i| i.repo = "/data/other".into(),
        |i| i.sha256 = "cd".repeat(32),
        |i| i.evidence_key_file = "/secure/other.key".into(),
        |i| i.executable = String::new(),
    ];
    for edit in edits {
        let mut card = card();
        let selection = arm(&mut card);
        assert!(card.start("rclone", selection));
        edit(&mut card.inputs);
        card.accept(Some(read(&full()).unwrap()));
        assert!(card.outcome.is_none());
        assert!(card.bound.is_none());
        assert!(card.armed.is_none());
        settle(&mut card);
        assert!(card.outcome.is_none(), "a late failure is not shown either");
    }
}

#[test]
fn a_late_reply_for_another_pool_is_dropped() {
    let mut card = card();
    card.bound = Some(card.current().unwrap());
    card.context.0 = "Lab-02".to_owned();
    card.accept(Some(read(&full()).unwrap()));
    assert!(card.outcome.is_none());
    assert!(card.bound.is_none());
}

#[test]
fn a_reply_without_a_binding_is_never_shown() {
    let mut card = card();
    card.accept(Some(read(&full()).unwrap()));
    assert!(card.outcome.is_none());
    card.accept(None);
    assert!(card.outcome.is_none());
}

#[test]
fn leaving_or_clearing_drops_statement_binding_and_result() {
    let mut card = card();
    let selection = arm(&mut card);
    assert!(card.start("rclone", selection.clone()));
    card.leave();
    assert!(card.armed.is_none());
    assert!(card.bound.is_none());
    assert!(card.outcome.is_none());
    settle(&mut card);
    assert!(card.outcome.is_none(), "a cancelled or late reply is not shown");
    // The entries themselves stay for the session.
    assert!(card.current().is_some());

    card.bound = Some(selection.clone());
    card.outcome = Some(Outcome::Unreadable);
    card.armed = Some(selection);
    card.leave();
    assert!(card.outcome.is_none() && card.bound.is_none() && card.armed.is_none());
}

#[test]
fn editing_an_entry_drops_the_statement_and_the_result() {
    let mut card = card();
    let selection = arm(&mut card);
    card.bound = Some(selection.clone());
    card.outcome = Some(Outcome::Unreadable);
    // Same selection: nothing changes.
    card.sync(Some(&selection));
    assert!(card.armed.is_some() && card.bound.is_some() && card.outcome.is_some());
    // A different selection, or none: everything is dropped.
    card.inputs.repo = "/data/other".into();
    let changed = card.current();
    card.sync(changed.as_ref());
    assert!(card.armed.is_none() && card.bound.is_none() && card.outcome.is_none());

    let selection = arm(&mut card);
    card.bound = Some(selection);
    card.outcome = Some(Outcome::Unreadable);
    card.sync(None);
    assert!(card.armed.is_none() && card.bound.is_none() && card.outcome.is_none());
}

#[test]
fn a_changed_pool_or_environment_drops_everything() {
    let mut card = Card::default();
    card.inputs = inputs();
    card.sync_context(POOL, "fingerprint", "rclone");
    assert!(card.current().is_some());
    let selection = arm(&mut card);
    card.bound = Some(selection);
    card.outcome = Some(Outcome::Unreadable);

    card.sync_context(POOL, "fingerprint", "rclone");
    assert!(card.armed.is_some() && card.bound.is_some() && card.outcome.is_some());

    for (pool, fingerprint, rclone) in [
        ("Lab-02", "fingerprint", "rclone"),
        (POOL, "other", "rclone"),
        (POOL, "fingerprint", "/usr/bin/rclone"),
    ] {
        let mut card = Card::default();
        card.inputs = inputs();
        card.sync_context(POOL, "fingerprint", "rclone");
        let selection = arm(&mut card);
        card.bound = Some(selection);
        card.outcome = Some(Outcome::Unreadable);
        card.sync_context(pool, fingerprint, rclone);
        assert!(card.armed.is_none() && card.bound.is_none() && card.outcome.is_none());
    }
}

#[test]
fn a_running_query_is_cancelled_when_the_context_changes() {
    let mut card = card();
    let selection = arm(&mut card);
    assert!(card.start("rclone", selection));
    card.sync_context("Lab-02", "fingerprint", "rclone");
    assert!(card.bound.is_none());
    settle(&mut card);
    assert!(card.outcome.is_none());
}

// ---- source guards -------------------------------------------------------------

/// The card never reads files, spawns anything itself, or keeps entries in a
/// printable form. These are tripwires for future edits, not a proof.
#[test]
fn the_card_sources_have_no_file_process_or_debug_surface() {
    let sources = [
        include_str!("../health.rs"),
        include_str!("flow.rs"),
        include_str!("view.rs"),
    ];
    for source in sources {
        for forbidden in [
            "std::fs",
            "tokio::fs",
            "File::open",
            "Command::new",
            "std::process",
            "copied_text",
            "println!",
            "eprintln!",
            "dbg!",
            "format!(\"{:?}\"",
            "::log::",
            "tracing::",
        ] {
            assert!(!source.contains(forbidden), "{forbidden}");
        }
    }
    let flow = include_str!("flow.rs");
    for item in ["pub(super) struct Selection", "pub(super) struct Inputs"] {
        let at = flow.find(item).unwrap();
        let before = &flow[at.saturating_sub(80)..at];
        assert!(!before.contains("Debug"), "{item} must not derive Debug");
    }
    let card = include_str!("../health.rs");
    let at = card.find("pub(super) struct Card").unwrap();
    assert!(!card[at.saturating_sub(80)..at].contains("Debug"));
}
