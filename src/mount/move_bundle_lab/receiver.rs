//! Opt-in lab reader for one inventory. Every member and dependency is
//! verified before anything changes; the whole bundle then lands in ONE
//! namespace save, and a receipt is issued only from the reloaded state.
//!
//! Stateless between calls: each call starts from the durable namespace on
//! disk, so a restart needs no held-batch file. Immutable pool objects stay
//! where they are until the batch is whole. The caller must own the
//! workspace exclusively (the lab never runs beside a mounted drive).
use super::inventory::{FileMember, Inventory};
use super::receipt::{self, Receipt};
use super::{canonical, hex64, within, Kind, Object, MAX_DELIVERY_BYTES, MAX_OBJECTS};
use crate::mount::folders::{self, FolderRecord};
use crate::mount::metadata_limits::RECORD_BYTES_MAX;
use crate::mount::namespace::Namespace;
use crate::mount::shared_model::{overlaps, Event, MoveTag, MOVE_EVENT_VERSION};
use crate::prelude::*;

/// Nothing changed; the batch may become applicable later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Hold {
    /// The requested inventory object has not arrived.
    Inventory,
    /// Members still missing (a file counts until both halves arrived).
    Members { files: usize, folders: usize },
    /// Every member arrived, but this PC lacks records they depend on.
    Dependencies { events: usize, folders: usize },
}

/// Nothing changed; this batch is never applied as delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    /// Too many objects or bytes before anything was parsed.
    Bounds,
    /// Unparseable, non-canonical or wrongly identified object.
    Corrupt,
    /// Another pool scope, or this device is not a named receiver.
    Foreign,
    /// Well-formed objects that contradict the inventory or each other.
    Tampered,
    /// Every member is already known but this PC no longer shows the move.
    Stale,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// One durable transition happened; the receipt follows its reload.
    Applied(Receipt),
    /// Already durably shown here; no transition, receipt from disk state.
    AlreadyApplied(Receipt),
    Held(Hold),
    /// A local change on this PC touches the move; no transition, no guess.
    Conflict(String),
    Refused(Refusal, String),
}

fn refuse(kind: Refusal, why: impl std::fmt::Display) -> Result<Verdict> {
    Ok(Verdict::Refused(kind, why.to_string()))
}

fn parse_event(id: &str, bytes: &[u8]) -> Result<Event> {
    let event: Event = serde_json::from_slice(bytes)?;
    event.validate()?;
    anyhow::ensure!(event.id()? == id, "event identity mismatch");
    Ok(event)
}

fn find<'a>(
    delivered: &'a BTreeMap<&str, Event>,
    state: &'a Namespace,
    id: &str,
) -> Option<&'a Event> {
    delivered.get(id).or_else(|| state.events.get(id))
}

fn find_folder<'a>(
    delivered: &'a BTreeMap<&str, FolderRecord>,
    state: &'a Namespace,
    id: &str,
) -> Option<&'a FolderRecord> {
    delivered.get(id).or_else(|| state.folder_records.get(id))
}

/// Both halves carry exactly the inventory's tag and the bound sender.
fn check_pair(
    inventory: &Inventory,
    file: &FileMember,
    departure: &Event,
    arrival: &Event,
) -> Result<()> {
    let expected = MoveTag {
        operation: inventory
            .operation
            .clone()
            .context("file member without operation")?,
        members: u32::try_from(inventory.files.len())?,
        source: file.source.clone(),
        from: file.from.clone(),
        to: file.to.clone(),
    };
    for (event, arrives) in [(departure, false), (arrival, true)] {
        anyhow::ensure!(
            event.moved.as_ref() == Some(&expected),
            "member tag differs from the inventory"
        );
        anyhow::ensure!(
            event.version == MOVE_EVENT_VERSION
                && event.device == inventory.sender_device
                && event.worker == inventory.sender_worker,
            "member not written by the bound sender"
        );
        anyhow::ensure!(
            event.content.is_some() == arrives,
            "member role differs from the inventory"
        );
    }
    anyhow::ensure!(
        departure.path == file.from
            && departure.parents.as_slice() == [file.source.as_str()]
            && arrival.path == file.to,
        "member path or ancestry differs from the inventory"
    );
    Ok(())
}

/// Whether `state` durably shows exactly the inventory's outcome and
/// nothing local touches it. Metadata only; file bodies are never read.
fn satisfied(state: &Namespace, inventory: &Inventory) -> std::result::Result<(), String> {
    let view = state.full_projection().map_err(|e| format!("{e:#}"))?;
    let touches = |p: &str| overlaps(p, &inventory.from) || overlaps(p, &inventory.to);
    if view.conflicts.iter().any(|c| touches(c.path.as_str())) {
        return Err("a conflict touches the source or destination".into());
    }
    if state
        .pending
        .iter()
        .any(|i| touches(i.path.as_str()) || touches(i.event_path.as_str()))
    {
        return Err("a local pending change touches the source or destination".into());
    }
    for file in &inventory.files {
        if !state.events.contains_key(&file.departure) || !state.events.contains_key(&file.arrival)
        {
            return Err("a member is not recorded".into());
        }
        if view.files.get(&file.to).map(|r| r.event_id.as_str()) != Some(file.arrival.as_str()) {
            return Err("a destination does not show the moved revision".into());
        }
    }
    let shown: BTreeSet<&str> = inventory.files.iter().map(|f| f.to.as_str()).collect();
    if view.files.keys().any(|p| {
        within(p, &inventory.from) || (within(p, &inventory.to) && !shown.contains(p.as_str()))
    }) {
        return Err("the source still shows files or the destination shows others".into());
    }
    for folder in &inventory.folders {
        if !state.folder_records.contains_key(&folder.id) {
            return Err("a folder member is not recorded".into());
        }
        if folder.present != state.directories.contains(&folder.path) {
            return Err("a folder is not shown as the inventory requires".into());
        }
    }
    if state.directories.iter().any(|d| within(d, &inventory.from)) {
        return Err("the source folder is still shown".into());
    }
    Ok(())
}

fn issue(id: &str, inventory: &Inventory, state: &Namespace) -> Result<Receipt> {
    Ok(Receipt {
        kind: receipt::KIND.into(),
        version: 1,
        inventory: id.into(),
        scope: inventory.scope.clone(),
        sender_device: inventory.sender_device.clone(),
        receiver_device: state.device.clone(),
        receiver_generation: state.generation,
        expectation: inventory.expectation(id)?,
        evidence: receipt::EVIDENCE.into(),
        file_bodies_verified: false,
    })
}

/// Evaluates one inventory against untrusted `objects` (any order, repeats
/// allowed) for the v6 workspace at `root`. `Err` only for local I/O or an
/// uncertain save: then reload before retrying; nothing was acknowledged.
pub(super) fn receive(
    root: &Path,
    pool: &str,
    inventory_id: &str,
    objects: &[Object],
) -> Result<Verdict> {
    if objects.len() > MAX_OBJECTS
        || objects.iter().any(|o| o.bytes.len() > RECORD_BYTES_MAX)
        || objects
            .iter()
            .try_fold(0usize, |total, o| total.checked_add(o.bytes.len()))
            .is_none_or(|total| total > MAX_DELIVERY_BYTES)
    {
        return refuse(Refusal::Bounds, "delivery exceeds the lab bounds");
    }
    let mut index: BTreeMap<(Kind, &str), &[u8]> = BTreeMap::new();
    for object in objects {
        if !hex64(&object.id) {
            return refuse(Refusal::Corrupt, "invalid object id");
        }
        if let Some(previous) = index.insert((object.kind, object.id.as_str()), &object.bytes) {
            if previous != object.bytes.as_slice() {
                return refuse(Refusal::Corrupt, "one id delivered with different bytes");
            }
        }
    }
    let Some(&bytes) = index.get(&(Kind::Inventory, inventory_id)) else {
        return Ok(Verdict::Held(Hold::Inventory));
    };
    let (actual, inventory): (String, Inventory) = match canonical(bytes) {
        Ok(parsed) => parsed,
        Err(e) => return refuse(Refusal::Corrupt, format!("inventory: {e:#}")),
    };
    if actual != inventory_id {
        return refuse(Refusal::Corrupt, "inventory bytes do not match its id");
    }
    if let Err(e) = inventory.validate() {
        return refuse(Refusal::Tampered, format!("{e:#}"));
    }

    let state = Namespace::load_existing(root).context("open the receiver namespace")?;
    anyhow::ensure!(state.version == 6, "the lab receiver needs a v6 namespace");
    if inventory.scope != crate::mount::pool_sync::scope(pool)? {
        return refuse(Refusal::Foreign, "inventory belongs to another pool scope");
    }
    if inventory.sender_device == state.device
        || inventory.receivers.binary_search(&state.device).is_err()
    {
        return refuse(Refusal::Foreign, "this device is not a named receiver");
    }

    let mut events: BTreeMap<&str, Event> = BTreeMap::new();
    let mut records: BTreeMap<&str, FolderRecord> = BTreeMap::new();
    for (&(kind, id), &bytes) in &index {
        match kind {
            Kind::Inventory => {}
            Kind::Event => match parse_event(id, bytes) {
                Ok(event) => {
                    events.insert(id, event);
                }
                Err(e) => return refuse(Refusal::Corrupt, format!("event {id}: {e:#}")),
            },
            Kind::Folder => match folders::parse(id, bytes) {
                Ok(record) => {
                    records.insert(id, record);
                }
                Err(e) => return refuse(Refusal::Corrupt, format!("folder {id}: {e:#}")),
            },
        }
    }
    let listed: BTreeSet<&str> = inventory
        .files
        .iter()
        .flat_map(|f| [f.departure.as_str(), f.arrival.as_str()])
        .collect();
    if let Some(operation) = &inventory.operation {
        if events.iter().any(|(id, e)| {
            e.moved
                .as_ref()
                .is_some_and(|tag| tag.operation == *operation)
                && !listed.contains(id)
        }) {
            return refuse(
                Refusal::Tampered,
                "delivery holds an unlisted member of this operation",
            );
        }
    }

    // Members: verify each one that is complete; count the rest.
    let (mut missing_files, mut missing_folders) = (0, 0);
    let mut needs_events: BTreeSet<&str> = BTreeSet::new();
    let mut needs_folders: BTreeSet<&str> = BTreeSet::new();
    for file in &inventory.files {
        let (Some(departure), Some(arrival)) = (
            find(&events, &state, &file.departure),
            find(&events, &state, &file.arrival),
        ) else {
            missing_files += 1;
            continue;
        };
        if let Err(e) = check_pair(&inventory, file, departure, arrival) {
            return refuse(Refusal::Tampered, format!("{e:#}"));
        }
        needs_events.insert(file.source.as_str());
        needs_events.extend(arrival.parents.iter().map(String::as_str));
    }
    for member in &inventory.folders {
        let Some(record) = find_folder(&records, &state, &member.id) else {
            missing_folders += 1;
            continue;
        };
        if record.device != inventory.sender_device
            || record.path != member.path
            || record.present != member.present
        {
            return refuse(
                Refusal::Tampered,
                "folder record differs from the inventory",
            );
        }
        needs_folders.extend(record.parents.iter().map(String::as_str));
    }
    if missing_files + missing_folders != 0 {
        return Ok(Verdict::Held(Hold::Members {
            files: missing_files,
            folders: missing_folders,
        }));
    }

    // Dependencies: the listed set must be exactly what the members need.
    let member_folders: BTreeSet<&str> = inventory.folders.iter().map(|m| m.id.as_str()).collect();
    needs_folders.retain(|id| !member_folders.contains(id));
    let listed_events: BTreeSet<&str> = inventory
        .requires_events
        .iter()
        .map(String::as_str)
        .collect();
    let listed_folders: BTreeSet<&str> = inventory
        .requires_folders
        .iter()
        .map(String::as_str)
        .collect();
    if needs_events != listed_events || needs_folders != listed_folders {
        return refuse(
            Refusal::Tampered,
            "dependency list differs from what the members need",
        );
    }
    let absent_events = needs_events
        .iter()
        .filter(|&&id| !state.events.contains_key(id))
        .count();
    let absent_folders = needs_folders
        .iter()
        .filter(|&&id| !state.folder_records.contains_key(id))
        .count();
    if absent_events + absent_folders != 0 {
        return Ok(Verdict::Held(Hold::Dependencies {
            events: absent_events,
            folders: absent_folders,
        }));
    }
    for file in &inventory.files {
        let source = &state.events[file.source.as_str()];
        let arrival = find(&events, &state, &file.arrival).context("member vanished")?;
        if source.path != file.from
            || source.content.is_none()
            || serde_json::to_vec(&source.content)? != serde_json::to_vec(&arrival.content)?
        {
            return refuse(
                Refusal::Tampered,
                "an arrival does not carry its source revision",
            );
        }
    }

    let known =
        inventory.files.iter().all(|f| {
            state.events.contains_key(&f.departure) && state.events.contains_key(&f.arrival)
        }) && inventory
            .folders
            .iter()
            .all(|m| state.folder_records.contains_key(&m.id));
    if known {
        return match satisfied(&state, &inventory) {
            Ok(()) => Ok(Verdict::AlreadyApplied(issue(
                inventory_id,
                &inventory,
                &state,
            )?)),
            Err(why) => refuse(
                Refusal::Stale,
                format!("every member is known but the move is no longer shown: {why}"),
            ),
        };
    }

    // One private candidate holding the WHOLE bundle.
    let mut new_events = BTreeMap::new();
    for file in &inventory.files {
        for id in [&file.departure, &file.arrival] {
            if !state.events.contains_key(id) {
                let event = find(&events, &state, id).context("member vanished")?;
                new_events.insert(id.clone(), event.clone());
            }
        }
    }
    let mut new_folders = Vec::new();
    for member in &inventory.folders {
        if !state.folder_records.contains_key(&member.id) {
            let record = records
                .get(member.id.as_str())
                .context("folder member vanished")?;
            new_folders.push((member.id.clone(), record.clone()));
        }
    }
    let mut next = state.clone();
    if let Err(e) = next.ingest(new_events) {
        return refuse(Refusal::Tampered, format!("{e:#}"));
    }
    next.folder_records.extend(new_folders);
    if let Err(e) = next.refresh_directories() {
        return Ok(Verdict::Conflict(format!("{e:#}")));
    }
    if let Some(operation) = &inventory.operation {
        let links = crate::mount::move_lineage::complete(&next.events)?;
        let done: BTreeSet<(&str, &str)> = links
            .iter()
            .filter(|l| l.tag.operation == *operation)
            .map(|l| (l.departure, l.arrival))
            .collect();
        let want: BTreeSet<(&str, &str)> = inventory
            .files
            .iter()
            .map(|f| (f.departure.as_str(), f.arrival.as_str()))
            .collect();
        if done != want {
            return refuse(
                Refusal::Tampered,
                "the operation is not complete by the v4 rule",
            );
        }
    }
    if let Err(why) = satisfied(&next, &inventory) {
        return Ok(Verdict::Conflict(why));
    }
    // The single transition: one journal record (or checkpoint) holds all.
    next.save(root)
        .context("bundle save result is uncertain; reload the receiver before retrying")?;
    drop(next);
    let reloaded = Namespace::load_existing(root).context("reload after the bundle save")?;
    satisfied(&reloaded, &inventory)
        .map_err(|why| anyhow!("the reloaded receiver differs from the saved bundle: {why}"))?;
    Ok(Verdict::Applied(issue(
        inventory_id,
        &inventory,
        &reloaded,
    )?))
}
