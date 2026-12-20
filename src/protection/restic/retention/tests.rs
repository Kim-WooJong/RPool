//! Synthetic boundary fixtures only: no repository, tool, credential or network.
use super::footprint::{scan_tree, Footprint};
use super::plan::{self, decide};
use super::*;
use chrono::DateTime;
use clap::{CommandFactory, Parser};
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    rules: Rules,
}

fn id(n: u64) -> String {
    format!("{n:064x}")
}

fn ts(s: &str) -> i64 {
    DateTime::parse_from_rfc3339(s).unwrap().timestamp()
}

fn now() -> u64 {
    u64::try_from(ts("2026-12-21T00:00:00Z")).unwrap()
}

fn copy(s: &Snapshot) -> Snapshot {
    Snapshot {
        id: s.id.clone(),
        time: s.time.clone(),
    }
}

fn snap(n: u64, time: &str) -> Snapshot {
    Snapshot {
        id: id(n),
        time: time.to_owned(),
    }
}

fn drills(ns: &[u64]) -> BTreeSet<String> {
    ns.iter().map(|n| id(*n)).collect()
}

/// Only the unconditional protections remain.
fn zero() -> Rules {
    Rules {
        keep_last: 0,
        keep_daily: 0,
        keep_weekly: 0,
        keep_monthly: 0,
        keep_yearly: 0,
        keep_within_days: 0,
        protect_verified: Protect::All,
    }
}

fn number(row: &plan::Row) -> u64 {
    u64::from_str_radix(&row.id, 16).unwrap()
}

fn kept(plan: &Plan) -> Vec<u64> {
    let mut v: Vec<u64> = plan.rows.iter().filter(|r| r.kept != 0).map(number).collect();
    v.sort_unstable();
    v
}

fn gone(plan: &Plan) -> Vec<u64> {
    let mut v: Vec<u64> = plan.rows.iter().filter(|r| r.kept == 0).map(number).collect();
    v.sort_unstable();
    v
}

fn flags(plan: &Plan, n: u64) -> u16 {
    plan.rows.iter().find(|r| r.id == id(n)).unwrap().kept
}

fn run(entries: &[Snapshot], verified: &[u64], rules: &Rules) -> Plan {
    decide(entries, &drills(verified), rules, now()).unwrap()
}

#[test]
fn newest_and_the_last_verified_copy_survive_empty_rules() {
    let entries = [
        snap(1, "2026-12-01T00:00:00Z"),
        snap(2, "2026-12-02T00:00:00Z"),
        snap(3, "2026-12-03T00:00:00Z"),
    ];
    let p = run(&entries, &[1], &zero());
    assert!(p.blockers.is_empty());
    assert_eq!(kept(&p), [1, 3]);
    assert_eq!(gone(&p), [2]);
    assert_eq!(flags(&p, 3), plan::NEWEST);
    assert_eq!(flags(&p, 1), plan::VERIFIED);
}

#[test]
fn missing_or_unmatched_evidence_blocks_without_counts() {
    let entries = [snap(1, "2026-12-01T00:00:00Z"), snap(2, "2026-12-02T00:00:00Z")];
    let cases: [&[u64]; 2] = [&[], &[99]];
    for verified in cases {
        let p = run(&entries, verified, &Rules::default());
        assert_eq!(p.blockers, ["no_verified_evidence"]);
        assert_eq!(p.unmatched_drills, verified.len() as u64);
        let out = render(&p, &Rules::default(), now(), Value::Null);
        assert_eq!(out["status"], "blocked");
        assert_eq!(out["actionable"], false);
        assert!(out["plan"].is_null() && out["reclaim"].is_null());
        assert!(!out.to_string().contains("forget_candidates"));
    }
}

#[test]
fn all_or_only_the_newest_verified_snapshot_is_protected() {
    let entries: Vec<_> = (1..=4)
        .map(|n| snap(n, &format!("2026-12-0{n}T00:00:00Z")))
        .collect();
    let all = run(&entries, &[1, 2], &zero());
    assert_eq!(kept(&all), [1, 2, 4]);
    let latest = run(
        &entries,
        &[1, 2],
        &Rules {
            protect_verified: Protect::Latest,
            ..zero()
        },
    );
    assert_eq!(kept(&latest), [2, 4]);
    assert_eq!(gone(&latest), [1, 3]);
    let out = render(&latest, &zero(), now(), reclaim::none());
    assert_eq!(out["plan"]["verified_candidates"], 1);
    assert_eq!(out["plan"]["verified_kept"], 1);
}

#[test]
fn newest_verified_is_kept_even_when_unverified_snapshots_are_newer() {
    let entries = [
        snap(1, "2026-12-01T00:00:00Z"),
        snap(2, "2026-12-10T00:00:00Z"),
        snap(3, "2026-12-11T00:00:00Z"),
        snap(4, "2026-12-12T00:00:00Z"),
    ];
    let p = run(
        &entries,
        &[1, 2],
        &Rules {
            protect_verified: Protect::Latest,
            ..zero()
        },
    );
    assert_eq!(kept(&p), [2, 4]);
    let out = render(&p, &zero(), now(), reclaim::none());
    assert_eq!(out["snapshots"]["newer_than_last_verified"], 2);
}

#[test]
fn daily_buckets_use_utc_days_not_the_recorded_offset() {
    let entries = [
        // 2026-12-11T04:30Z although written as December 10 local time.
        snap(1, "2026-12-10T23:30:00-05:00"),
        snap(2, "2026-12-11T10:00:00Z"),
        snap(3, "2026-12-10T23:59:59Z"),
        snap(4, "2026-12-10T00:00:00Z"),
        snap(5, "2026-12-09T23:59:59Z"),
    ];
    let p = run(
        &entries,
        &[2],
        &Rules {
            keep_daily: 2,
            ..zero()
        },
    );
    assert_eq!(kept(&p), [2, 3]);
    assert_eq!(flags(&p, 2), plan::NEWEST | plan::DAILY | plan::VERIFIED);
    assert_eq!(flags(&p, 3), plan::DAILY);
    assert_eq!(gone(&p), [1, 4, 5]);
}

#[test]
fn days_are_counted_among_populated_days_like_restic() {
    let entries = [
        snap(1, "2026-12-20T12:00:00Z"),
        snap(2, "2026-12-10T12:00:00Z"),
        snap(3, "2026-12-01T12:00:00Z"),
    ];
    let p = run(
        &entries,
        &[1],
        &Rules {
            keep_daily: 2,
            ..zero()
        },
    );
    assert_eq!(kept(&p), [1, 2]);
}

#[test]
fn iso_weeks_start_on_monday_and_span_the_year_end() {
    let weekly = |entries: &[Snapshot], verified: u64, n: u32| {
        run(
            entries,
            &[verified],
            &Rules {
                keep_weekly: n,
                ..zero()
            },
        )
    };
    let monday = [
        snap(1, "2026-01-05T00:00:00Z"),
        snap(2, "2026-01-04T23:59:59Z"),
        snap(3, "2026-01-04T00:00:00Z"),
    ];
    let p = weekly(&monday, 1, 2);
    assert_eq!(kept(&p), [1, 2]);
    assert_eq!(gone(&p), [3]);
    // Thursday 2026-12-31 and Friday 2027-01-01 share ISO week 53 of 2026.
    let turn = [
        snap(4, "2027-01-01T12:00:00Z"),
        snap(5, "2026-12-31T12:00:00Z"),
    ];
    let end = decide(&turn, &drills(&[4]), &Rules { keep_weekly: 2, ..zero() }, now()).unwrap();
    assert!(end.blockers.contains(&"snapshot_in_future"));
    let later = ts("2027-02-01T00:00:00Z") as u64;
    let week = decide(&turn, &drills(&[4]), &Rules { keep_weekly: 2, ..zero() }, later).unwrap();
    assert_eq!(kept(&week), [4]);
    let month = decide(
        &turn,
        &drills(&[4]),
        &Rules {
            keep_weekly: 2,
            keep_monthly: 2,
            ..zero()
        },
        later,
    )
    .unwrap();
    assert_eq!(kept(&month), [4, 5]);
    let year = decide(
        &turn,
        &drills(&[4]),
        &Rules {
            keep_yearly: 2,
            ..zero()
        },
        later,
    )
    .unwrap();
    assert_eq!(kept(&year), [4, 5]);
}

#[test]
fn month_buckets_split_exactly_at_utc_midnight() {
    let entries = [
        snap(1, "2026-12-01T00:00:00Z"),
        snap(2, "2026-11-30T23:59:59Z"),
        snap(3, "2026-11-01T00:00:00Z"),
    ];
    let p = run(
        &entries,
        &[1],
        &Rules {
            keep_monthly: 2,
            ..zero()
        },
    );
    assert_eq!(kept(&p), [1, 2]);
}

#[test]
fn ties_are_deterministic_and_independent_of_input_order() {
    let base = [
        snap(1, "2026-12-20T00:00:00Z"),
        snap(2, "2026-12-20T00:00:00Z"),
        snap(3, "2026-12-20T00:00:00Z"),
        snap(4, "2026-12-10T12:00:00Z"),
        snap(5, "2026-12-10T12:00:00Z"),
    ];
    let rules = Rules {
        keep_daily: 2,
        ..zero()
    };
    let summary = |entries: &[Snapshot]| -> Vec<(String, u16)> {
        run(entries, &[1], &rules)
            .rows
            .into_iter()
            .map(|r| (r.id, r.kept))
            .collect()
    };
    let expected = summary(&base);
    let mut reversed: Vec<Snapshot> = base.iter().map(copy).collect();
    reversed.reverse();
    let mut rotated: Vec<Snapshot> = base.iter().map(copy).collect();
    rotated.rotate_left(2);
    assert_eq!(summary(&reversed), expected);
    assert_eq!(summary(&rotated), expected);
    // Every snapshot at the newest instant is protected; among the older tie
    // the lower ID is the bucket representative.
    let p = run(&base, &[1], &rules);
    assert_eq!(kept(&p), [1, 2, 3, 4]);
    assert_eq!(gone(&p), [5]);
}

#[test]
fn sub_second_precision_orders_snapshots() {
    let entries = [
        snap(1, "2026-12-20T00:00:00.100Z"),
        snap(2, "2026-12-20T00:00:00.900Z"),
    ];
    let p = run(&entries, &[1], &zero());
    assert_eq!(p.rows[0].id, id(2));
    assert_eq!(kept(&p), [1, 2]);
    let p = run(&entries, &[2], &Rules { keep_last: 1, ..zero() });
    assert_eq!(kept(&p), [2]);
}

#[test]
fn an_implausible_clock_or_snapshot_time_blocks() {
    let entries = [snap(1, "2026-12-20T00:00:00Z")];
    for bad in [0, 1_000, u64::MAX] {
        let p = decide(&entries, &drills(&[1]), &zero(), bad).unwrap();
        assert_eq!(p.blockers, ["clock_implausible"]);
        assert!(p.now.is_none());
    }
    let near = [snap(1, "2026-12-21T00:03:20Z")];
    assert!(run(&near, &[1], &zero()).blockers.is_empty());
    let far = [snap(1, "2026-12-21T00:05:01Z")];
    assert_eq!(run(&far, &[1], &zero()).blockers, ["snapshot_in_future"]);
    let old = [snap(1, "1999-12-31T23:59:59Z")];
    assert_eq!(
        run(&old, &[1], &zero()).blockers,
        ["snapshot_time_implausible"]
    );
}

#[test]
fn keep_within_is_measured_from_the_evaluation_time_inclusively() {
    let entries = [
        snap(10, "2026-12-11T00:00:00Z"),
        snap(11, "2026-12-10T23:59:59Z"),
        snap(12, "2026-12-12T00:00:00Z"),
        snap(13, "2026-12-20T00:00:00Z"),
    ];
    let p = run(
        &entries,
        &[13],
        &Rules {
            keep_within_days: 10,
            ..zero()
        },
    );
    assert_eq!(kept(&p), [10, 12, 13]);
    assert_eq!(gone(&p), [11]);
    assert_eq!(flags(&p, 10), plan::WITHIN);
}

#[test]
fn extreme_values_do_not_overflow() {
    let entries = [
        snap(1, "9999-12-31T23:59:59Z"),
        snap(2, "2026-12-20T00:00:00Z"),
    ];
    let max = Rules {
        keep_last: MAX_COUNT,
        keep_daily: MAX_COUNT,
        keep_weekly: MAX_COUNT,
        keep_monthly: MAX_COUNT,
        keep_yearly: MAX_COUNT,
        keep_within_days: MAX_DAYS,
        protect_verified: Protect::Latest,
    };
    for at in [now(), u64::try_from(i64::MAX).unwrap()] {
        let p = decide(&entries, &drills(&[2]), &max, at).unwrap();
        assert_eq!(kept(&p), [1, 2]);
    }
}

#[test]
fn malformed_evidence_is_an_error_not_a_blocker() {
    let ok = snap(1, "2026-12-01T00:00:00Z");
    let check = |entries: &[Snapshot], d: &BTreeSet<String>| {
        decide(entries, d, &zero(), now()).err()
    };
    let none = BTreeSet::new();
    let dup = [copy(&ok), copy(&ok)];
    assert_eq!(check(&dup, &none), Some(Problem::Output));
    for bad in [
        "abc".to_owned(),
        id(0xa).to_uppercase(),
        "0".repeat(64),
        format!("{}g", "a".repeat(63)),
    ] {
        let entry = Snapshot {
            id: bad.clone(),
            time: ok.time.clone(),
        };
        assert_eq!(check(&[entry], &none), Some(Problem::Output));
        let mut d = BTreeSet::new();
        d.insert(bad);
        assert_eq!(check(&[copy(&ok)], &d), Some(Problem::Output));
    }
    let long = format!("2026-12-01T00:00:00.{}Z", "1".repeat(40));
    for time in [
        "yesterday",
        "2026-12-01",
        "2026-12-01T00:00:00",
        "2026-12-01T00:00:00Z\n",
        long.as_str(),
    ] {
        assert_eq!(
            check(&[snap(1, time)], &none),
            Some(Problem::Output),
            "{time}"
        );
    }
    let many: Vec<_> = (1..=4097u64).map(|n| snap(n, "2026-12-01T00:00:00Z")).collect();
    assert_eq!(check(&many, &none), Some(Problem::Limit));
    let records: BTreeSet<String> = (1..=65_537u64).map(id).collect();
    assert_eq!(check(&[copy(&ok)], &records), Some(Problem::Limit));
    let over = Rules {
        keep_daily: MAX_COUNT + 1,
        ..zero()
    };
    assert_eq!(
        decide(&[copy(&ok)], &none, &over, now()).err(),
        Some(Problem::Limit)
    );
    let over = Rules {
        keep_within_days: MAX_DAYS + 1,
        ..zero()
    };
    assert_eq!(
        decide(&[copy(&ok)], &none, &over, now()).err(),
        Some(Problem::Limit)
    );
}

#[test]
fn the_largest_listing_is_bounded_and_keeps_period_counts() {
    let entries: Vec<_> = (0..4096u64)
        .map(|n| {
            let t = DateTime::from_timestamp(1_700_000_000 + 3_600 * i64::try_from(n).unwrap(), 0)
                .unwrap();
            snap(n + 1, &t.to_rfc3339())
        })
        .collect();
    let p = run(
        &entries,
        &[1],
        &Rules {
            keep_daily: 7,
            ..zero()
        },
    );
    assert_eq!(by(&p, plan::DAILY), 7);
    assert_eq!(flags(&p, 1), plan::VERIFIED);
    assert_eq!(p.candidates(), 4096 - 8);
}

#[test]
fn an_empty_listing_is_known_nothing_not_a_blocker() {
    let p = run(&[], &[], &Rules::default());
    assert!(p.blockers.is_empty());
    let out = render(&p, &Rules::default(), now(), reclaim::none());
    assert_eq!(out["status"], "nothing_to_forget");
    assert_eq!(out["actionable"], false);
    assert_eq!(out["plan"]["forget_candidates"], 0);
    assert!(out["snapshots"]["newest_time"].is_null());
}

#[test]
fn rendered_plan_reports_impact_and_never_identifiers() {
    let entries = [
        snap(1, "2026-10-01T00:00:00Z"),
        snap(2, "2026-12-10T00:00:00Z"),
        snap(3, "2026-12-20T00:00:00Z"),
    ];
    let p = run(&entries, &[2], &zero());
    let fp = Footprint {
        pack_files: 1,
        pack_bytes: 100,
        packs: vec![(Some(u64::try_from(ts("2026-10-01T01:00:00Z")).unwrap()), 100)],
        snapshot_files: 3,
        snapshot_bytes: 30,
        snapshots: (1..=3).map(|n| (id(n), 10)).collect(),
        ..Footprint::default()
    };
    let out = render(&p, &zero(), now(), reclaim::estimate(&p, Some(&fp)));
    assert_eq!(out["status"], "candidates_available");
    assert_eq!(out["actionable"], true);
    assert_eq!(out["plan"]["keep"], 2);
    assert_eq!(out["plan"]["forget_candidates"], 1);
    assert_eq!(out["plan"]["verified_kept"], 1);
    assert_eq!(out["plan"]["unverified_kept"], 1);
    assert_eq!(out["plan"]["kept_by"]["newest"], 1);
    assert_eq!(out["plan"]["history_days_before"], 80);
    assert_eq!(out["plan"]["history_days_after"], 10);
    assert_eq!(out["plan"]["oldest_candidate_time"], ts("2026-10-01T00:00:00Z"));
    assert_eq!(out["snapshots"]["newest_verified_age_days"], 11);
    assert_eq!(out["rules"]["always_keep_newest"], true);
    let text = out.to_string();
    for n in 1..=3 {
        assert!(!text.contains(&id(n)));
    }
    assert!(!text.contains('/') && !text.contains('\\'));
    let mut run_len = 0;
    for b in text.bytes() {
        run_len = if b.is_ascii_hexdigit() { run_len + 1 } else { 0 };
        assert!(run_len < 32, "long hexadecimal token in output");
    }
}

fn estimate_fixture(fp: Option<&Footprint>) -> Value {
    let entries = [
        snap(1, "2026-12-01T00:00:00Z"),
        snap(2, "2026-12-10T00:00:00Z"),
        snap(3, "2026-12-20T00:00:00Z"),
    ];
    let p = run(&entries, &[2], &zero());
    assert_eq!(gone(&p), [1]);
    reclaim::estimate(&p, fp)
}

fn at(s: &str) -> Option<u64> {
    Some(u64::try_from(ts(s)).unwrap())
}

fn sized() -> Footprint {
    Footprint {
        pack_files: 4,
        pack_bytes: 2000,
        packs: vec![
            (at("2026-12-01T01:00:00Z"), 1000),
            (at("2026-12-10T00:00:10Z"), 500),
            (at("2026-12-20T00:00:05Z"), 300),
            (at("2026-11-01T00:00:00Z"), 200),
        ],
        index_files: 2,
        index_bytes: 40,
        snapshot_files: 3,
        snapshot_bytes: 31,
        snapshots: [(1, 7), (2, 11), (3, 13)]
            .into_iter()
            .map(|(n, len)| (id(n), len))
            .collect(),
        key_files: 1,
    }
}

#[test]
fn reclaim_is_a_labelled_range_from_inventory() {
    let out = estimate_fixture(Some(&sized()));
    assert_eq!(out["status"], "estimated");
    assert_eq!(out["guarantee"], "estimate-only");
    assert_eq!(out["min_bytes"], 7);
    assert_eq!(out["likely_max_bytes"], 1007);
    assert_eq!(out["ceiling_bytes"], 2047);
    assert_eq!(out["pack_attribution"]["candidate_window_bytes"], 1000);
    assert_eq!(out["pack_attribution"]["unplaced_bytes"], 200);
    assert_eq!(out["inventory"]["pack_bytes"], 2000);
}

#[test]
fn a_pack_at_a_shared_instant_is_credited_to_the_candidate_upper_estimate() {
    // Snapshot 1 (candidate) and 2 (verified, kept) share one instant.
    let entries = [
        snap(1, "2026-12-05T00:00:00Z"),
        snap(2, "2026-12-05T00:00:00Z"),
        snap(3, "2026-12-20T00:00:00Z"),
    ];
    let p = run(&entries, &[2], &zero());
    assert_eq!(gone(&p), [1]);
    let mut fp = sized();
    fp.packs = vec![(at("2026-12-05T00:00:00Z"), 100), (at("2026-12-20T00:00:30Z"), 100)];
    fp.pack_bytes = 200;
    let out = reclaim::estimate(&p, Some(&fp));
    assert_eq!(out["pack_attribution"]["candidate_window_bytes"], 100);
    assert_eq!(out["pack_attribution"]["kept_window_bytes"], 100);
}

#[test]
fn uninformative_pack_times_drop_the_likely_figure_only() {
    let mut fp = sized();
    // Rewritten long after the newest backup, or without a time at all.
    fp.packs = vec![
        (at("2027-03-01T00:00:00Z"), 600),
        (None, 600),
        (at("2026-12-01T01:00:00Z"), 100),
    ];
    fp.pack_bytes = 1300;
    let out = estimate_fixture(Some(&fp));
    assert!(out["likely_max_bytes"].is_null());
    assert!(out["likely_basis"].is_null());
    assert!(out["pack_attribution"].is_null());
    assert_eq!(out["min_bytes"], 7);
    assert_eq!(out["ceiling_bytes"], 1300 + 40 + 7);
}

#[test]
fn unknown_sizes_are_null_not_zero() {
    let out = estimate_fixture(None);
    assert_eq!(out["status"], "unknown");
    for key in ["min_bytes", "likely_max_bytes", "ceiling_bytes"] {
        assert!(out[key].is_null(), "{key}");
    }
    let mut fp = sized();
    fp.snapshots.remove(&id(1));
    let out = estimate_fixture(Some(&fp));
    assert!(out["min_bytes"].is_null() && out["likely_max_bytes"].is_null());
    // Falls back to the whole snapshot directory, which is still an upper bound.
    assert_eq!(out["ceiling_bytes"], 2000 + 40 + 31);
}

#[test]
fn byte_totals_that_overflow_are_unknown() {
    let mut fp = sized();
    fp.pack_bytes = u64::MAX;
    let out = estimate_fixture(Some(&fp));
    assert!(out["ceiling_bytes"].is_null());
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in ["keys", "index", "snapshots", "data"] {
        fs::create_dir(dir.path().join(name)).unwrap();
    }
    dir
}

fn put(root: &Path, rel: &str, len: usize, modified: Option<u64>) {
    let path = root.join(rel);
    fs::write(&path, vec![0u8; len]).unwrap();
    if let Some(t) = modified {
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(t))
            .unwrap();
    }
}

fn layout(root: &Path) {
    fs::create_dir(root.join("data/ab")).unwrap();
    fs::create_dir(root.join("data/cd")).unwrap();
    put(root, &format!("keys/{}", id(9)), 4, None);
    put(root, &format!("index/{}", id(8)), 10, None);
    put(root, &format!("snapshots/{}", id(1)), 3, None);
    put(root, &format!("snapshots/{}", id(2)), 5, None);
    put(root, &format!("data/ab/ab{}", "1".repeat(62)), 100, Some(1_000));
    put(root, &format!("data/cd/cd{}", "2".repeat(62)), 50, None);
    put(root, "data/.DS_Store", 1, None);
}

#[test]
fn inventory_sums_regular_files_and_keeps_names_in_process() {
    let dir = repo();
    layout(dir.path());
    let fp = scan_tree(dir.path(), &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!((fp.key_files, fp.index_files, fp.index_bytes), (1, 1, 10));
    assert_eq!((fp.snapshot_files, fp.snapshot_bytes), (2, 8));
    assert_eq!(fp.snapshots[&id(2)], 5);
    assert_eq!((fp.pack_files, fp.pack_bytes), (2, 150));
    assert!(fp.packs.contains(&(Some(1_000), 100)));
    assert!(fp.packs.iter().any(|(m, len)| m.is_some() && *len == 50));
}

#[test]
fn an_empty_repository_is_known_zero_but_a_missing_layout_is_unknown() {
    let dir = repo();
    let fp = scan_tree(dir.path(), &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!((fp.pack_bytes, fp.snapshot_bytes, fp.index_bytes), (0, 0, 0));
    fs::remove_dir(dir.path().join("data")).unwrap();
    assert!(scan_tree(dir.path(), &AtomicBool::new(false)).unwrap().is_none());
}

#[test]
fn layout_irregularities_make_the_inventory_unknown() {
    let cancel = AtomicBool::new(false);
    let unknown = |edit: &dyn Fn(&Path)| {
        let dir = repo();
        layout(dir.path());
        edit(dir.path());
        assert!(scan_tree(dir.path(), &cancel).unwrap().is_none());
    };
    unknown(&|r: &Path| put(r, "index/junk", 1, None));
    unknown(&|r: &Path| put(r, &format!("index/{}", id(0xa).to_uppercase()), 1, None));
    unknown(&|r: &Path| fs::create_dir(r.join("index").join(id(7))).unwrap());
    unknown(&|r: &Path| put(r, &format!("data/ab/cd{}", "3".repeat(62)), 1, None));
    unknown(&|r: &Path| fs::create_dir(r.join("data/EF")).unwrap());
    unknown(&|r: &Path| fs::create_dir(r.join("data/zz")).unwrap());
    unknown(&|r: &Path| put(r, "data/ef", 1, None));
    #[cfg(unix)]
    unknown(&|r: &Path| {
        std::os::unix::fs::symlink(r.join("keys"), r.join("index").join(id(7))).unwrap();
    });
}

#[test]
fn cancellation_is_an_error_never_an_estimate() {
    let dir = repo();
    layout(dir.path());
    let stop = AtomicBool::new(true);
    assert_eq!(
        scan_tree(dir.path(), &stop).err(),
        Some(Problem::Cancelled)
    );
}

#[test]
fn options_have_bounded_defaults_and_no_id_or_path_input() {
    Cli::command().debug_assert();
    assert_eq!(Cli::try_parse_from(["x"]).unwrap().rules, Rules::default());
    let rules = Cli::try_parse_from([
        "x",
        "--keep-last=1",
        "--keep-daily",
        "0",
        "--keep-weekly",
        "2",
        "--keep-monthly",
        "3",
        "--keep-yearly",
        "4",
        "--keep-within-days",
        "30",
        "--protect-verified",
        "latest",
    ])
    .unwrap()
    .rules;
    assert_eq!(
        rules,
        Rules {
            keep_last: 1,
            keep_daily: 0,
            keep_weekly: 2,
            keep_monthly: 3,
            keep_yearly: 4,
            keep_within_days: 30,
            protect_verified: Protect::Latest,
        }
    );
    for bad in [
        &["--keep-last", "10001"][..],
        &["--keep-daily", "-1"],
        &["--keep-weekly", "x"],
        &["--keep-within-days", "36501"],
        &["--protect-verified", "none"],
        &["--protect-verified", "everything"],
        &["--snapshot", "abc"],
        &["--keep-id", "abc"],
        &["--path", "/repo"],
        &["--forget"],
        &["--prune"],
    ] {
        let argv = std::iter::once("x").chain(bad.iter().copied());
        assert!(Cli::try_parse_from(argv).is_err(), "{bad:?}");
    }
    assert!(!format!("{rules:?}").contains('/'));
}
