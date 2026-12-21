use super::*;
use crate::collections::organize::{self, content::inspect, By, Problem, Query};

fn docs() -> Query {
    Query {
        pool: POOL.into(),
        folder: "Docs".into(),
        ..Query::default()
    }
}

fn unchanged(tool: &str) {
    let view = crate::collections::load(tool, POOL).ok().expect("collection read");
    assert!(view.entries.is_empty() && view.pending == 0);
}

#[test]
#[ignore = "private crypt test, run alone"]
fn 본문_동의와_범위_민감항목_보류() {
    let dir = root();
    let temp = dir.path();
    let tool = rclone();
    let (a, _b) = setup(temp, &tool);
    a.activate();
    let drive = open(&tool, &temp.join("pc-a/workspace"), "PC-A");
    let files: &[(&str, &[u8])] = &[
        ("Docs/Note-A.MD", "\u{feff}회의에서 안건을 논의".as_bytes()),
        ("Docs/Note-B.txt", b"RESEARCH methods"),
        ("Docs/Mixed.md", b"meeting agenda travel"),
        ("Docs/Weak.txt", b"meeting"),
        ("Docs/Late.txt", b"meeting agenda\nA.P.I_KEY"),
        ("Docs/Spaced.md", "요리 재료\n개 인 정 보".as_bytes()),
        ("Docs/Numbers.txt", b"trip hotel 123-456-789"),
        ("Docs/Invalid.txt", b"recipe oven\xff"),
        ("Docs/Payroll.md", b"trip departure"),
        ("Docs/Note-C.csv", b"meeting minutes"),
        ("Docs/Sub/Note-D.md", b"recipe oven"),
        ("DocsExtra/Note-E.md", b"trip flight"),
    ];
    for &(path, body) in files {
        queue(&drive, path, body);
    }
    assert!(drive.sync().is_ok());
    let q = docs();
    assert!(matches!(inspect(&tool, &q, false), Err(Problem::Input)));
    for invalid in [
        Query { by: By::Project, ..docs() },
        Query { label: Some("Work".into()), extension: Some("md".into()), ..docs() },
        Query { move_to: Some("Elsewhere".into()), ..docs() },
    ] {
        assert!(matches!(inspect(&tool, &invalid, true), Err(Problem::Input)));
    }
    let report = inspect(&tool, &q, true).unwrap();
    assert_eq!((report.rows.len(), report.held, report.more), (2, 8, 0));
    // Body-level holds cost bytes; restricted names and other extensions do not.
    assert_eq!(report.bytes, files[..8].iter().map(|f| f.1.len() as u64).sum::<u64>());
    for (i, category) in ["회의록", "연구자료"].iter().enumerate() {
        let row = &report.rows[i];
        assert!(row.path == files[i].0 && row.category == *category);
        assert_eq!(row.size, files[i].1.len() as u64);
    }
    let filtered = Query {
        recursive: true,
        contains: Some("nOtE-".into()),
        extension: Some(".Md".into()),
        ..docs()
    };
    let report = inspect(&tool, &filtered, true).unwrap();
    assert_eq!((report.rows.len(), report.held, report.more), (2, 0, 0));
    assert!(report.rows[0].path == files[0].0 && report.rows[1].path == files[10].0);
    assert!(report.rows[1].category == "요리법");
    unchanged(&tool);
}

#[test]
#[ignore = "private crypt test, run alone"]
fn 본문_파일과_총량_경계() {
    let dir = root();
    let temp = dir.path();
    let tool = rclone();
    let (a, _b) = setup(temp, &tool);
    a.activate();
    let drive = open(&tool, &temp.join("pc-a/workspace"), "PC-A");
    const LIMIT: usize = 64 * 1024;
    for i in 0..9 {
        let mut body = format!("software build {i}\n").into_bytes();
        body.resize(LIMIT, b' ');
        if i == 0 {
            body[LIMIT - 3..].copy_from_slice(b"OTP");
        }
        queue(&drive, &format!("Docs/part{i}.txt"), &body);
    }
    queue(&drive, "Docs/large.txt", &vec![b' '; LIMIT + 1]);
    assert!(drive.sync().is_ok());
    let report = inspect(&tool, &docs(), true).unwrap();
    assert_eq!(report.bytes, 512 * 1024);
    assert_eq!((report.rows.len(), report.held, report.more), (7, 2, 1));
    for (i, row) in report.rows.iter().enumerate() {
        let expected = format!("Docs/part{}.txt", i + 1);
        assert!(row.path == expected);
        assert!(row.category == "개발문서" && row.size == LIMIT as u64);
    }
}

#[test]
#[ignore = "private crypt test, run alone"]
fn 마지막_바이트_변조시_전체_거부() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let dir = root();
    let temp = dir.path();
    let tool = rclone();
    let (a, _b) = setup(temp, &tool);
    a.activate();
    let drive = open(&tool, &temp.join("pc-a/workspace"), "PC-A");
    let mut body = b"travel flight\n".to_vec();
    body.resize(64 * 1024, b' ');
    queue(&drive, "Docs/a.txt", b"meeting agenda");
    queue(&drive, "Docs/b.txt", &body);
    assert!(drive.sync().is_ok());
    let baseline = inspect(&tool, &docs(), true).unwrap();
    assert_eq!(baseline.rows.len(), 2);
    assert!(baseline.rows[1].category == "여행계획");
    let target = crate::collections::Target::open(&tool, POOL).ok().expect("target");
    let sources = target.sources(&tool).ok().expect("sources");
    let (_, file) = sources.values().find(|(p, _)| p == "Docs/b.txt").expect("source");
    assert!(file.hash == blake3::hash(&body).to_hex().as_str());
    let last = file.offset() + file.size - 1;
    let shard = crate::manifest::data_shards(&file.manifest).into_iter()
        .find(|s| (s.offset..s.offset + s.size).contains(&last)).expect("data shard");
    let object = shard.object.as_str();
    let fixture_object = object.starts_with("c1:") || object.starts_with("c2:");
    assert!(fixture_object);
    let cat = || {
        let out = Command::new(&tool).args(["cat", object]).output().ok().expect("cat");
        assert!(out.status.success());
        out.stdout
    };
    // Rewrite through the fixture's crypt remote, keeping valid transport framing,
    // logical length and lexical evidence. Preserve any other packed members.
    let mut bytes = cat();
    let index = (last - shard.offset) as usize;
    assert!(bytes[index] == b' ');
    bytes[index] = b'\n';
    let mut child = Command::new(&tool).args(["rcat", "--ignore-times", object])
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().ok().expect("rcat");
    let sent = child.stdin.take().unwrap().write_all(&bytes);
    let status = child.wait().ok().expect("rcat wait");
    assert!(sent.is_ok() && status.success() && cat() == bytes);
    assert!(matches!(inspect(&tool, &docs(), true), Err(Problem::Unavailable)));
    assert_eq!(organize::preview(&tool, &docs()).unwrap().0.rows.len(), 2);
    unchanged(&tool);
}

#[test]
#[ignore = "private crypt test, run alone"]
fn 중복과_버전_구분_자동승인_금지() {
    let dir = root();
    let temp = dir.path();
    let tool = rclone();
    let (a, _b) = setup(temp, &tool);
    a.activate();
    let drive = open(&tool, &temp.join("pc-a/workspace"), "PC-A");
    let mut first = b"meeting agenda\n".to_vec();
    first.resize(64 * 1024, b' ');
    let mut second = first.clone();
    *second.last_mut().unwrap() = b'\n';
    queue(&drive, "Docs/report.txt", &first);
    queue(&drive, "Docs/report_copy.txt", &first);
    queue(&drive, "Docs/report_v2.txt", &second);
    assert!(drive.sync().is_ok());
    let q = docs();
    let (plan, facts) = organize::preview(&tool, &q).unwrap();
    assert_eq!((plan.rows.len(), plan.already, plan.held, plan.more), (3, 0, 0, 0));
    assert!(plan.rows[0].duplicate && plan.rows[1].duplicate && !plan.rows[2].duplicate);
    assert_eq!(facts.groups.len(), 1);
    assert_eq!(facts.groups[0].rows, [1, 2]);
    assert!(!facts.groups[0].more_matches);
    assert_eq!(facts.versions.len(), 1);
    let v = &facts.versions[0];
    assert_eq!((v.number, v.contents), (1, 2));
    assert_eq!(v.rows.iter().map(|m| (m.row, m.content)).collect::<Vec<_>>(), [(1, 1), (2, 1), (3, 3)]);
    assert!(v.reasons.iter().map(|r| r.as_str()).eq([
        "same-folder", "same-extension", "same-base-name", "copy-marker", "version-marker",
    ]));
    assert!(matches!(organize::apply(&tool, &q, "", &[1]), Err(Problem::Stale)));
    assert!(matches!(organize::apply(&tool, &q, &plan.id, &[]), Err(Problem::Selection)));
    if let Some(cli) = std::env::var_os("RPOOL_QA_CLI") {
        assert!(std::path::Path::new(&cli).is_absolute());
        for details in [false, true] {
            let mut cmd = std::process::Command::new(&cli);
            cmd.args(["--rclone", &tool, "organize", "review", "--pool", POOL, "--folder", "Docs"]);
            if details {
                cmd.arg("--details");
            }
            let out = cmd.output().ok().expect("review command");
            assert!(out.status.success());
            let json: serde_json::Value = serde_json::from_slice(&out.stdout).ok().expect("review JSON");
            assert!(json["read_only"] == true && json["file_bodies_verified"] == false);
            assert!(json["versions"]["actionable"] == false && json["versions"]["groups"] == 1);
            assert!(json.get("rows").is_some() == details && json.get("groups").is_some() == details);
            assert!(json["versions"].get("candidates").is_some() == details);
            assert!(json["versions"].get("missing_evidence").is_some() == details);
            let text = json.to_string();
            assert!(text.contains(&plan.rows[0].path) == details);
            let excerpt = "meeting agenda";
            assert!(!text.contains(excerpt) && !text.contains(blake3::hash(&first).to_hex().as_str()));
            assert!(!text.contains(&plan.id) && !text.contains(&plan.rows[0].revision));
            assert!(json.get("id").is_none() && json.get("plan_id").is_none());
        }
    }
    unchanged(&tool);
}

#[test]
#[ignore = "private crypt test, run alone"]
fn 미리보기_64행과_65번째_숨김() {
    let dir = root();
    let temp = dir.path();
    let tool = rclone();
    let (a, _b) = setup(temp, &tool);
    a.activate();
    let drive = open(&tool, &temp.join("pc-a/workspace"), "PC-A");
    for i in (1..=64).rev() {
        let body = format!("meeting agenda {}", i.max(2));
        queue(&drive, &format!("Docs/item{i:02}.txt"), body.as_bytes());
    }
    assert!(drive.sync().is_ok());
    let q = docs();
    let (before, notes) = organize::preview(&tool, &q).unwrap();
    assert_eq!((before.rows.len(), before.more, before.held, before.already), (64, 0, 0, 0));
    assert_eq!(notes.groups.len(), 1);
    assert!(!notes.groups[0].more_matches);
    // The hidden file is an exact match for rows 1/2 and a name variant of 64.
    write(&drive, "Docs/item64_v2.txt", b"meeting agenda 2");
    let (after, facts) = organize::preview(&tool, &q).unwrap();
    assert_eq!((after.rows.len(), after.more, after.held, after.already), (64, 1, 0, 0));
    assert_eq!(facts.notes.len(), 64);
    for (i, row) in after.rows.iter().enumerate() {
        assert_eq!(row.number, i + 1);
        let expected = format!("Docs/item{:02}.txt", i + 1);
        assert!(row.path == expected);
        assert!(row.revision == before.rows[i].revision && row.duplicate == (i < 2));
    }
    assert_eq!(facts.groups.len(), 1);
    assert_eq!(facts.groups[0].rows, [1, 2]);
    assert!(facts.groups[0].more_matches && facts.versions.is_empty());
    assert!(matches!(organize::apply(&tool, &q, &after.id, &[65]), Err(Problem::Selection)));
    let narrow = Query { contains: Some("item64".into()), ..docs() };
    let (page, visible) = organize::preview(&tool, &narrow).unwrap();
    assert_eq!((page.rows.len(), page.more, visible.versions.len()), (2, 0, 1));
    assert!(page.rows.iter().all(|r| !r.duplicate));
    let report = inspect(&tool, &q, true).unwrap();
    assert_eq!((report.rows.len(), report.held, report.more), (24, 0, 41));
    assert!(report.rows.iter().zip(&after.rows).all(|(r, p)| r.path == p.path));
    unchanged(&tool);
}
