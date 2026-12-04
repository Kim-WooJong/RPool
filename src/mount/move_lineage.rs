//! Pure metadata projection for explicitly grouped moves. A partial move
//! is retained in the log, but neither half changes the reader's namespace.
use super::shared_model::{Event, MoveTag};
use crate::prelude::*;
use std::borrow::Cow;

#[derive(Default)]
struct Pair<'a> {
    departure: Option<&'a str>,
    arrival: Option<&'a str>,
}
#[derive(Default)]
struct Group<'a> {
    size: u32,
    invalid: bool,
    pairs: BTreeMap<&'a str, Pair<'a>>,
}

#[derive(Debug)]
pub(crate) struct Link<'a> {
    pub(crate) tag: &'a MoveTag,
    pub(crate) departure: &'a str,
    pub(crate) arrival: &'a str,
}

pub(crate) fn complete(events: &BTreeMap<String, Event>) -> Result<Vec<Link<'_>>> {
    let mut groups = BTreeMap::<&str, Group<'_>>::new();
    for (id, event) in events {
        let Some(tag) = &event.moved else { continue };
        let group = groups.entry(&tag.operation).or_default();
        if group.size != 0 && group.size != tag.members {
            group.invalid = true;
        }
        group.size = tag.members;
        let pair = group.pairs.entry(&tag.source).or_default();
        let side = if event.content.is_some() {
            &mut pair.arrival
        } else {
            &mut pair.departure
        };
        if side.replace(id).is_some() {
            group.invalid = true;
        }
    }
    let mut links = Vec::new();
    for group in groups.values() {
        if group.invalid || group.pairs.len() != group.size as usize {
            continue;
        }
        let mut ready = Vec::with_capacity(group.pairs.len());
        let mut destinations = BTreeSet::new();
        for (source, pair) in &group.pairs {
            let (Some(departure), Some(arrival), Some(original)) =
                (pair.departure, pair.arrival, events.get(*source))
            else {
                break;
            };
            let a = &events[arrival];
            let d = &events[departure];
            let tag = a.moved.as_ref().expect("tagged arrival");
            if d.moved.as_ref() != Some(tag)
                || a.device != d.device
                || a.worker != d.worker
                || original.path != tag.from
                || !destinations.insert(&tag.to)
                || original.content.is_none()
                || serde_json::to_vec(&a.content)? != serde_json::to_vec(&original.content)?
            {
                break;
            }
            ready.push(Link {
                tag,
                departure,
                arrival,
            });
        }
        if ready.len() == group.pairs.len() {
            links.extend(ready);
        }
    }
    Ok(links)
}

/// Holds back incomplete groups and any revisions depending on them. The
/// same known immutable event set is the only input; no PC or time preference.
pub(crate) fn effective(
    events: &BTreeMap<String, Event>,
) -> Result<Cow<'_, BTreeMap<String, Event>>> {
    if !events.values().any(|e| e.moved.is_some()) {
        return Ok(Cow::Borrowed(events));
    }
    let done: BTreeSet<&str> = complete(events)?
        .iter()
        .map(|l| l.tag.operation.as_str())
        .collect();
    let mut operations = BTreeMap::<&str, Vec<&str>>::new();
    let mut children = BTreeMap::<&str, Vec<&str>>::new();
    let mut queue = Vec::new();
    for (id, event) in events {
        for parent in &event.parents {
            children.entry(parent).or_default().push(id);
        }
        if let Some(tag) = &event.moved {
            operations.entry(&tag.operation).or_default().push(id);
            children.entry(&tag.source).or_default().push(id);
            if !done.contains(tag.operation.as_str()) {
                queue.push(id.as_str());
            }
        }
    }
    let mut hidden = BTreeSet::new();
    let mut held = BTreeSet::new();
    while let Some(id) = queue.pop() {
        if !hidden.insert(id) {
            continue;
        }
        queue.extend(children.get(id).into_iter().flatten().copied());
        if let Some(tag) = &events[id].moved {
            if held.insert(tag.operation.as_str()) {
                queue.extend(operations[tag.operation.as_str()].iter().copied());
            }
        }
    }
    if hidden.is_empty() {
        return Ok(Cow::Borrowed(events));
    }
    Ok(Cow::Owned(
        events
            .iter()
            .filter(|(id, _)| !hidden.contains(id.as_str()))
            .map(|(id, event)| (id.clone(), event.clone()))
            .collect(),
    ))
}

fn descends(events: &BTreeMap<String, Event>, id: &str, ancestor: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut queue = vec![id];
    while let Some(id) = queue.pop() {
        if id == ancestor {
            return true;
        }
        if seen.insert(id) {
            if let Some(event) = events.get(id) {
                queue.extend(event.parents.iter().map(String::as_str));
            }
        }
    }
    false
}

#[derive(Debug)]
pub(super) struct Carry<'a> {
    pub(super) from: &'a str,
    pub(super) to: &'a str,
    pub(super) edit: &'a str,
}

/// For an unambiguous completed move, preserve a late ordinary edit as a
/// branch beside the current destination. An ambiguous/missing destination
/// leaves the original path's conflict untouched.
pub(super) fn carries<'a>(
    events: &'a BTreeMap<String, Event>,
    heads: &'a BTreeMap<String, BTreeSet<String>>,
) -> Result<Vec<Carry<'a>>> {
    let links = complete(events)?;
    if links.is_empty() {
        return Ok(Vec::new());
    }
    let mut sources = BTreeMap::<&str, Vec<&Link<'_>>>::new();
    for link in &links {
        sources.entry(&link.tag.from).or_default().push(link);
    }
    let mut out = Vec::new();
    for (path, candidates) in &sources {
        let Some(ids) = heads.get(*path) else {
            continue;
        };
        for id in ids {
            let event = &events[id];
            if event.content.is_none() || event.moved.is_some() {
                continue;
            }
            let matching: Vec<_> = candidates
                .iter()
                .filter(|link| {
                    descends(events, id, &link.tag.source) && !descends(events, id, link.departure)
                })
                .collect();
            let [first] = matching.as_slice() else {
                continue;
            };
            let mut last = **first;
            let mut visited = BTreeSet::new();
            let mut ambiguous = false;
            loop {
                if !visited.insert(last.arrival) {
                    ambiguous = true;
                    break;
                }
                let following: Vec<_> = sources
                    .get(last.tag.to.as_str())
                    .into_iter()
                    .flatten()
                    .filter(|link| descends(events, &link.tag.source, last.arrival))
                    .collect();
                match following.as_slice() {
                    [] => break,
                    [next] => last = **next,
                    _ => {
                        ambiguous = true;
                        break;
                    }
                }
            }
            if !ambiguous
                && last.tag.to != *path
                && heads.get(&last.tag.to).is_some_and(|ids| {
                    ids.iter().any(|id| {
                        events[id].content.is_some() && descends(events, id, last.arrival)
                    })
                })
            {
                out.push(Carry {
                    from: path,
                    to: &last.tag.to,
                    edit: id,
                });
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::{peer_projection, shared_model::MOVE_EVENT_VERSION, virtual_tests::content};

    fn file(path: &str, bytes: &[u8], parents: Vec<String>) -> Event {
        Event {
            version: 1,
            worker: "pc".into(),
            device: "device".into(),
            path: path.into(),
            content: Some(content(bytes)),
            parents,
            moved: None,
        }
    }
    fn movement(source: &Event, to: &str, operation: &str, members: u32) -> (Event, Event) {
        let id = source.id().unwrap();
        let tag = MoveTag {
            operation: operation.into(),
            members,
            source: id.clone(),
            from: source.path.clone(),
            to: to.into(),
        };
        let arrival = Event {
            version: MOVE_EVENT_VERSION,
            path: to.into(),
            parents: vec![],
            moved: Some(tag.clone()),
            ..source.clone()
        };
        let departure = Event {
            version: MOVE_EVENT_VERSION,
            parents: vec![id],
            content: None,
            moved: Some(tag),
            ..source.clone()
        };
        (arrival, departure)
    }
    fn graph(files: &[&Event]) -> BTreeMap<String, Event> {
        files
            .iter()
            .map(|e| (e.id().unwrap(), (*e).clone()))
            .collect()
    }

    #[test]
    fn peer_move_neither_half_is_visible_until_the_entire_operation_arrives() {
        let one = file("from/one", b"one", vec![]);
        let two = file("from/two", b"two", vec![]);
        let (a, ad) = movement(&one, "to/one", &"a".repeat(64), 2);
        let (b, bd) = movement(&two, "to/two", &"a".repeat(64), 2);
        let changes = [&a, &bd, &b, &ad];
        for set in 0u8..16 {
            let mut input = vec![&one, &two];
            for (i, event) in changes.iter().enumerate() {
                if set & (1 << i) != 0 {
                    input.push(event);
                }
            }
            let view = peer_projection::project(&graph(&input)).unwrap();
            let expected = if set == 15 {
                ["to/one", "to/two"]
            } else {
                ["from/one", "from/two"]
            };
            assert_eq!(
                view.files.keys().map(String::as_str).collect::<Vec<_>>(),
                expected,
                "subset {set}"
            );
        }
    }

    #[test]
    fn peer_move_late_edit_follows_the_exact_operation_chain_as_a_branch() {
        let original = file("a", b"initial", vec![]);
        let (b, ad) = movement(&original, "b", &"1".repeat(64), 1);
        let (c, bd) = movement(&b, "c", &"2".repeat(64), 1);
        let late = file("a", b"late", vec![original.id().unwrap()]);
        let other = file("elsewhere", b"initial", vec![]);
        let all = graph(&[&original, &b, &ad, &c, &bd, &late, &other]);
        let output = peer_projection::project(&all).unwrap();
        assert!(!output.files.contains_key("a") && !output.files.contains_key("b"));
        assert_eq!(output.files["c"].event_id, c.id().unwrap());
        assert_eq!(output.files["elsewhere"].event_id, other.id().unwrap());
        let (name, exact) = output
            .files
            .iter()
            .find(|(_, r)| r.event_id == late.id().unwrap())
            .unwrap();
        assert!(name.starts_with("c_"), "{name}");
        assert_eq!(
            exact.event.content.as_ref().unwrap().hash,
            blake3::hash(b"late").to_hex().as_str()
        );
        assert!(output.carried.contains(&late.id().unwrap()));
        assert!(output.conflicts.iter().any(|group| group.path == "c"));
    }

    #[test]
    fn peer_move_concurrent_destinations_do_not_guess_where_to_carry() {
        let original = file("a", b"initial", vec![]);
        let (b, bd) = movement(&original, "b", &"1".repeat(64), 1);
        let (c, cd) = movement(&original, "c", &"2".repeat(64), 1);
        let late = file("a", b"late", vec![original.id().unwrap()]);
        let view = peer_projection::project(&graph(&[&original, &b, &bd, &c, &cd, &late])).unwrap();
        assert!(view.carried.is_empty());
        assert!(view.files.contains_key("b") && view.files.contains_key("c"));
        assert!(view
            .files
            .values()
            .any(|r| r.event_id == late.id().unwrap()));
    }

    #[test]
    fn peer_move_late_edit_does_not_take_a_recreated_source_slot() {
        let original = file("a", b"original", vec![]);
        let (arrival, departure) = movement(&original, "b", &"a".repeat(64), 1);
        let late = file("a", b"late", vec![original.id().unwrap()]);
        let recreated = file("a", b"new file", vec![departure.id().unwrap()]);
        let view = peer_projection::project(&graph(&[
            &original, &arrival, &departure, &late, &recreated,
        ]))
        .unwrap();
        assert_eq!(view.files["a"].event_id, recreated.id().unwrap());
        assert_eq!(view.files["b"].event_id, arrival.id().unwrap());
        assert!(view
            .files
            .values()
            .any(|r| r.event_id == late.id().unwrap()));
        assert!(!view.conflicts.iter().any(|conflict| conflict.path == "a"));
        let removed = Event {
            content: None,
            parents: vec![arrival.id().unwrap()],
            ..file("b", b"", vec![])
        };
        let view =
            peer_projection::project(&graph(&[&original, &arrival, &departure, &late, &removed]))
                .unwrap();
        assert!(!view
            .files
            .values()
            .any(|r| r.event_id == original.id().unwrap()));
        assert!(view
            .files
            .values()
            .any(|r| r.event_id == late.id().unwrap()));
    }

    #[test]
    fn peer_move_out_of_order_ingest_and_reopen_keep_a_complete_view() {
        use crate::mount::{history_bridge::testing::v6_drive, namespace::Namespace};
        let base = file("before", b"before", vec![]);
        let (at, gone) = movement(&base, "after", &"e".repeat(64), 1);
        let edit = file("before", b"late", vec![base.id().unwrap()]);
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let mut snapshots = Vec::new();
        for (root, first_half, second_half) in
            [(first.path(), &at, &gone), (second.path(), &gone, &at)]
        {
            let drive = v6_drive(root, graph(&[&base]));
            {
                let mut state = drive.state.lock().unwrap();
                state.ingest(graph(&[first_half])).unwrap();
                state.save(root).unwrap();
            }
            drop(drive);
            let mut reopened = Namespace::load_existing(root).unwrap();
            assert!(reopened.projected().unwrap().contains_key("before"));
            assert!(!reopened.projected().unwrap().contains_key("after"));
            reopened.ingest(graph(&[&edit, second_half])).unwrap();
            reopened.save(root).unwrap();
            let reopened = Namespace::load_existing(root).unwrap();
            let view = reopened.projected().unwrap();
            assert_eq!(view["after"].event_id, at.id().unwrap());
            assert!(view.values().any(|r| r.event_id == edit.id().unwrap()));
            snapshots.push(
                view.iter()
                    .map(|(path, r)| (path.clone(), r.event_id.clone()))
                    .collect::<BTreeMap<_, _>>(),
            );
        }
        assert_eq!(snapshots[0], snapshots[1]);
    }

    #[test]
    fn peer_move_rejects_invalid_roles_without_changing_legacy_json() {
        let original = file("from", b"bytes", vec![]);
        let encoded = serde_json::to_vec(&original).unwrap();
        assert!(!String::from_utf8(encoded.clone())
            .unwrap()
            .contains("moved"));
        assert_eq!(
            original.id().unwrap(),
            blake3::hash(&encoded).to_hex().as_str()
        );
        let (mut arrival, departure) = movement(&original, "to", &"a".repeat(64), 1);
        assert!(arrival.validate().is_ok() && departure.validate().is_ok());
        arrival.version = 1;
        assert!(arrival.validate().is_err());
        let unrelated = file("other", b"other", vec![]);
        let mut invalid = departure;
        let unrelated_id = unrelated.id().unwrap();
        invalid.moved.as_mut().unwrap().source = unrelated_id.clone();
        invalid.parents = vec![unrelated_id];
        assert!(invalid.validate().is_ok()); // Per-event validation cannot see the parent path.
        assert!(peer_projection::project(&graph(&[&original, &unrelated, &invalid])).is_err());
    }
}
