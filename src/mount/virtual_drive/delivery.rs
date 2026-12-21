//! One observation of this workspace's intent queue and publication receipts.
//! No remote I/O, projections, or decisions about cleanup/stop are made here.
use super::state_lock::{Probe, StateGuard};
use super::{Namespace, VirtualDrive};
use crate::monitor::model::{Backlog, QueueOperation};
use crate::monitor::observation::{ObserveFn, Observed};
#[cfg(test)]
use crate::monitor::runtime::QueueFn;
use crate::monitor::sampler::PendingItem;
use crate::mount::{folders, shared_model::Event};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// The copy-on-write collections and device are the complete inputs to
/// the count. Weak keys invalidate on mutation without keeping old maps alive
/// or forcing a deep copy on the next write. Queue-only changes need no scan.
struct ReceiptKey {
    device: String,
    events: Weak<BTreeMap<String, Event>>,
    receipts: Weak<BTreeMap<String, String>>,
    published: Weak<BTreeSet<String>>,
    folders: Weak<folders::Records>,
    folders_published: Weak<BTreeSet<String>>,
    moves: Weak<BTreeMap<String, crate::mount::file_moves::Batch>>,
}

impl ReceiptKey {
    fn new(s: &Namespace) -> Self {
        Self {
            device: s.device.clone(),
            events: s.events.downgrade(),
            receipts: s.committed_intents.downgrade(),
            published: s.published.downgrade(),
            folders: s.folder_records.downgrade(),
            folders_published: s.folders_published.downgrade(),
            moves: s.move_outbox.downgrade(),
        }
    }

    fn matches(&self, s: &Namespace) -> bool {
        self.device == s.device
            && s.events.is(&self.events)
            && s.committed_intents.is(&self.receipts)
            && s.published.is(&self.published)
            && s.folder_records.is(&self.folders)
            && s.folders_published.is(&self.folders_published)
            && s.move_outbox.is(&self.moves)
    }
}

/// Longest the monitor thread polls for the namespace lock per tick. A
/// writer holding it longer is reported as busy, never waited for.
const GRACE: Duration = Duration::from_millis(20);

/// Reads the queue and counts from a held namespace guard. Only cheap clones
/// happen under the lock; the receipt count is walked after releasing it.
fn read(
    drive: &VirtualDrive,
    cached: &mut Option<(ReceiptKey, Backlog)>,
    state: StateGuard<'_>,
) -> (Vec<PendingItem>, Backlog) {
    let pending = state
        .pending
        .iter()
        .map(|intent| PendingItem {
            id: intent.id.clone(),
            path: intent.path.clone(),
            operation: if intent.spool.is_some() {
                QueueOperation::Write
            } else {
                QueueOperation::Delete
            },
            size: intent.size,
            spool: intent.spool.as_ref().map(|_| drive.spool_path(intent)),
        })
        .collect();
    if let Some((_, backlog)) = cached.as_ref().filter(|(key, _)| key.matches(&state)) {
        return (pending, *backlog);
    }
    // The maps/sets are copy-on-write. Release the namespace lock before
    // walking history and retain only counts between ticks.
    let key = ReceiptKey::new(&state);
    let events = state.events.clone();
    let receipts = state.committed_intents.clone();
    let published = state.published.clone();
    let folders = state.folder_records.clone();
    let folders_published = state.folders_published.clone();
    let moves = state.move_outbox.clone();
    drop(state);

    // A direct import has no intent. Conversely a commit receipt can outlive
    // a device change. A single event witnessed both ways counts only once.
    let local = events
        .iter()
        .filter(|(_, event)| event.device == key.device)
        .map(|(id, _)| id);
    let files: HashSet<_> = receipts
        .values()
        .chain(local)
        .filter(|id| !published.contains(*id))
        .collect();
    let folder_changes = folders
        .iter()
        .filter(|(id, folder)| folder.device == key.device && !folders_published.contains(*id))
        .count();
    // Count an arrival only once even when both its event and its witness
    // still need publication. No acknowledgement from another PC is implied.
    let witnesses = moves.values().flat_map(|batch| batch.edges.iter())
        .filter(|edge| published.contains(&edge.arrival)).count();
    let backlog = Backlog {
        file_changes: (files.len() as u64).saturating_add(witnesses as u64),
        folder_changes: folder_changes as u64,
    };
    *cached = Some((key, backlog));
    (pending, backlog)
}

/// Blocking observer with the old `Option` contract: kept for tests of the
/// observation itself. The mount uses [`observe`].
#[cfg(test)]
pub(super) fn observer(drive: Arc<VirtualDrive>) -> QueueFn {
    let mut cached: Option<(ReceiptKey, Backlog)> = None;
    Box::new(move || {
        let state = drive.state.lock().ok()?;
        Some(read(&drive, &mut cached, state))
    })
}

/// Monitor observer: one bounded `try_lock` per call. A held namespace is
/// `Busy` (the monitor keeps running and publishes nothing new), a poisoned
/// one `Unavailable` (the monitor stops, as before).
pub(super) fn observe(drive: Arc<VirtualDrive>) -> ObserveFn {
    let mut cached: Option<(ReceiptKey, Backlog)> = None;
    Box::new(move || match drive.state.probe(GRACE) {
        Probe::Ready(state) => {
            let (pending, backlog) = read(&drive, &mut cached, state);
            Observed::Ready(pending, backlog)
        }
        Probe::Busy => Observed::Busy,
        Probe::Poisoned => Observed::Unavailable,
    })
}

#[cfg(test)]
mod busy_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::virtual_drive::fixture;
    use crate::mount::virtual_tests::content;

    #[test]
    fn receipt_key_skips_unrelated_writes_but_invalidates_each_count_input() {
        let root = tempfile::tempdir().unwrap();
        let drive = fixture(root.path());
        let mut state = drive.state.lock().unwrap();
        let mut key = ReceiptKey::new(&state);
        state.pending.clear();
        state.bases.clear();
        assert!(key.matches(&state));
        state.device.push('a');
        assert!(!key.matches(&state));
        key = ReceiptKey::new(&state);
        state.events.clear();
        assert!(!key.matches(&state));
        key = ReceiptKey::new(&state);
        state.committed_intents.clear();
        assert!(!key.matches(&state));
        key = ReceiptKey::new(&state);
        state.published.clear();
        assert!(!key.matches(&state));
        key = ReceiptKey::new(&state);
        state.folder_records.clear();
        assert!(!key.matches(&state));
        key = ReceiptKey::new(&state);
        state.folders_published.clear();
        assert!(!key.matches(&state));
    }

    #[test]
    fn empty_queue_can_still_have_unpublished_file_and_folder_changes() {
        let root = tempfile::tempdir().unwrap();
        let drive = Arc::new(fixture(root.path()));
        drive.state.lock().unwrap().version = 6;
        let mut sample = observer(drive.clone());
        let intent = drive.begin("file").unwrap();
        std::fs::write(drive.spool_path(&intent), b"data").unwrap();
        // Neither counter covers an open write. The UI must not call this safe.
        let (open, before_seal) = sample().unwrap();
        assert!(open.is_empty());
        assert_eq!(before_seal, Backlog::default());
        drive.seal(intent).unwrap();
        let intent = drive.state.lock().unwrap().pending[0].clone();
        let (pending, backlog) = sample().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(backlog, Backlog::default());
        drive
            .commit_uploaded(&intent, Some(content(b"data")))
            .unwrap();
        let (pending, backlog) = sample().unwrap();
        assert!(pending.is_empty());
        assert_eq!(backlog.file_changes, 1); // event + receipt are one change
        let mut s = drive.state.lock().unwrap();
        let id = s.committed_intents[&intent.id].clone();
        s.add_folder("empty").unwrap();
        drop(s);
        let both = Backlog {
            file_changes: 1,
            folder_changes: 1,
        };
        assert_eq!(sample().unwrap().1, both);
        assert_eq!(sample().unwrap().1, both); // unchanged while a replica retries
        drive.state.lock().unwrap().published.insert(id);
        assert_eq!(
            sample().unwrap().1,
            Backlog {
                file_changes: 0,
                folder_changes: 1
            }
        );
        let mut s = drive.state.lock().unwrap();
        let ids: Vec<_> = s.folder_records.keys().cloned().collect();
        s.folders_published.extend(ids);
        drop(s);
        assert_eq!(sample().unwrap().1, Backlog::default());
    }

    #[test]
    fn direct_local_events_and_deletes_count_but_unacknowledged_peer_healing_does_not() {
        let root = tempfile::tempdir().unwrap();
        let drive = Arc::new(fixture(root.path()));
        let mut sample = observer(drive.clone());
        let mut s = drive.state.lock().unwrap();
        let local = s.device.clone();
        for (device, bytes) in [
            ("peer".to_owned(), Some(b"peer".as_slice())),
            (local.clone(), Some(b"new".as_slice())),
            (local, None),
        ] {
            let event = Event {
                version: 1,
                worker: "same-name".into(),
                device,
                path: "same-path".into(),
                parents: vec![],
                moved: None,
                content: bytes.map(content),
            };
            s.events.insert(event.id().unwrap(), event);
        }
        drop(s);
        assert_eq!(sample().unwrap().1.file_changes, 2);
        let mut s = drive.state.lock().unwrap();
        let ids: Vec<_> = s.events.keys().cloned().collect();
        s.published.extend(ids);
        drop(s);
        assert_eq!(sample().unwrap().1, Backlog::default());
    }

    #[test]
    fn unavailable_namespace_never_samples_as_an_empty_queue() {
        let root = tempfile::tempdir().unwrap();
        let drive = Arc::new(fixture(root.path()));
        let mut sample = observer(drive.clone());
        assert!(sample().is_some());
        assert!(std::thread::spawn(move || {
            let _guard = drive.state.lock().unwrap();
            panic!("synthetic poisoned namespace");
        })
        .join()
        .is_err());
        assert!(sample().is_none());
    }
}
