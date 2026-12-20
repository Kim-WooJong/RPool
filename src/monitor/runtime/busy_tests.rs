//! A busy namespace pauses fresh samples; it never publishes an empty queue
//! and never ends monitoring. A poisoned one still does.
use super::*;
use crate::monitor::model::{NetStatus, QueueOperation};
use crate::monitor::observation::{busy_path, read_busy};
use crate::monitor::truth::{DeliveryTruth, PeerReceipt, Sampling};

fn spec(workspace: &Path) -> Spec {
    Spec {
        performance: None,
        reception: None,
        control_key: None,
        pool: "p".into(),
        workspace: workspace.to_path_buf(),
        mountpoint: "/test".into(),
        frontend: "dav".into(),
        remotes: vec![],
        rclone: "/nonexistent/rclone".into(),
    }
}

fn entry(workspace: &Path, id: &str) -> MountEntry {
    MountEntry {
        id: id.into(),
        pool: "p".into(),
        workspace: workspace.display().to_string(),
        mountpoint: "/test".into(),
        frontend: "dav".into(),
        pid: 42,
        started_unix: traffic::now_unix(),
        process_identity: None,
    }
}

fn item() -> PendingItem {
    PendingItem {
        id: "i".into(),
        path: "queued.bin".into(),
        operation: QueueOperation::Write,
        size: 7,
        spool: None,
    }
}

fn load(path: &Path) -> NetStatus {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn busy_ticks_leave_the_last_valid_status_untouched_then_recovery_publishes_fresh() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().to_path_buf();
    std::fs::create_dir_all(workspace.join(".rpool")).unwrap();
    let entry = entry(&workspace, "a1");
    let status_file = status_path(&workspace);
    let busy_file = busy_path(&workspace);
    let observed_entry = entry.clone();
    let mut calls = 0;
    let mut first: Option<Vec<u8>> = None;
    let mut since: Option<u64> = None;
    let observe: ObserveFn = Box::new(move || {
        calls += 1;
        let now = traffic::now_unix();
        match calls {
            1 => Observed::Ready(
                vec![item()],
                Backlog {
                    file_changes: 1,
                    folder_changes: 0,
                },
            ),
            2 => {
                let bytes = std::fs::read(&status_file).unwrap();
                assert_eq!(load(&status_file).queue.pending_files, 1);
                assert!(!busy_file.exists());
                first = Some(bytes);
                Observed::Busy
            }
            3 => {
                let held = first.as_ref().unwrap();
                assert_eq!(&std::fs::read(&status_file).unwrap(), held);
                let note = read_busy(&observed_entry, now).unwrap();
                let held_at = serde_json::from_slice::<NetStatus>(held)
                    .unwrap()
                    .updated_unix;
                assert_eq!(note.held_status_unix, Some(held_at));
                since = Some(note.busy_since_unix);
                // An unaware reader gets the held snapshot, never an empty queue.
                let legacy = crate::monitor::read_status(&observed_entry).unwrap();
                assert_eq!(legacy.queue.pending_files, 1);
                assert_eq!(legacy.updated_unix, held_at);
                // An aware reader is told the figures are held, not current,
                // and that no peer receipt is known.
                let truth = DeliveryTruth::new(Some(&legacy), Some(&note), now);
                assert!(matches!(
                    truth.sampling,
                    Sampling::Busy {
                        held_age_seconds: Some(_),
                        ..
                    }
                ));
                assert_eq!(truth.pending_file_data.unwrap().changes, 1);
                assert_eq!(truth.peer_receipt, PeerReceipt::Unknown);
                Observed::Busy
            }
            4 => {
                assert_eq!(
                    &std::fs::read(&status_file).unwrap(),
                    first.as_ref().unwrap()
                );
                let note = read_busy(&observed_entry, now).unwrap();
                assert_eq!(
                    Some(note.busy_since_unix),
                    since,
                    "one uninterrupted period"
                );
                Observed::Ready(vec![], Backlog::default())
            }
            5 => {
                let fresh = load(&status_file);
                assert_eq!(fresh.queue.pending_files, 0);
                assert_eq!(fresh.publication.unwrap().unpublished, Backlog::default());
                assert!(!busy_file.exists());
                assert_eq!(read_busy(&observed_entry, now), None);
                Observed::Unavailable
            }
            _ => unreachable!("the monitor must stop at Unavailable"),
        }
    });
    run_observed(
        spec(&workspace),
        &workspace,
        entry.started_unix,
        observe,
        &AtomicBool::new(false),
        Duration::ZERO,
        Some(entry.id.clone()),
    );
    // Poison stays terminal: the status is invalidated and the note is gone.
    assert_eq!(std::fs::read(status_path(&workspace)).unwrap(), b"null");
    assert!(!busy_path(&workspace).exists());
    assert!(crate::monitor::read_status(&entry).is_none());
}

#[test]
fn busy_before_the_first_sample_publishes_no_status_at_all() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().to_path_buf();
    std::fs::create_dir_all(workspace.join(".rpool")).unwrap();
    let entry = entry(&workspace, "b1");
    let status_file = status_path(&workspace);
    let observed_entry = entry.clone();
    let mut calls = 0;
    let observe: ObserveFn = Box::new(move || {
        calls += 1;
        match calls {
            1 | 2 => {
                assert!(!status_file.exists(), "busy must not fabricate a sample");
                if calls == 2 {
                    let note = read_busy(&observed_entry, traffic::now_unix()).unwrap();
                    assert_eq!(note.held_status_unix, None);
                    let truth = DeliveryTruth::new(None, Some(&note), traffic::now_unix());
                    assert_eq!(truth.pending_file_data, None);
                    assert_eq!(truth.unpublished_events, None);
                }
                Observed::Busy
            }
            3 => Observed::Ready(vec![], Backlog::default()),
            4 => {
                assert_eq!(load(&status_file).queue.pending_files, 0);
                Observed::Unavailable
            }
            _ => unreachable!(),
        }
    });
    run_observed(
        spec(&workspace),
        &workspace,
        entry.started_unix,
        observe,
        &AtomicBool::new(false),
        Duration::ZERO,
        Some(entry.id.clone()),
    );
}

#[test]
fn stop_request_is_honored_while_the_namespace_stays_busy() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().to_path_buf();
    std::fs::create_dir_all(workspace.join(".rpool")).unwrap();
    let registry = root.path().join("busy-run.json");
    std::fs::write(&registry, b"{}").unwrap();
    let view = entry(&workspace, "busy-run");
    let monitor = MountMonitor::start_with_observed(
        spec(&workspace),
        workspace.clone(),
        view.started_unix,
        Box::new(|| Observed::Busy),
        Some(registry.clone()),
        Duration::from_millis(30),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while read_busy(&view, traffic::now_unix()).is_none() {
        assert!(std::time::Instant::now() < deadline, "no busy note written");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!status_path(&workspace).exists());
    let stopping = std::time::Instant::now();
    drop(monitor); // joins the thread: a thread parked on the namespace would hang here
    assert!(stopping.elapsed() < Duration::from_secs(5));
    assert!(!busy_path(&workspace).exists());
    assert!(!registry.exists());
}
