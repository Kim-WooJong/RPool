//! Timed part: local metadata rename only, no remote calls or production data.
use super::*;
use crate::mount::{crash::projection_hook, history_bridge::testing::v6_drive};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn tree(n: usize, subdirs: usize) -> BTreeMap<String, Event> {
    let mut events = BTreeMap::new();
    for i in 0..n {
        let mut event = bench_tests::event(
            &format!("src/d{:04}/f{i:05}.bin", i % (subdirs * 3 / 4)),
            vec![],
            &i.to_string(),
        );
        let size = 573_017_301 / 5184 + u64::from((i as u64) < 573_017_301 % 5184);
        let mut c = bench_tests::content(&i.to_string(), size);
        let mut bytes = vec![(i % 251) as u8; size as usize];
        bytes[..8].copy_from_slice(&(i as u64).to_le_bytes());
        c.hash = blake3::hash(&bytes).to_hex().to_string();
        c.manifest.shards[0].blake3 = c.hash.clone();
        c.manifest.content_root_blake3 = crate::manifest::content_root_v2(
            size,
            c.manifest.shard_size,
            &None,
            &c.manifest.shards,
        );
        event.content = Some(c);
        events.insert(event.id().unwrap(), event);
    }
    events
}

#[test]
#[ignore = "explicit local v6 move benchmark"]
fn synthetic_directory_move_benchmark() {
    let n: usize = std::env::var("RPOOL_LAB_FILES")
        .unwrap_or_else(|_| "216".into())
        .parse()
        .unwrap();
    assert!((12..=5184).contains(&n));
    let dirs = n * 2404 / 5184;
    let tmp = tempfile::tempdir().unwrap();
    let events = tree(n, dirs);
    let drive = v6_drive(tmp.path(), events.clone());
    let before = {
        let mut s = drive.state.lock().unwrap();
        s.directories.insert("src".into());
        s.directories
            .extend((0..dirs).map(|i| format!("src/d{i:04}")));
        s.seed_folders().unwrap();
        let known: Vec<_> = s.folder_records.keys().cloned().collect();
        s.folders_published.extend(known);
        s.save(tmp.path()).unwrap();
        s.generation
    };
    let projections = Arc::new(AtomicUsize::new(0));
    let counter = projections.clone();
    let done = AtomicBool::new(false);
    let start = Instant::now();
    projection_hook::set(move || {
        let count = counter.fetch_add(1, Ordering::Relaxed) + 1;
        if count % 500 == 0 {
            eprintln!(
                "SAMPLE projections={count} seconds={:.3}",
                start.elapsed().as_secs_f64()
            );
        }
    });
    let (elapsed, peak, samples) = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut peak = Duration::ZERO;
            let mut samples = 0;
            while !done.load(Ordering::Acquire) {
                let t = Instant::now();
                let generation = drive.state.lock().unwrap().generation;
                peak = peak.max(t.elapsed());
                assert!(generation == before || generation == before + 1);
                samples += 1;
                std::thread::sleep(Duration::from_millis(4));
            }
            (peak, samples)
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drive.rename_directory("src", "parent/dst")
        }));
        let elapsed = start.elapsed();
        done.store(true, Ordering::Release);
        let (peak, samples) = reader.join().unwrap();
        result.unwrap().unwrap();
        (elapsed, peak, samples)
    });
    projection_hook::clear();
    let reloaded = Namespace::load_existing(tmp.path()).unwrap();
    assert_eq!(reloaded.generation, before + 1);
    assert!(reloaded.pending.is_empty());
    assert_eq!(reloaded.events.len() - reloaded.published.len(), 2 * n);
    assert_eq!(
        reloaded.folder_records.len() - reloaded.folders_published.len(),
        2 * (dirs + 1)
    );
    assert!(reloaded.directories.contains("parent/dst"));
    assert!(!reloaded
        .directories
        .iter()
        .any(|p| p == "src" || p.starts_with("src/")));
    for i in 0..dirs {
        assert!(reloaded
            .directories
            .contains(&format!("parent/dst/d{i:04}")));
    }
    let files = reloaded.projected().unwrap();
    assert_eq!(files.len(), n);
    for original in events.values() {
        let target = original.path.replacen("src/", "parent/dst/", 1);
        assert_eq!(
            serde_json::to_vec(&files[&target].event.content).unwrap(),
            serde_json::to_vec(&original.content).unwrap()
        );
    }
    let size: u64 = events
        .values()
        .map(|e| e.content.as_ref().unwrap().size)
        .sum();
    if n == 5184 {
        assert_eq!(size, 573_017_301);
    }
    eprintln!("MOVE files={n} subdirs={dirs} bytes={size} empty={} ms={:.3} peak_lock_wait_ms={:.3} samples={samples} projections={} file_backlog={} folder_backlog={} reload_exact=true", dirs - dirs*3/4, elapsed.as_secs_f64()*1000., peak.as_secs_f64()*1000., projections.load(Ordering::Relaxed), 2*n, 2*(dirs+1));
}
