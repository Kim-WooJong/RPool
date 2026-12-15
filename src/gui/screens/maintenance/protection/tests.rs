//! Pure tests: report readers, classification, evidence, request building and
//! the non-blocking slot. No child process is ever started (see runner::run).

use super::assess::{self, Class, Projection};
use super::report::{self, MSG_BAD_JSON, MSG_INCONSISTENT, MSG_WRONG_JOB, MSG_WRONG_LEVEL};
use super::request::{self, CheckLevel, Inputs, Key, Keys};
use super::runner::{Failure, Job};
use super::slot::Slot;
use super::text;
use crate::gui::i18n::tr;
use std::ffi::OsString;
use std::time::{Duration, Instant};

#[allow(clippy::too_many_arguments)]
fn gap(missing: u32, bad: u32, corrupt: u32, unchecked: u32, barely: bool, dup: bool, readability: &str, outage: &str) -> String {
    format!(
        r#"{{"unit":3,"required_rs_slots":4,"required_file_slots":2,"available":2,"missing":{missing},"bad_size":{bad},"corrupt":{corrupt},"unchecked":{unchecked},"group_below_recovery_threshold":false,"barely":{barely},"duplicate_object_slots":{dup},"unknown_failure_identity":false,"readability":"{readability}","one_outage":"{outage}"}}"#
    )
}

fn file(path: &str, readability: &str, outage: &str, gaps: &[String]) -> String {
    format!(
        r#"{{"path":"{path}","revision":"abc","archive":1,"packed":false,"unit_kind":"coding-group","readability":"{readability}","one_outage":"{outage}","gaps":[{}]}}"#,
        gaps.join(",")
    )
}

fn report_json(check: &str, hash: bool, checked: usize, files: &[String]) -> String {
    format!(
        r#"{{"epoch":null,"check":"{check}","hash_requested":{hash},"catalog_available":true,"checked_files":{checked},"excluded_partial_tail_events":0,"files_with_gaps":[{}]}}"#,
        files.join(",")
    )
}

fn sample() -> String {
    report_json(
        "size",
        false,
        9,
        &[
            file("z/unconfirmed.txt", "unconfirmed", "unconfirmed", &[gap(0, 0, 0, 2, false, false, "unconfirmed", "unconfirmed")]),
            file("b/damaged.txt", "readable", "survives-one", &[gap(1, 0, 0, 0, false, false, "readable", "survives-one")]),
            file("a/lost.txt", "unrecoverable", "not-applicable", &[gap(3, 0, 0, 0, false, false, "unrecoverable", "not-applicable")]),
            file("c/outage.txt", "readable", "fails-one", &[gap(0, 0, 0, 0, false, false, "readable", "fails-one")]),
            file("d/thin.txt", "readable", "survives-one", &[gap(0, 0, 0, 0, true, false, "readable", "survives-one")]),
        ],
    )
}

#[test]
fn confirmed_insufficiency_is_kept_apart_from_unconfirmed() {
    let data = report::files(sample().as_bytes(), CheckLevel::Size).unwrap();
    let order: Vec<(&str, Class)> = data.rows.iter().map(|r| (r.text.as_str(), r.class)).collect();
    assert_eq!(
        order,
        vec![
            ("a/lost.txt", Class::Unrecoverable),
            ("b/damaged.txt", Class::Damaged),
            ("c/outage.txt", Class::OutageRisk),
            ("d/thin.txt", Class::Thin),
            ("z/unconfirmed.txt", Class::Unconfirmed),
        ]
    );
    assert_eq!(data.tally.confirmed(), 4);
    assert_eq!(data.tally.count(Class::Unconfirmed), 1);
    assert_eq!((data.tally.checked, data.tally.with_gaps), (9, 5));
}

#[test]
fn an_unknown_status_value_is_unconfirmed_not_a_failure() {
    let json = report_json(
        "metadata",
        false,
        1,
        &[file("x", "from-the-future", "also-new", &[gap(0, 0, 0, 1, false, false, "from-the-future", "also-new")])],
    );
    let data = report::files(json.as_bytes(), CheckLevel::Metadata).unwrap();
    assert_eq!(data.rows[0].class, Class::Unconfirmed);
}

#[test]
fn files_reports_that_do_not_match_the_request_are_discarded() {
    let size = sample();
    assert_eq!(report::files(size.as_bytes(), CheckLevel::Full).err(), Some(MSG_WRONG_LEVEL));
    let truncated = &size[..size.len() / 2];
    assert_eq!(report::files(truncated.as_bytes(), CheckLevel::Size).err(), Some(MSG_BAD_JSON));
    // hash_requested must agree with the level
    let lying = report_json("full", false, 1, &[]);
    assert_eq!(report::files(lying.as_bytes(), CheckLevel::Full).err(), Some(MSG_INCONSISTENT));
    // more files with gaps than files checked
    let many = report_json("size", false, 0, &[file("x", "readable", "survives-one", &[])]);
    assert_eq!(report::files(many.as_bytes(), CheckLevel::Size).err(), Some(MSG_INCONSISTENT));
    assert!(report::files(b"  \n", CheckLevel::Size).is_err());
}

fn window(days: u64, status: &str, eta: Option<u64>) -> String {
    let eta = eta.map_or("null".to_string(), |d| d.to_string());
    format!(
        r#"{{"window_days":{days},"as_of_utc_day":20000,"observed_days":5,"missing_days":2,"comparable_days":5,"from_utc_day":19995,"through_utc_day":20000,"span_days":5,"net_occupied_change_bytes":500,"occupied_bytes_per_day":100.0,"estimated_days_to_zero_free":{eta},"projection_status":"{status}"}}"#
    )
}

fn trend_json(observed: bool, latest: u64, free: u64, total: u64, w7: &str, w30: &str) -> String {
    format!(
        r#"{{"observation_appended":{observed},"accounts":[],"day_units":"UTC days since 1970-01-01","latest_observation_unix":{latest},"latest_total_bytes":{total},"latest_free_bytes":{free},"windows":[{w7},{w30}],"metric":"m"}}"#
    )
}

#[test]
fn trend_estimates_age_with_the_observation_and_never_claim_a_guarantee() {
    let now = 1_800_000_000;
    let json = trend_json(
        false,
        now - 3600,
        10_000,
        100_000,
        &window(7, "linear-extrapolation", Some(20)),
        &window(30, "insufficient-comparable-coverage", None),
    );
    let report = report::trend(json.as_bytes(), false).unwrap();
    let c = assess::capacity(&report, now);
    assert_eq!(c.soonest_days, Some(20));
    assert!(!c.stale);
    // 10 % free is not below the low threshold, 20 days is "soon" not "urgent"
    assert_eq!(c.tone, crate::gui::widgets::StatusTone::Warning);

    let old = assess::capacity(&report, now + 3 * 86_400);
    assert!(old.stale);

    // the appended flag must match the request
    assert_eq!(report::trend(json.as_bytes(), true).err(), Some(MSG_INCONSISTENT));
    assert_eq!(Projection::parse("brand-new-status"), Projection::Unknown);
}

#[test]
fn a_zero_free_observation_is_urgent_even_without_growth() {
    let now = 1_800_000_000;
    let json = trend_json(
        false,
        now,
        0,
        100,
        &window(7, "observed-zero-free", Some(0)),
        &window(30, "observed-zero-free", Some(0)),
    );
    let c = assess::capacity(&report::trend(json.as_bytes(), false).unwrap(), now);
    assert_eq!(c.tone, crate::gui::widgets::StatusTone::Error);
    assert_eq!(c.soonest_days, Some(0));
}

fn receipt(kind: &str, outcome: &str, job: &str, finished: u64, integrity: &str, digest: bool) -> String {
    let digest = if digest { r#","inventory_digest":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef""# } else { "" };
    format!(
        r#"{{"version":1,"kind":"{kind}","outcome":"{outcome}","job":"{job}","requested":"latest","snapshot":"snap-1","started_unix":{started},"finished_unix":{finished},"integrity":"{integrity}","files":3,"directories":1,"logical_bytes":42,"unique_blobs":2{digest}}}"#,
        started = finished.saturating_sub(10)
    )
}

#[test]
fn only_a_restore_drill_counts_as_restore_evidence() {
    let now = 1_800_000_000;
    let lines = [
        receipt("verify", "ok", "docs", now - 100, "payloads_readable", true),
        receipt("restore_drill", "ok", "docs", now - 5_000_000, "restored_tree_matches_index", true),
        receipt("restore_drill", "ok", "docs", now - 4_000_000, "not_established", true),
        "not json".to_string(),
    ]
    .join("\n");
    let list = report::receipts(lines.as_bytes(), "docs").unwrap();
    assert_eq!((list.receipts.len(), list.skipped), (3, 1));
    let ev = assess::evidence(&list.receipts, now);
    assert_eq!(ev.verify.unwrap().age, 100);
    // the newer drill is not proof: its integrity is not_established
    assert_eq!(ev.drill.unwrap().age, 5_000_000);

    let only_verify = report::receipts(receipt("verify", "ok", "docs", now, "payloads_readable", true).as_bytes(), "docs").unwrap();
    assert!(assess::evidence(&only_verify.receipts, now).drill.is_none());
}

#[test]
fn receipts_from_the_future_or_another_job_are_not_trusted() {
    let now = 1_800_000_000;
    let future = report::receipts(receipt("verify", "ok", "docs", now + 86_400, "payloads_readable", true).as_bytes(), "docs").unwrap();
    let ev = assess::evidence(&future.receipts, now);
    assert!(ev.verify.is_none());
    assert_eq!(ev.untrusted, 1);
    let other = receipt("verify", "ok", "other", now, "payloads_readable", true);
    assert_eq!(report::receipts(other.as_bytes(), "docs").err(), Some(MSG_WRONG_JOB));
    assert_eq!(report::attempt(other.as_bytes(), "docs").err(), Some(MSG_WRONG_JOB));
    assert!(report::attempt(b"", "docs").unwrap().is_none());
}

#[test]
fn a_newer_failed_attempt_outranks_an_older_proof() {
    let now = 1_800_000_000;
    let list = report::receipts(receipt("verify", "ok", "docs", now - 1000, "payloads_readable", true).as_bytes(), "docs").unwrap();
    let ev = assess::evidence(&list.receipts, now);
    let failed = report::attempt(receipt("verify", "failed", "docs", now - 10, "not_established", false).as_bytes(), "docs").unwrap().unwrap();
    assert!(assess::attempt_blocks(&failed, &ev));
    let older = report::attempt(receipt("verify", "failed", "docs", now - 5000, "not_established", false).as_bytes(), "docs").unwrap().unwrap();
    assert!(!assess::attempt_blocks(&older, &ev));
}

fn inputs(pool: &str) -> Inputs {
    Inputs { pool: pool.into(), ..Inputs::default() }
}

/// A path that is absolute on the running OS (a drive letter is required on Windows).
fn abs(unix: &str) -> String {
    if cfg!(windows) { format!("C:{}", unix.replace('/', "\\")) } else { unix.to_string() }
}

fn strings(args: &[OsString]) -> Vec<String> {
    args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
}

#[test]
fn requests_cannot_turn_user_text_into_options() {
    let mut i = inputs("-odd");
    i.deep_path = "--observe".into();
    let spec = request::deep_spec(&i).unwrap();
    let args = strings(&spec.args);
    assert_eq!(args, ["protection", "files", "--check=full", "--path=--observe", "--", "-odd"]);
    assert_eq!(spec.timeout, Duration::from_secs(7200));

    let scan = strings(&request::scan_spec(&i).unwrap().args);
    assert_eq!(scan, ["protection", "files", "--check=size", "--", "-odd"]);

    let history = abs("/tmp/q.jsonl");
    i.history = history.clone();
    let observe = strings(&request::trend_spec(&i, true).unwrap().args);
    assert_eq!(observe, ["protection".to_string(), "trend".into(), format!("--history={history}"), "--observe".into(), "--".into(), "-odd".into()]);
    let offline = strings(&request::trend_spec(&i, false).unwrap().args);
    assert!(!offline.contains(&"--observe".to_string()));
}

#[test]
fn invalid_inputs_are_rejected_before_any_child_exists() {
    assert!(request::scan_spec(&Inputs::default()).is_err());
    let mut i = inputs("pool");
    assert!(request::trend_spec(&i, false).is_err());
    i.history = "relative/history.jsonl".into();
    assert!(request::trend_spec(&i, false).is_err());
    i.history = abs("/ok/history.jsonl");
    assert!(request::trend_spec(&i, false).is_ok());
    if cfg!(windows) {
        // rooted but without a drive is not an absolute local path
        i.history = "/ok/history.jsonl".into();
        assert!(request::trend_spec(&i, false).is_err());
        i.history = abs("/ok/history.jsonl");
    }
    i.workspace = "relative".into();
    assert!(request::scan_spec(&i).is_err());
    i.deep_path = "bad\npath".into();
    i.workspace.clear();
    assert!(request::deep_spec(&i).is_err());
    i.job = "Docs".into();
    assert!(request::receipt_specs(&i).is_err());
    i.job = "docs-1".into();
    let (list, last) = request::receipt_specs(&i).unwrap();
    assert_eq!(strings(&list.args), ["backup", "--pool=pool", "--name=docs-1", "receipts", "--limit=20"]);
    assert_eq!(strings(&last.args), ["backup", "--pool=pool", "--name=docs-1", "receipts", "--last-attempt"]);
}

#[test]
fn a_result_belongs_to_exactly_one_selection() {
    let mut i = inputs("a");
    i.workspace = "/w".into();
    let first = Keys::new(&i, "fp1");
    assert_ne!(first.scan, Keys::new(&inputs("b"), "fp1").scan);
    assert_ne!(first.scan, Keys::new(&i, "fp2").scan);
    // the scan does not depend on the history file; the trend and receipts do depend on the
    // saved definition (an edited pool must not inherit the old pool's result)
    i.history = "/h".into();
    assert_eq!(first.scan, Keys::new(&i, "fp1").scan);
    assert_ne!(Keys::new(&i, "fp1").trend, Keys::new(&i, "fp2").trend);
    assert_ne!(Keys::new(&i, "fp1").receipts, Keys::new(&i, "fp2").receipts);
    assert_ne!(first.trend, Keys::new(&i, "fp1").trend, "the trend is bound to its history file");
    assert_eq!(
        request::mismatch_reason(&first.scan, &Keys::new(&i, "fp2").scan),
        tr("an earlier definition of this pool")
    );
}

#[test]
fn untrusted_text_is_made_display_safe() {
    assert_eq!(text::clean("a\u{202E}b\nc", 10), "a\u{FFFD}b\u{FFFD}c");
    assert_eq!(text::clean("abcdef", 3), "abc…");
}

#[test]
fn a_query_never_blocks_the_caller_and_reports_its_failure() {
    let mut slot: Slot<u32> = Slot::default();
    let spec = request::scan_spec(&inputs("p")).unwrap();
    slot.start(Key::default(), Job::spawn("rclone".into(), spec, |_| Ok(1)));
    assert!(slot.running());
    let started = Instant::now();
    while slot.poll() {
        assert!(started.elapsed() < Duration::from_secs(5), "worker did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!slot.running() && slot.ok().is_none());
    assert!(matches!(slot.err().unwrap().failure, Failure::Start(_)));
}
