//! Synthetic snapshots only. The two entry points share an implementation,
//! so neither is the correctness oracle for the other.
use super::{for_each_ready, next_ready, Intent};
use crate::mount::shared_model::overlaps;
use std::collections::HashSet;
use std::time::Instant;

fn write(id: &str, path: &str) -> Intent {
    Intent {
        id: id.into(),
        path: path.into(),
        event_path: path.into(),
        parents: vec![],
        spool: Some(id.into()),
        size: 1024,
        hash: String::new(),
        depends_on: None,
    }
}

// Check every predecessor directly, even if it was itself blocked, skipped,
// or already admitted. No folded keys or prefix index from the scheduler.
fn serial<'a>(queue: &'a [Intent], skip: &HashSet<&str>, limit: usize) -> Vec<&'a str> {
    let mut ids = Vec::new();
    for (i, job) in queue.iter().enumerate() {
        if ids.len() == limit {
            break;
        }
        if skip.contains(job.id.as_str()) {
            continue;
        }
        let blocked = queue[..i].iter().any(|old| {
            job.spool.is_none()
                || job.depends_on.as_deref() == Some(old.id.as_str())
                || overlaps(&old.path, &job.path)
                || overlaps(&old.path, &job.event_path)
                || overlaps(&old.event_path, &job.path)
                || overlaps(&old.event_path, &job.event_path)
        });
        if !blocked {
            ids.push(job.id.as_str());
        }
    }
    ids
}

fn batch<'a>(queue: &'a [Intent], skip: &HashSet<&str>, limit: usize) -> Vec<&'a str> {
    let mut ids = Vec::new();
    if limit != 0 {
        for_each_ready(queue, |i| {
            let id = queue[i].id.as_str();
            if !skip.contains(id) {
                ids.push(id);
            }
            ids.len() < limit
        });
    }
    ids
}

fn repeated<'a>(queue: &'a [Intent], skip: &HashSet<&str>, limit: usize) -> Vec<&'a str> {
    let mut ids = Vec::new();
    let mut picked = HashSet::new();
    while ids.len() < limit {
        let Some(i) = next_ready(queue, |job| {
            skip.contains(job.id.as_str()) || picked.contains(job.id.as_str())
        }) else {
            break;
        };
        let id = queue[i].id.as_str();
        picked.insert(id);
        ids.push(id);
    }
    ids
}

#[test]
fn admission_matches_serial_blockers_across_snapshot_boundaries() {
    let mut queue = vec![
        write("running", "Docs/ReadMe"),
        write("case", "DOCS/readme"),
        write("rejected", "한글/İ"),
        write("child", "한글/i\u{307}/x"),
        write("sibling", "Docs/ReadMe2"),
        write("alias", "note (conflict-worker-123).txt"),
        write("parent", "ÉTÉ"),
        write("event-only", "other.txt"),
        write("reverse", "unrelated"),
        write("dependent", "copy"),
        write("delete", "source"),
        write("behind-delete", "SOURCE/file"),
        write("free", "final"),
    ];
    // Legacy conflict aliases hide the original path. Even a blocked alias
    // must reserve its other path for all following jobs.
    queue[5].event_path = "été/Note.txt".into();
    queue[7].event_path = "Été/NOTE.TXT".into();
    queue[8].event_path = "docs/readme2".into();
    queue[9].depends_on = Some("case".into());
    queue[10].spool = None;
    queue[10].size = 0;

    let skip = HashSet::from(["running", "rejected"]);
    assert_eq!(
        serial(&queue, &skip, queue.len()),
        ["sibling", "alias", "free"]
    );
    let aliases = [queue[5].clone(), queue[7].clone()];
    let rejected = HashSet::from(["alias"]);
    assert!(serial(&aliases, &rejected, 2).is_empty());
    assert!(batch(&aliases, &rejected, 2).is_empty());
    assert!(repeated(&aliases, &rejected, 2).is_empty());
    assert_eq!(serial(&queue[10..], &skip, 3), ["delete", "free"]);
    // Removing committed prefixes makes dependencies disappear and allows a
    // head deletion. Vary skip state independently of the pending snapshot.
    for start in 0..=queue.len() {
        let pending = &queue[start..];
        for excluded in [
            HashSet::new(),
            skip.clone(),
            HashSet::from(["alias", "delete"]),
        ] {
            for limit in [0, 1, 2, queue.len() + 1] {
                let expected = serial(pending, &excluded, limit);
                assert_eq!(
                    batch(pending, &excluded, limit),
                    expected,
                    "start={start} limit={limit}"
                );
                assert_eq!(
                    repeated(pending, &excluded, limit),
                    expected,
                    "start={start} limit={limit}"
                );
            }
        }
    }
}

#[test]
#[ignore = "manual same-binary selection timing; run with --ignored --nocapture"]
fn small_file_selection_abba() {
    const N: usize = 512;
    const B: usize = 64;
    const ROUNDS: usize = 4;
    let queue: Vec<_> = (0..N)
        .map(|i| {
            write(
                &format!("{i:064x}"),
                &format!("docs/{}/file-{i}.txt", i % 16),
            )
        })
        .collect();
    // One eligible sibling per eight pending jobs, spread over the snapshot.
    let skip: HashSet<_> = queue
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 8 != 7)
        .map(|(_, job)| job.id.as_str())
        .collect();
    let expected = serial(&queue, &skip, B);
    assert_eq!(expected.len(), B);
    assert_eq!(batch(&queue, &skip, B), expected);
    assert_eq!(repeated(&queue, &skip, B), expected);

    // A pass selects the entire batch. Exclude fixture, oracle and checks.
    let mut samples = [Vec::new(), Vec::new()];
    for _ in 0..ROUNDS {
        for method in [0, 1, 1, 0] {
            let start = Instant::now();
            let ids = if method == 0 {
                batch(&queue, &skip, B)
            } else {
                repeated(&queue, &skip, B)
            };
            let elapsed = start.elapsed();
            assert_eq!(ids.len(), B);
            assert_eq!(ids, expected);
            samples[method].push(elapsed);
        }
    }
    for (name, mut times) in ["for_each_ready", "repeated_next_ready"]
        .into_iter()
        .zip(samples)
    {
        times.sort_unstable();
        let mid = times.len() / 2;
        let median_us = (times[mid - 1] + times[mid]).as_secs_f64() * 500_000.0;
        eprintln!(
            "ABBA {name} N={N} B={B} selected={} passes={} median_us/pass={median_us:.2}",
            expected.len(), times.len()
        );
    }
}
