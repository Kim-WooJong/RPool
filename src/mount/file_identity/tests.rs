use super::*;
use crate::mount::{
    shared_model::{MoveTag, MOVE_EVENT_VERSION},
    virtual_tests::content,
};

#[derive(Default)]
struct Log {
    events: BTreeMap<String, Event>,
    edges: Vec<Edge>,
}

impl Log {
    fn add(&mut self, event: Event) -> String {
        let id = event.id().unwrap();
        self.events.insert(id.clone(), event);
        id
    }

    fn put(&mut self, path: &str, data: &[u8], parents: &[&str]) -> String {
        self.add(Event {
            version: 1,
            worker: "pc".into(),
            device: "device".into(),
            path: path.into(),
            parents: parents.iter().map(|p| p.to_string()).collect(),
            content: Some(content(data)),
            moved: None,
        })
    }

    fn delete(&mut self, source: &str) -> String {
        self.add(Event {
            version: 1,
            content: None,
            parents: vec![source.into()],
            moved: None,
            ..self.events[source].clone()
        })
    }

    fn legacy(&mut self, source: &str, to: &str, tombstones: Vec<String>) -> String {
        let departure = self.delete(source);
        let arrival = self.add(Event {
            version: 1,
            path: to.into(),
            parents: tombstones,
            moved: None,
            ..self.events[source].clone()
        });
        self.edges.push(Edge {
            source: source.into(),
            departure,
            arrival: arrival.clone(),
        });
        arrival
    }

    fn tagged(&mut self, source: &str, to: &str, operation: &str, members: u32) -> String {
        let original = self.events[source].clone();
        let tag = MoveTag {
            operation: operation.repeat(64),
            members,
            source: source.into(),
            from: original.path.clone(),
            to: to.into(),
        };
        self.add(Event {
            version: MOVE_EVENT_VERSION,
            parents: vec![source.into()],
            content: None,
            moved: Some(tag.clone()),
            ..original.clone()
        });
        self.add(Event {
            version: MOVE_EVENT_VERSION,
            path: to.into(),
            parents: vec![],
            moved: Some(tag),
            ..original
        })
    }

    fn resolve(&self) -> BTreeMap<String, Head> {
        resolve_all(&self.events, &self.edges).unwrap()
    }
}

fn expect(map: &BTreeMap<String, Head>, anchors: &[&str], root: &str, tip: &str) {
    for &anchor in anchors {
        assert_eq!(map[anchor].file_id, root);
        assert_eq!(map[anchor].revision, tip);
    }
}

#[test]
fn edit_legacy_move_folder_move_edit_and_reused_slots() {
    let mut log = Log::default();
    let old = log.put("dir/x", b"a", &[]);
    let tombstone = log.delete(&old);
    let root = log.put("x", b"a", &[]);
    let edit = log.put("x", b"b", &[&root]);
    let moved = log.legacy(&edit, "dir/x", vec![tombstone]);
    let departure = log.edges[0].departure.clone();
    log.edges.push(log.edges[0].clone());
    let new_x = log.put("x", b"b", &[&departure]);
    let y = log.put("dir/y", b"b", &[]);
    let x2 = log.tagged(&moved, "new/x", "a", 2);
    let y2 = log.tagged(&y, "new/y", "a", 2);
    let tip = log.put("new/x", b"c", &[&x2]);
    let map = log.resolve();
    expect(&map, &[&root, &edit, &moved, &x2, &tip], &root, &tip);
    expect(&map, &[&y, &y2], &y, &y2);
    expect(&map, &[&new_x], &new_x, &new_x);
    assert!(!map.contains_key(&old));
    assert_eq!(map.len(), 8);
}

#[test]
fn deletion_and_equal_bytes_are_not_move_evidence() {
    let mut log = Log::default();
    let old = log.put("a", b"x", &[]);
    let gone = log.delete(&old);
    let copy = log.put("b", b"x", &[]);
    let new = log.put("a", b"x", &[&gone]);
    let map = log.resolve();
    assert_eq!(map.len(), 2);
    expect(&map, &[&copy], &copy, &copy);
    expect(&map, &[&new], &new, &new);
}

#[test]
fn only_a_merge_of_one_uninterrupted_identity_can_restore_a_fork() {
    let mut log = Log::default();
    let root = log.put("a", b"0", &[]);
    let left = log.put("a", b"1", &[&root]);
    let right = log.put("a", b"2", &[&root]);
    assert!(log.resolve().is_empty());
    let merge = log.put("a", b"1", &[&left, &right]);
    expect(&log.resolve(), &[&root, &left, &right, &merge], &root, &merge);
    let other = log.put("a", b"3", &[]);
    let bad = log.put("a", b"1", &[&merge, &other]);
    log.put("a", b"4", &[&bad]);
    assert!(log.resolve().is_empty());
}

#[test]
fn delete_edit_conflict_cannot_redirect_or_bridge_a_tombstone() {
    let mut log = Log::default();
    let root = log.put("a", b"0", &[]);
    let edit = log.put("a", b"1", &[&root]);
    let gone = log.delete(&root);
    assert!(log.resolve().is_empty());
    log.put("a", b"1", &[&edit, &gone]);
    assert!(log.resolve().is_empty());
}

#[test]
fn two_live_destinations_or_a_late_source_edit_block_the_entire_identity() {
    for late_edit in [false, true] {
        let mut log = Log::default();
        let root = log.put("a", b"1", &[]);
        let arrival = log.legacy(&root, "b", vec![]);
        log.put("b", b"2", &[&arrival]);
        if late_edit {
            log.put("a", b"3", &[&root]);
        } else {
            log.tagged(&root, "c", "b", 1);
        }
        assert!(log.resolve().is_empty());
    }
}

#[test]
fn evidence_cannot_bind_one_arrival_to_two_identical_sources() {
    let mut log = Log::default();
    let x = log.put("x", b"1", &[]);
    let y = log.put("y", b"1", &[]);
    let first = log.legacy(&x, "z", vec![]);
    assert_eq!(first, log.legacy(&y, "z", vec![]));
    assert!(log.resolve().is_empty());
    log.edges.reverse();
    assert!(log.resolve().is_empty());
}

#[test]
fn held_folder_member_and_its_descendants_do_not_leak_as_creations() {
    let mut log = Log::default();
    let x = log.put("dir/x", b"1", &[]);
    let arrival = log.tagged(&x, "new/x", "a", 2);
    let edit = log.put("new/x", b"2", &[&arrival]);
    let after = log.legacy(&edit, "elsewhere", vec![]);
    let unrelated = log.put("other", b"1", &[]);
    let map = log.resolve();
    assert_eq!(map.len(), 1);
    expect(&map, &[&unrelated], &unrelated, &unrelated);
    let y = log.put("dir/y", b"1", &[]);
    log.tagged(&y, "new/y", "a", 2);
    expect(&log.resolve(), &[&x, &arrival, &edit, &after], &x, &after);
}

#[test]
fn a_held_merge_cannot_make_its_other_input_look_settled() {
    let mut log = Log::default();
    let source = log.put("x", b"1", &[]);
    let held = log.tagged(&source, "y", "a", 2);
    let other = log.put("y", b"2", &[]);
    log.put("y", b"3", &[&held, &other]);
    assert!(log.resolve().is_empty());
}

#[test]
fn a_cycle_using_only_explicit_move_links_is_rejected() {
    let mut log = Log::default();
    let x = log.put("x", b"1", &[]);
    let y = log.legacy(&x, "y", vec![]);
    assert_eq!(log.legacy(&y, "x", vec![]), x);
    assert!(resolve_all(&log.events, &log.edges).is_err());
}

#[test]
fn missing_or_cross_path_parents_and_cycles_fail_closed() {
    let mut log = Log::default();
    let a = log.put("a", b"0", &[]);
    let b = log.put("b", b"1", &[&a]);
    assert!(resolve_all(&log.events, &[]).is_err());
    log.events.get_mut(&b).unwrap().path = "a".into();
    log.events.get_mut(&a).unwrap().parents = vec![b.clone()];
    assert!(resolve_all(&log.events, &[]).is_err());
    log.events.remove(&b);
    assert!(resolve_all(&log.events, &[]).is_err());
}

#[test]
fn deep_history_needs_no_recursive_walk() {
    let mut log = Log::default();
    let first = log.put("x", b"0", &[]);
    let mut last = first.clone();
    for _ in 0..10_000 {
        last = log.put("x", b"1", &[&last]);
    }
    let map = log.resolve();
    assert_eq!(map.len(), 10_001);
    expect(&map, &[&first, &last], &first, &last);
}
