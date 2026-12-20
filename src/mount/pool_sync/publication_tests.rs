//! Synthetic, in-memory, and independent of cloud credentials and the filesystem.
use super::publication::{event_wave, folder_wave, publish_folder_wave};
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Probe {
    active: AtomicUsize,
    peak: AtomicUsize,
    finished: AtomicUsize,
}

struct Store {
    probe: Arc<Probe>,
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    attempts: Mutex<BTreeMap<String, usize>>,
    unverified: Option<String>,
    delay: Duration,
}

impl EventStore for Store {
    fn missing(&self, _: &BTreeSet<String>) -> Result<BTreeMap<String, Vec<u8>>> {
        unreachable!()
    }

    fn publish(&self, id: &str, bytes: &[u8]) -> Result<()> {
        let p = &self.probe;
        let active = p.active.fetch_add(1, SeqCst) + 1;
        p.peak.fetch_max(active, SeqCst);
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        assert_eq!(blake3::hash(bytes).to_hex().as_str(), id);
        *self.attempts.lock().unwrap().entry(id.into()).or_default() += 1;
        let mut objects = self.objects.lock().unwrap();
        let stored = objects.entry(id.into()).or_insert_with(|| bytes.to_vec());
        assert_eq!(stored.as_slice(), bytes);
        p.active.fetch_sub(1, SeqCst);
        p.finished.fetch_add(1, SeqCst);
        if self.unverified.as_deref() == Some(id) {
            bail!("unknown after write");
        }
        Ok(())
    }
}

fn stores(n: usize, delay: Duration) -> Vec<Store> {
    let probe = Arc::new(Probe::default());
    (0..n)
        .map(|_| Store {
            probe: probe.clone(),
            objects: Mutex::default(),
            attempts: Mutex::default(),
            unverified: None,
            delay,
        })
        .collect()
}

fn records(n: usize) -> Vec<(String, FolderRecord)> {
    (0..n)
        .map(|i| {
            let record = FolderRecord {
                version: 1,
                device: "synthetic".into(),
                path: format!("new/dir-{i}"),
                nonce: format!("{i:064x}"),
                parents: vec![],
                present: true,
            };
            (record.id().unwrap(), record)
        })
        .collect()
}

#[test]
fn both_families_recompute_ready_arrivals_before_removals() {
    let mut events = Events::new();
    let mut event = Event {
        moved: None,
        version: 1,
        worker: "a".into(),
        device: "a".into(),
        path: "old".into(),
        parents: vec![],
        content: None,
    };
    events.insert("0".into(), event.clone());
    event.content = Some(super::super::shared_model::Content {
        hash: blake3::hash(b"").to_hex().to_string(),
        size: 0,
        pack: None,
        manifest: Manifest {
            shared: None,
            version: 2,
            archive_id: "a".into(),
            original_name: "empty".into(),
            original_size: 0,
            shard_size: 1024,
            created_unix: 0,
            content_root_blake3: crate::manifest::content_root_v2(0, 1024, &None, &[]),
            coding: None,
            shards: vec![],
        },
    });
    for i in 1..=PUBLISH_PARALLEL + 1 {
        event.path = format!("new/file-{i}");
        events.insert(i.to_string(), event.clone());
    }
    let wave = event_wave(&events, &BTreeSet::new());
    assert_eq!(wave.len(), PUBLISH_PARALLEL + 1);
    assert!(wave.iter().all(|(_, e)| e.content.is_some()));
    for (id, _) in wave {
        events.remove(&id);
    }
    assert_eq!(event_wave(&events, &BTreeSet::new())[0].0, "0");

    let mut pending: Records = records(4).into_iter().collect();
    let ids: Vec<_> = pending.keys().cloned().collect();
    pending.get_mut(&ids[0]).unwrap().present = false;
    pending
        .get_mut(&ids[2])
        .unwrap()
        .parents
        .push(ids[1].clone());
    pending
        .get_mut(&ids[3])
        .unwrap()
        .parents
        .push(ids[0].clone());
    let known = pending.clone();
    let mut published = BTreeSet::new();
    for index in [1, 2, 0, 3] {
        let wave = folder_wave(&pending, &published, &known);
        assert_eq!(wave.len(), 1);
        assert_eq!(wave[0].0, ids[index]);
        pending.remove(&ids[index]);
        published.insert(ids[index].clone());
    }
}

#[test]
fn mixed_unknown_saves_verified_siblings_once_then_resumes_only_pending() {
    let mut roots = stores(5, Duration::ZERO);
    let wave = records(9);
    let failed = &wave[1].0;
    roots[4].unverified = Some(failed.clone());
    let mut receipts = BTreeSet::new();
    let mut saves = 0;
    for pass in 0..2 {
        let pending: Vec<_> = wave
            .iter()
            .filter(|(id, _)| !receipts.contains(id))
            .cloned()
            .collect();
        let result = publish_folder_wave(
            &pending,
            || roots.as_slice(),
            None,
            || Ok(()),
            |ids| {
                assert_eq!(roots[0].probe.active.load(SeqCst), 0);
                for id in ids {
                    assert!(roots
                        .iter()
                        .all(|r| r.objects.lock().unwrap().contains_key(&id)));
                    assert!(receipts.insert(id));
                }
                saves += 1;
                Ok(())
            },
        );
        if pass == 0 {
            assert_eq!(result.unwrap_err().to_string(), "unknown after write");
            assert_eq!(receipts.len(), 7);
            assert!(!receipts.contains(failed));
            assert!(!receipts.contains(&wave[8].0));
            assert_eq!(roots[0].probe.finished.load(SeqCst), 40);
            roots[4].unverified = None;
        } else {
            result.unwrap();
        }
    }
    assert_eq!((saves, receipts.len()), (2, 9));
    for root in roots {
        let attempts = root.attempts.lock().unwrap();
        for (id, _) in &wave {
            assert_eq!(attempts[id], if id == failed { 2 } else { 1 });
        }
    }
}

#[test]
fn stripes_join_before_fence_and_never_receipt_partial_rows() {
    for (n, stop, expected) in [(5, 8, 1), (11, 16, 1), (11, 40, 3)] {
        let roots = stores(n, Duration::ZERO);
        let p = &roots[0].probe;
        let mut started = 0;
        let mut receipts = vec![];
        let wave = records(3);
        let result = publish_folder_wave(
            &wave,
            || roots.as_slice(),
            None,
            || {
                assert_eq!(p.active.load(SeqCst), 0);
                assert_eq!(p.finished.load(SeqCst), started);
                if started == stop {
                    bail!("frozen");
                }
                started += 8;
                Ok(())
            },
            |ids| {
                receipts.push(ids);
                Ok(())
            },
        );
        if stop < n * 3 {
            assert_eq!(result.unwrap_err().to_string(), "frozen");
        } else {
            result.unwrap();
        }
        assert_eq!(p.finished.load(SeqCst), stop.min(n * 3));
        assert!(p.peak.load(SeqCst) <= 8);
        assert_eq!(receipts.len(), 1);
        assert_eq!(
            receipts[0],
            wave[..expected]
                .iter()
                .map(|r| r.0.clone())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn failed_checkpoint_stops_before_the_next_chunk() {
    let roots = stores(1, Duration::ZERO);
    let error = publish_folder_wave(
        &records(9),
        || roots.as_slice(),
        None,
        || Ok(()),
        |_| bail!("save failed"),
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "save failed");
    assert_eq!(roots[0].probe.finished.load(SeqCst), 8);
}

#[test]
#[ignore = "paired synthetic publication only; no disk or network"]
fn paired_folder_publication_five_replicas() {
    let wave = records(32);
    for batched in [false, true, true, false] {
        let roots = stores(5, Duration::from_millis(5));
        let mut saves = 0;
        let mut receipts = BTreeSet::new();
        let mut save = |ids: Vec<String>| -> Result<()> {
            receipts.extend(ids);
            saves += 1;
            Ok(())
        };
        let start = Instant::now();
        if batched {
            publish_folder_wave(&wave, || roots.as_slice(), None, || Ok(()), &mut save).unwrap();
        } else {
            for (id, record) in &wave {
                publish_folder_timed(&roots, id, record, None).unwrap();
                save(vec![id.clone()]).unwrap();
            }
        }
        let us = start.elapsed().as_micros();
        let p = &roots[0].probe;
        let peak = p.peak.load(SeqCst);
        assert_eq!(p.finished.load(SeqCst), 5 * wave.len());
        assert_eq!(receipts.len(), wave.len());
        assert_eq!(saves, if batched { 4 } else { 32 });
        assert!(peak <= 8);
        println!(
            "FOLDER_PAIRED batched={batched} records=32 roots=5 us={us} saves={saves} peak={peak}"
        );
    }
}
