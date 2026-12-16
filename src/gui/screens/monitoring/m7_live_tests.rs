//! Synthetic live reads: no mount registry, files, network, or rendering.
use super::history::Range;
use super::ring::Sample;
use super::sample;
use super::source::MonitorSource;
use super::state::{CardTab, MonitoringState, MOUNTS_EVERY, STATUS_EVERY};
use super::view_model::mount_view;
use crate::models::{Shard, ShardKind};
use crate::monitor::files::STATUS_STALE_SECONDS;
use crate::monitor::model::{HistoryPoint, MountEntry, NetStatus};
use crate::monitor::performance::{Meter, Route};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(2);
const READ_LIMIT: Duration = Duration::from_secs(5);
const REMOTE: &str = "shared:m7-root";

struct Read {
    mount_id: String,
    thread: ThreadId,
    reply: Sender<Option<NetStatus>>,
}

impl Read {
    fn complete(self, status: Option<NetStatus>) {
        self.reply.send(status).expect("status gate closed before release");
    }
}

struct SyntheticLive {
    entries: Mutex<Vec<MountEntry>>,
    reads: Sender<Read>,
}

impl MonitorSource for SyntheticLive {
    fn active_mounts(&self) -> Vec<MountEntry> {
        self.entries.lock().unwrap().clone()
    }

    fn read_status(&self, entry: &MountEntry) -> Option<NetStatus> {
        let (reply, result) = mpsc::channel();
        self.reads
            .send(Read {
                mount_id: entry.id.clone(),
                thread: thread::current().id(),
                reply,
            })
            .ok()?;
        match result.recv_timeout(READ_LIMIT) {
            Ok(status) => status,
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => panic!("test never released the status read"),
        }
    }

    fn load_history(&self, _: &Path, _: u64) -> Vec<HistoryPoint> {
        Vec::new()
    }
}

fn setup(entries: Vec<MountEntry>) -> (MonitoringState, Arc<SyntheticLive>, Receiver<Read>) {
    let (send, recv) = mpsc::channel();
    let source = Arc::new(SyntheticLive {
        entries: Mutex::new(entries),
        reads: send,
    });
    assert!(!source.is_fixture());
    (MonitoringState::with_source(source.clone()), source, recv)
}

fn mount(id: &str, point: &str) -> MountEntry {
    sample::entry(id, "m7-pool", point, "fuse")
}

fn status(entry: &MountEntry, unix: u64, up: f64, reads: u64) -> NetStatus {
    let mut s = sample::family_status(unix);
    s.pool.clone_from(&entry.pool);
    s.remotes.truncate(1);
    s.remotes[0].remote = REMOTE.into();
    s.remotes[0].upload_rate_10s = up;
    s.alerts.clear();
    s.publication.as_mut().unwrap().mount_id.clone_from(&entry.id);
    s.performance = Some(crate::monitor::performance::Snapshot {
        reads,
        ..Default::default()
    });
    s
}

fn check_read(read: Read, id: &str) -> Read {
    assert_eq!(read.mount_id, id);
    assert_ne!(read.thread, thread::current().id(), "read ran on the poll caller");
    read
}

fn next(reads: &Receiver<Read>, id: &str) -> Read {
    check_read(reads.recv_timeout(WAIT).expect("no status read began"), id)
}

// Keep virtual scheduler time fixed while waiting for the worker to publish.
fn drive<T>(
    state: &mut MonitoringState,
    tick: Instant,
    mut inspect: impl FnMut(&MonitoringState) -> Option<T>,
) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        state.poll(tick);
        if let Some(value) = inspect(state) {
            return value;
        }
        assert!(Instant::now() < deadline, "snapshot did not arrive at this tick");
        thread::sleep(Duration::from_millis(1));
    }
}

fn settle(state: &mut MonitoringState, tick: Instant) {
    drive(state, tick, |state| (!state.poll_pending()).then_some(()));
}

fn points(state: &MonitoringState, index: usize) -> Vec<Sample> {
    let card = &state.mounts[index];
    let aggregate: Vec<_> = card.transfer_trend.samples().copied().collect();
    let remote: Vec<_> = card.rings[REMOTE].samples().copied().collect();
    assert_eq!(aggregate, remote, "one remote must equal the aggregate trend");
    aggregate
}

#[test]
fn slow_poll_is_nonblocking_and_expiry_does_not_duplicate_work() {
    let entry = mount("slow", "/m7/slow");
    let (mut state, source, reads) = setup(vec![entry.clone()]);
    let t0 = Instant::now();
    let unix = crate::utils::now_unix();
    state.poll(t0);
    next(&reads, "slow").complete(Some(status(&entry, unix - 3, 11.0, 1)));
    settle(&mut state, t0);
    let initial = points(&state, 0);
    let slow_tick = t0 + STATUS_EVERY;
    state.poll(slow_tick);
    let slow = next(&reads, "slow");
    state.poll(slow_tick);
    assert!(state.poll_pending());
    assert_eq!(state.mounts[0].status.as_ref().unwrap().updated_unix, unix - 3);

    let expired = slow_tick + Duration::from_secs(STATUS_STALE_SECONDS + 1);
    for tick in [expired, expired + MOUNTS_EVERY] {
        state.poll(tick);
        assert!(state.poll_pending(), "timed-out read still owns the slot");
        assert_eq!(state.mounts[0].entry, entry, "timeout is not an unmount");
        assert!(state.mounts[0].status.is_none(), "expired telemetry remains visible");
    }
    assert!(matches!(
        reads.recv_timeout(Duration::from_millis(25)),
        Err(RecvTimeoutError::Timeout)
    ), "another read started while the first was blocked");

    slow.complete(Some(status(&entry, unix - 2, 99.0, 2)));
    let recovery_tick = expired + MOUNTS_EVERY;
    let recovered = drive(&mut state, recovery_tick, |_| match reads.try_recv() {
        Ok(read) => Some(check_read(read, "slow")),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => panic!("synthetic source disconnected"),
    });
    assert!(state.mounts[0].status.is_none(), "late reply resurrected telemetry");
    assert_eq!(points(&state, 0), initial);
    recovered.complete(Some(status(&entry, unix - 1, 22.0, 3)));
    settle(&mut state, recovery_tick);
    assert_eq!(state.mounts[0].status.as_ref().unwrap().performance.as_ref().unwrap().reads, 3);
    assert_eq!(points(&state, 0).iter().map(|p| p.up).collect::<Vec<_>>(), [11.0, 22.0]);

    source.entries.lock().unwrap().clear();
    settle(&mut state, recovery_tick + MOUNTS_EVERY);
    assert!(state.mounts.is_empty(), "the next registry snapshot must remove the ended mount");
}

#[test]
fn dropping_the_page_does_not_wait_for_the_worker() {
    let entry = mount("drop", "/m7/drop");
    let (mut state, _source, reads) = setup(vec![entry.clone()]);
    state.poll(Instant::now());
    let blocked = next(&reads, "drop");
    assert!(state.poll_pending());
    drop(state);
    // If Drop joins the worker, it cannot return with this gate still open.
    blocked.complete(Some(status(&entry, crate::utils::now_unix(), 13.0, 1)));
}

#[test]
fn duplicate_and_reversed_samples_do_not_extend_the_trend() {
    let entry = mount("duplicate", "/m7/duplicate");
    let (mut state, _source, reads) = setup(vec![entry.clone()]);
    let t0 = Instant::now();
    let unix = crate::utils::now_unix();
    let samples = [
        Some(status(&entry, unix - 2, 10.0, 1)),
        Some(status(&entry, unix - 2, 900.0, 99)),
        None,
        Some(status(&entry, unix - 3, 800.0, 88)),
        Some(status(&entry, unix - 1, 20.0, 2)),
    ];
    for (i, reply) in samples.into_iter().enumerate() {
        let tick = t0 + STATUS_EVERY * i as u32;
        state.poll(tick);
        next(&reads, "duplicate").complete(reply);
        settle(&mut state, tick);
        let p = points(&state, 0);
        assert_eq!(p[0], Sample { unix: unix - 2, up: 10.0, down: 0.0 });
        assert_eq!(p.len(), if i == 4 { 2 } else { 1 });
        if i == 2 || i == 3 {
            assert!(state.mounts[0].status.is_none(), "a gap must not admit an older sample");
        }
    }
    assert_eq!(points(&state, 0)[1], Sample { unix: unix - 1, up: 20.0, down: 0.0 });
}

#[test]
fn restarted_mount_does_not_inherit_the_old_trend() {
    let old = mount("run-old", "/m7/reused");
    let mut new = old.clone();
    new.id = "run-new".into(); // Same workspace, mountpoint, PID, and start second.
    let (mut state, source, reads) = setup(vec![old.clone()]);
    let t0 = Instant::now();
    let unix = crate::utils::now_unix();
    state.poll(t0);
    next(&reads, "run-old").complete(Some(status(&old, unix - 2, 70.0, 7)));
    settle(&mut state, t0);
    state.mounts[0].tab = CardTab::Performance;
    state.mounts[0].range = Range::Week;

    *source.entries.lock().unwrap() = vec![new.clone()];
    let t1 = t0 + MOUNTS_EVERY;
    state.poll(t1);
    // The new registry entry can be observed before its first status write.
    next(&reads, "run-new").complete(Some(status(&old, unix - 1, 99.0, 99)));
    settle(&mut state, t1);
    let card = &state.mounts[0];
    assert_eq!(card.entry, new);
    assert!(card.status.is_none());
    assert!(card.rings.is_empty());
    assert_eq!(card.transfer_trend.len(), 0);
    assert_eq!((card.tab, card.range), (CardTab::Live, Range::Hour));

    let t2 = t1 + STATUS_EVERY;
    state.poll(t2);
    next(&reads, "run-new").complete(Some(status(&new, unix - 1, 8.0, 1)));
    settle(&mut state, t2);
    assert_eq!(points(&state, 0), [Sample { unix: unix - 1, up: 8.0, down: 0.0 }]);
}

#[test]
fn runs_sharing_a_pool_keep_independent_trends() {
    let a = mount("mount-a", "/m7/a");
    let b = mount("mount-b", "/m7/b");
    let (mut state, source, reads) = setup(vec![a.clone(), b.clone()]);
    let t0 = Instant::now();
    let unix = crate::utils::now_unix();
    state.poll(t0);
    next(&reads, "mount-a").complete(Some(status(&a, unix - 2, 10.0, 2)));
    next(&reads, "mount-b").complete(Some(status(&b, unix - 2, 80.0, 8)));
    settle(&mut state, t0);
    assert_eq!(points(&state, 0)[0].up, 10.0);
    assert_eq!(points(&state, 1)[0].up, 80.0);
    state.mounts[0].tab = CardTab::Performance;

    *source.entries.lock().unwrap() = vec![b.clone(), a.clone()];
    let t1 = t0 + MOUNTS_EVERY;
    state.poll(t1);
    let b_next = status(&b, unix - 1, 81.0, 9);
    next(&reads, "mount-b").complete(Some(b_next.clone()));
    next(&reads, "mount-a").complete(Some(b_next.clone())); // Wrong run for A.
    settle(&mut state, t1);
    assert_eq!(state.mounts[0].entry, b);
    assert_eq!(state.mounts[0].status.as_ref(), Some(&b_next));
    assert_eq!(points(&state, 0).iter().map(|p| p.up).collect::<Vec<_>>(), [80.0, 81.0]);
    assert_eq!(state.mounts[1].entry, a);
    assert_eq!(state.mounts[1].tab, CardTab::Performance);
    assert!(state.mounts[1].status.is_none());
    assert_eq!(points(&state, 1).iter().map(|p| p.up).collect::<Vec<_>>(), [10.0]);
}

#[test]
fn old_json_is_readable_and_performance_needs_a_fresh_matched_run() {
    let entry = mount("json", "/m7/json");
    let unix = 1_750_000_000;
    let legacy: NetStatus = serde_json::from_value(serde_json::json!({
        "version": 1, "pool": "m7-pool", "updated_unix": unix, "uptime_seconds": 30,
        "remotes": [], "queue": {"pending_files": 0, "pending_bytes": 0}, "alerts": []
    })).unwrap();
    assert!(legacy.performance.is_none());
    assert!(mount_view(&entry, Some(&legacy), unix).live.is_some());
    assert!(serde_json::to_value(&legacy).unwrap().get("performance").is_none());

    let modern = status(&entry, unix, 3.0, 13);
    let encoded = serde_json::to_value(&modern).unwrap();
    assert_eq!(encoded["version"], serde_json::json!(1));
    assert_eq!(encoded["performance"]["reads"], serde_json::json!(13));
    let mut decoded: NetStatus = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, modern);
    let boundary = unix + STATUS_STALE_SECONDS;
    assert!(mount_view(&entry, Some(&decoded), boundary).live.is_some());
    assert!(mount_view(&entry, Some(&decoded), boundary + 1).live.is_none());
    decoded.reception = None;
    decoded.phase_timing = None;
    decoded.publication = None;
    assert!(mount_view(&entry, Some(&decoded), unix).live.is_none());
}

#[test]
fn a_timely_worker_cannot_make_an_old_sample_fresh() {
    let entry = mount("stale", "/m7/stale");
    let (mut state, _source, reads) = setup(vec![entry.clone()]);
    let t0 = Instant::now();
    let unix = crate::utils::now_unix();
    state.poll(t0);
    next(&reads, "stale").complete(Some(status(
        &entry,
        unix - STATUS_STALE_SECONDS - 1,
        10.0,
        2,
    )));
    settle(&mut state, t0);
    assert_eq!(state.mounts[0].entry, entry);
    assert!(state.mounts[0].status.is_none());
    assert!(state.mounts[0].rings.is_empty());
    assert_eq!(state.mounts[0].transfer_trend.len(), 0);
}

#[test]
fn performance_json_omits_object_paths_and_error_text() {
    let root = "m7alias:private-m7-root";
    let object = format!("{root}/private-m7-dir/private-m7-object.bin");
    let error_path = "/private-m7-cache/private-m7-error.bin";
    let shard = Shard {
        remote: root.into(),
        object: object.clone(),
        size: 4096,
        blake3: "a".repeat(64),
        index: 0,
        offset: 0,
        kind: ShardKind::Data,
        group: 0,
        slot: 0,
    };
    let meter = Meter::new(&[root.into()], true, true);
    assert!(meter.knows(&shard));
    assert_eq!(meter.choose(&[(0, &shard, false, 0)], false), Some(0));
    meter.attempt(&shard, Route::Local, || Ok(())).unwrap();
    assert!(meter.attempt(&shard, Route::Local, || anyhow::bail!("cannot read {error_path}")).is_err());
    meter.prefetched(object.clone(), shard.size, true);
    meter.consumed(&object);
    let snapshot = meter.snapshot();
    assert_eq!((snapshot.stores[0].storage, snapshot.stores[0].verified, snapshot.stores[0].failed), (1, 1, 1));
    assert_eq!(snapshot.prefetch_used, 1);
    assert_eq!(snapshot.last_choice.unwrap().storage, 1);
    let entry = mount("privacy", "/m7/private-m7-mountpoint");
    let mut live = status(&entry, 1_750_000_000, 0.0, 0);
    live.performance = Some(snapshot);
    let control = Path::new("/m7/private-m7-control");
    live.publication.as_mut().unwrap().control_key =
        Some(crate::monitor::model::control_key(control));
    let encoded = serde_json::to_string(&live).unwrap();
    for marker in [
        "m7alias",
        "private-m7-root",
        "private-m7-dir",
        "private-m7-object.bin",
        "private-m7-cache",
        "private-m7-error.bin",
        "private-m7-mountpoint",
        "private-m7-control",
    ] {
        assert!(!encoded.contains(marker), "status JSON exposed {marker}");
    }
}
