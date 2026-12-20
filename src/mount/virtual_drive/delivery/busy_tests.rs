//! The monitor observer never waits for a long namespace writer and never
//! turns "busy" into an empty queue or into the end of monitoring.
use super::*;
use crate::mount::virtual_drive::fixture;
use std::sync::mpsc;
use std::time::Instant;

fn ready(observed: Observed) -> (Vec<PendingItem>, Backlog) {
    match observed {
        Observed::Ready(pending, backlog) => (pending, backlog),
        Observed::Busy => panic!("unexpected busy"),
        Observed::Unavailable => panic!("unexpected unavailable"),
    }
}

#[test]
fn held_namespace_is_busy_not_empty_and_the_next_free_tick_is_a_fresh_observation() {
    let root = tempfile::tempdir().unwrap();
    let drive = Arc::new(fixture(root.path()));
    drive.state.lock().unwrap().version = 6;
    let mut sample = observe(drive.clone());
    let intent = drive.begin("file").unwrap();
    std::fs::write(drive.spool_path(&intent), b"data").unwrap();
    drive.seal(intent).unwrap();
    let (pending, backlog) = ready(sample());
    assert_eq!(pending.len(), 1);
    assert_eq!(backlog, Backlog::default());

    // A writer that owns the namespace and changes it (a folder move's save).
    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let writer = {
        let drive = drive.clone();
        std::thread::spawn(move || {
            let mut state = drive.state.lock().unwrap();
            state.add_folder("moved").unwrap();
            locked_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        })
    };
    locked_rx.recv().unwrap();
    let started = Instant::now();
    for _ in 0..3 {
        // Repeated busy ticks stay busy; none can come back as Ready/empty.
        assert!(matches!(sample(), Observed::Busy));
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "observer must not park"
    );
    release_tx.send(()).unwrap();
    writer.join().unwrap();

    // Recovery is a real observation of the post-write namespace.
    let (pending, backlog) = ready(sample());
    assert_eq!(pending.len(), 1);
    assert_eq!(backlog.folder_changes, 1);
    assert_eq!(backlog.file_changes, 0);
}

#[test]
fn poisoned_namespace_is_unavailable_never_busy_and_stays_so() {
    let root = tempfile::tempdir().unwrap();
    let drive = Arc::new(fixture(root.path()));
    let mut sample = observe(drive.clone());
    assert!(matches!(sample(), Observed::Ready(..)));
    let poisoner = drive.clone();
    assert!(std::thread::spawn(move || {
        let _guard = poisoner.state.lock().unwrap();
        panic!("synthetic poisoned namespace");
    })
    .join()
    .is_err());
    for _ in 0..3 {
        assert!(matches!(sample(), Observed::Unavailable));
    }
}

#[test]
fn observing_is_read_only_and_does_not_invalidate_the_visible_cache() {
    let root = tempfile::tempdir().unwrap();
    let drive = Arc::new(fixture(root.path()));
    let mut sample = observe(drive.clone());
    let before = drive.state.revision().unwrap();
    for _ in 0..3 {
        ready(sample());
    }
    assert_eq!(drive.state.revision().unwrap(), before);
}

#[test]
fn probe_reports_busy_after_its_grace_and_ready_once_the_writer_is_gone() {
    let root = tempfile::tempdir().unwrap();
    let drive = fixture(root.path());
    let held = drive.state.lock().unwrap();
    let started = Instant::now();
    assert!(matches!(
        drive.state.probe(Duration::from_millis(5)),
        Probe::Busy
    ));
    assert!(started.elapsed() >= Duration::from_millis(5));
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(held);
    assert!(matches!(drive.state.probe(Duration::ZERO), Probe::Ready(_)));
}
