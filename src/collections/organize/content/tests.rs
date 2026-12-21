//! Synthetic in-memory fixtures only. No rclone, profile, pool or filesystem.
use super::*;
use crate::models::ShardKind;

fn classify(text: &str) -> Option<&'static str> {
    topics::classify(&mut text.as_bytes().to_vec())
}

fn shard(size: u64) -> Shard {
    Shard {
        index: 0,
        offset: 0,
        size,
        remote: "r:".into(),
        object: "r:a/shards/00000000.bin".into(),
        blake3: "0".repeat(64),
        kind: ShardKind::Data,
        group: 0,
        slot: 0,
    }
}

#[test]
fn only_small_ordinary_text_names_are_admissible() {
    assert!(admissible("Docs/one.TXT", 1));
    assert!(admissible("Docs/sub/one.Md", MAX_FILE));
    assert!(!admissible("Docs/one.txt", 0));
    assert!(!admissible("Docs/one.md", MAX_FILE + 1));
    for path in [
        "one.txt",
        "Docs/../one.md",
        "Docs/.hidden.md",
        "Docs/.md",
        "Docs/password.md",
        "Docs/CONFIDENTIAL notes.md",
        "Docs/me@example.invalid.txt",
        "Docs/one.txt.pdf",
        "Docs/archive.zip",
        "restic/one.md",
    ] {
        assert!(!admissible(path, 20), "{path}");
    }
    assert!(digest_form(&"a1".repeat(32)));
    assert!(!digest_form(&"A1".repeat(32)));
    assert!(!digest_form(&"a".repeat(63)));
}

#[test]
fn categories_need_one_subject_and_independent_detail() {
    for (ko, en, label) in [
        ("# 회의록\n참석자와 안건", "\u{feff}MEETING Minutes\r\nAgenda", "회의록"),
        ("실험의 결과를 분석", "Research methods", "연구자료"),
        ("여행 일정과 숙소", "Trip: flight and hotel", "여행계획"),
        ("레시피와 재료", "Recipe: ingredients", "요리법"),
        ("개발 문서: 빌드 방법", "Software deployment", "개발문서"),
    ] {
        assert_eq!(classify(ko), Some(label));
        assert_eq!(classify(en), Some(label));
    }
    for text in [
        "",
        "meeting meeting",
        "premeeting agenda",
        "회의록",
        "연구 회의 안건",
        "meeting agenda recipe ingredients",
    ] {
        assert_eq!(classify(text), None, "{text}");
    }
    let labels: Vec<_> = topics::RULES.iter().map(|r| r.label).collect();
    assert_eq!(labels, ["회의록", "연구자료", "여행계획", "요리법", "개발문서"]);
}

#[test]
fn binary_disguised_or_sensitive_text_is_never_positive() {
    for tail in [
        "\0",
        "\u{202e}",
        "\u{200b}",
        "\u{feff}",
        "\u{7f}",
        "API_KEY",
        "private-key",
        "Access TOKEN",
        "PIN 1234",
        "주민 등록 번호",
        "비밀번호",
        "계좌",
        "진료 기록",
        "name@example.invalid",
        "000-0000-0000",
        "Phone number",
        "DO NOT SHARE",
        "abcdefghijklmnopqrstuvwxyz0123",
    ] {
        assert_eq!(classify(&format!("Meeting agenda\n{tail}")), None, "{tail:?}");
    }
    assert_eq!(classify("%PDF-1.7 meeting agenda"), None);
    assert_eq!(classify("#!/bin/sh\nmeeting agenda"), None);
    assert_eq!(topics::classify(&mut b"meeting agenda\xff".to_vec()), None);
    let mut large = b"meeting agenda".to_vec();
    large.resize(MAX_FILE as usize, b' ');
    assert_eq!(topics::classify(&mut large), Some("회의록"));
    large.push(b' ');
    assert_eq!(topics::classify(&mut large), None);
}

#[test]
fn budget_is_charged_before_reads_and_never_exceeded() {
    let mut b = Budget::default();
    assert!(!b.admit(MAX_TOTAL + 1, 1));
    assert!(!b.admit(1, MAX_RANGES + 1));
    for _ in 0..MAX_PROBES {
        assert!(b.admit(1, 1));
    }
    assert!(b.exhausted() && !b.admit(1, 1));
    assert_eq!((b.probes, b.ranges, b.bytes), (MAX_PROBES, MAX_PROBES, MAX_PROBES as u64));
    let mut b = Budget::default();
    assert!(b.admit(MAX_TOTAL, 1) && b.exhausted());
}

#[test]
fn fetch_requires_exact_lengths_and_verification_is_by_file_digest() {
    let (a, c) = (shard(4), shard(3));
    let plan = [
        Span { shard: &a, start: 1, len: 3 },
        Span { shard: &c, start: 0, len: 2 },
    ];
    let source = b"xabcdefg";
    let body = fetch(&plan, 5, |s, start, len| {
        let base = if std::ptr::eq(s, &a) { 0 } else { 4 };
        let from = (base + start) as usize;
        Ok(source[from..from + len as usize].to_vec())
    })
    .ok()
    .map(|b| b.to_vec());
    assert_eq!(body.as_deref(), Some(&b"abcde"[..]));
    let hash = blake3::hash(b"abcde").to_hex().to_string();
    assert!(verified(b"abcde", &hash) && !verified(b"abcdf", &hash));
    assert!(matches!(
        fetch(&plan, 5, |_, _, len| Ok(vec![0; len as usize - 1])),
        Err(Problem::Unavailable)
    ));
    assert!(matches!(
        fetch(&plan, 6, |_, _, len| Ok(vec![0; len as usize])),
        Err(Problem::Unavailable)
    ));
    assert!(matches!(
        fetch(&plan, 5, |_, _, _| Err(anyhow::anyhow!("offline"))),
        Err(Problem::Unavailable)
    ));
}

#[test]
fn text_is_refused_without_explicit_opt_in_or_with_other_strategies() {
    let q = Query {
        pool: "p".into(),
        folder: "Docs".into(),
        ..Query::default()
    };
    assert!(matches!(inspect("never-run", &q, false), Err(Problem::Input)));
    for bad in [
        Query { by: By::Content, ..q.clone() },
        Query { by: By::Project, ..q.clone() },
        Query { label: Some("x".into()), extension: Some("md".into()), ..q.clone() },
        Query { move_to: Some("Out".into()), ..q.clone() },
    ] {
        assert!(matches!(inspect("never-run", &bad, true), Err(Problem::Input)));
    }
}
