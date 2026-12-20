//! Two throwaway v6 namespaces; immutable file events arrive before folder records.
use super::*;
use crate::mount::history_bridge::testing::v6_drive;

#[test]
#[ignore = "explicit isolated mixed-version and updated-reader comparison"]
fn partial_arrival_then_reopen() {
    const N: usize = 5184;
    let tagged = match std::env::var("RPOOL_MOVE_LINEAGE_POOL").as_deref() {
        Ok("test") => true,
        Err(_) => false,
        _ => panic!("unexpected pool rollout flag"),
    };
    let events = source(N, 0);
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let drive = v6_drive(a_dir.path(), events.clone());
    let mut peer = Namespace::create("receiver").unwrap();
    peer.version = 6;
    peer.ingest(events.clone()).unwrap();
    peer.seed_folders().unwrap();
    {
        let mut s = drive.state.lock().unwrap();
        s.seed_folders().unwrap();
        s.add_folder("src/empty").unwrap();
        s.save(a_dir.path()).unwrap();
        peer.folder_records = s.folder_records.clone();
    }
    peer.save(b_dir.path()).unwrap();
    drive.rename_directory("src", "dst").unwrap();
    let moved = Namespace::load_existing(a_dir.path()).unwrap();
    let mut changes: Vec<_> = moved
        .events
        .iter()
        .filter(|(id, _)| !events.contains_key(*id))
        .collect();
    changes.sort_by_key(|(_, e)| e.content.is_none());
    assert_eq!(changes.len(), 2 * N);
    assert!(changes.iter().all(|(_, e)| e.moved.is_some() == tagged));
    let mut pos = 0;
    for end in [1, 136, N, 2 * N - 1, 2 * N] {
        let updates: BTreeMap<_, _> = changes[pos..end]
            .iter()
            .map(|(id, e)| ((*id).clone(), (*e).clone()))
            .collect();
        peer.ingest(updates).unwrap();
        peer.save(b_dir.path()).unwrap();
        peer = Namespace::load_existing(b_dir.path()).unwrap();
        let before = peer.events.len();
        let (id, e) = changes[0];
        peer.ingest(BTreeMap::from([(id.clone(), e.clone())]))
            .unwrap();
        assert_eq!(peer.events.len(), before);
        let files = peer.projected().unwrap();
        let old = files.keys().filter(|p| p.starts_with("src/")).count();
        let new = files.keys().filter(|p| p.starts_with("dst/")).count();
        let expected = if tagged && end < 2 * N {
            (N, 0)
        } else {
            (N - end.saturating_sub(N), end.min(N))
        };
        assert_eq!((old, new), expected);
        for i in 0..N {
            assert!(
                files.contains_key(&format!("src/f{i}.bin"))
                    || files.contains_key(&format!("dst/f{i}.bin"))
            );
        }
        assert!(peer.directories.contains("src/empty"));
        assert!(!peer.directories.contains("dst/empty"));
        eprintln!("PEER grouped={tagged} received={end} old={old} new={new} replay_idempotent=true old_empty=true new_empty=false");
        pos = end;
    }
    // A fully delivered file operation *alone* is not atomic with folders.
    for present in [true, false] {
        for (id, folder) in moved
            .folder_records
            .iter()
            .filter(|(_, f)| f.present == present)
        {
            peer.folder_records.insert(id.clone(), folder.clone());
        }
        peer.save(b_dir.path()).unwrap();
        peer = Namespace::load_existing(b_dir.path()).unwrap();
        assert_eq!(peer.directories.contains("src/empty"), present);
        assert!(peer.directories.contains("dst/empty"));
    }
    let saved = peer.projected().unwrap();
    assert_eq!(saved.len(), N);
    for e in events.values() {
        let dest = e.path.replacen("src/", "dst/", 1);
        assert_eq!(
            serde_json::to_vec(&saved[&dest].event.content).unwrap(),
            serde_json::to_vec(&e.content).unwrap()
        );
    }
    eprintln!("PEER_FINAL grouped={tagged} exact={N} old_empty=false new_empty=true");
}
