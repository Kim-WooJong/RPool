//! Exercise the real folder publication helper. Never time a cloud connection here.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Probe {
    active: AtomicUsize,
    peak: AtomicUsize,
    calls: AtomicUsize,
    finished: AtomicUsize,
}
struct Replica {
    number: usize,
    fail: bool,
    delay: Duration,
    probe: Arc<Probe>,
    bytes: Mutex<Option<Vec<u8>>>,
    writes: AtomicUsize,
}
impl EventStore for Replica {
    fn missing(&self, _: &BTreeSet<String>) -> Result<BTreeMap<String, Vec<u8>>> {
        unreachable!()
    }
    fn publish(&self, id: &str, bytes: &[u8]) -> Result<()> {
        assert_eq!(blake3::hash(bytes).to_hex().as_str(), id);
        let p = &self.probe;
        p.calls.fetch_add(1, SeqCst);
        let current = p.active.fetch_add(1, SeqCst) + 1;
        p.peak.fetch_max(current, SeqCst);
        std::thread::sleep(self.delay);
        p.active.fetch_sub(1, SeqCst);
        p.finished.fetch_add(1, SeqCst);
        if self.fail {
            bail!("failed replica {}", self.number);
        }
        let mut slot = self.bytes.lock().unwrap();
        if let Some(stored) = &*slot {
            anyhow::ensure!(stored == bytes, "different record");
        } else {
            *slot = Some(bytes.to_vec());
            self.writes.fetch_add(1, SeqCst);
        }
        Ok(())
    }
}
fn replicas(n: usize, delay: u64) -> (Arc<Probe>, Vec<Replica>) {
    let probe = Arc::new(Probe::default());
    let stores = (0..n)
        .map(|number| Replica {
            number,
            fail: false,
            delay: Duration::from_millis(delay),
            probe: probe.clone(),
            bytes: Mutex::new(None),
            writes: AtomicUsize::new(0),
        })
        .collect();
    (probe, stores)
}
fn folder() -> FolderRecord {
    FolderRecord::new("test-device", "root/sub", vec![], true).unwrap()
}
#[test]
fn bounded_fanout_waits_for_siblings_and_reuses_verified_records() {
    let (p, mut stores) = replicas(FOLDER_REPLICAS_IN_FLIGHT + 2, 10);
    let f = folder();
    let id = f.id().unwrap();
    stores[1].fail = true;
    stores[1].delay = Duration::from_millis(15);
    stores[2].fail = true;
    stores[2].delay = Duration::ZERO;
    assert!(publish_folder_everywhere(&stores, &id, &f)
        .unwrap_err()
        .to_string()
        .ends_with("replica 1"));
    assert_eq!(p.active.load(SeqCst), 0);
    assert_eq!(p.finished.load(SeqCst), FOLDER_REPLICAS_IN_FLIGHT);
    assert!(p.peak.load(SeqCst) <= FOLDER_REPLICAS_IN_FLIGHT);
    assert!(stores[FOLDER_REPLICAS_IN_FLIGHT]
        .bytes
        .lock()
        .unwrap()
        .is_none());
    stores[1].fail = false;
    stores[2].fail = false;
    publish_folder_everywhere(&stores, &id, &f).unwrap();
    assert!(stores.iter().all(|r| r.writes.load(SeqCst) == 1));
    assert_eq!(p.calls.load(SeqCst), p.finished.load(SeqCst));
    assert!(p.peak.load(SeqCst) <= FOLDER_REPLICAS_IN_FLIGHT);
}
#[test]
fn rejects_no_destinations_and_invalid_id_before_dispatch() {
    let (p, stores) = replicas(5, 0);
    let f = folder();
    assert!(publish_folder_everywhere(&stores[..0], &f.id().unwrap(), &f).is_err());
    assert!(publish_folder_everywhere(&stores, &"f".repeat(64), &f).is_err());
    assert_eq!(p.calls.load(SeqCst), 0);
}
#[test]
#[ignore = "explicit paired synthetic latency measurement"]
fn folder_five_replica_latency() {
    let f = folder();
    let id = f.id().unwrap();
    let bytes = serde_json::to_vec(&f).unwrap();
    for parallel in [false, true, true, false] {
        let (p, stores) = replicas(5, 80);
        let start = Instant::now();
        if parallel {
            publish_folder_everywhere(&stores, &id, &f).unwrap();
        } else {
            assert_eq!(f.id().unwrap(), id);
            f.validate().unwrap();
            let body = serde_json::to_vec(&f).unwrap();
            for r in &stores {
                r.publish(&id, &body).unwrap();
            }
        }
        let micros = start.elapsed().as_micros();
        assert_eq!(p.finished.load(SeqCst), 5);
        assert!(stores
            .iter()
            .all(|r| r.bytes.lock().unwrap().as_ref() == Some(&bytes)));
        let peak = p.peak.load(SeqCst);
        if parallel {
            assert!(peak > 1);
        } else {
            assert_eq!(peak, 1)
        }
        println!("FOLDER_METRIC parallel={parallel} us={micros} peak={peak} exact=5");
    }
}
