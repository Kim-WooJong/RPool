//! The immutable bundle description. Its id is the BLAKE3 of its canonical
//! JSON; it binds one pool scope, one sender device and the named receivers
//! to every file member, folder member and dependency of one move.
use super::{
    below, digest, hex64, within, Kind, Object, MAX_DEPENDENCIES, MAX_FILES, MAX_FOLDERS,
    MAX_RECEIVERS,
};
use crate::mount::metadata_limits::RECORD_BYTES_MAX;
use crate::mount::namespace::{valid_path, Namespace};
use crate::prelude::*;

pub(super) const KIND: &str = "rpool-move-bundle-lab-inventory";

/// One moved file: its pre-move revision and the v4 departure/arrival pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileMember {
    pub(super) from: String,
    pub(super) to: String,
    /// The pre-move revision (`MoveTag.source`): a dependency, not a member.
    pub(super) source: String,
    pub(super) departure: String,
    pub(super) arrival: String,
}

/// One v1 folder record written by the move: a tombstone under the source
/// (`present == false`), an add under the destination, or an emptied parent
/// of the source kept explicitly (`preserve_parent_directories`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FolderMember {
    pub(super) id: String,
    pub(super) path: String,
    pub(super) present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Inventory {
    pub(super) kind: String,
    pub(super) version: u32,
    /// `pool_sync::scope` of the one pool this move belongs to.
    pub(super) scope: String,
    pub(super) sender_device: String,
    pub(super) sender_worker: String,
    /// Sorted named receiving devices: the only ones that may apply it or
    /// acknowledge it.
    pub(super) receivers: Vec<String>,
    pub(super) from: String,
    pub(super) to: String,
    /// The v4 `MoveTag.operation`; absent only for a folders-only move.
    pub(super) operation: Option<String>,
    /// Sorted by `from`.
    pub(super) files: Vec<FileMember>,
    /// Sorted by `id`.
    pub(super) folders: Vec<FolderMember>,
    /// Events a receiver must already hold: sources and destination heads.
    pub(super) requires_events: Vec<String>,
    /// Folder records a receiver must already hold: non-member parents.
    pub(super) requires_folders: Vec<String>,
}

fn sorted_unique<'a>(values: impl IntoIterator<Item = &'a str>) -> bool {
    let mut last: Option<&str> = None;
    for value in values {
        if last.is_some_and(|previous| previous >= value) {
            return false;
        }
        last = Some(value);
    }
    true
}

impl Inventory {
    pub(super) fn id(&self) -> Result<String> {
        digest(self)
    }

    /// Canonical bytes and id of a structurally valid inventory.
    pub(super) fn encode(&self) -> Result<(String, Vec<u8>)> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)?;
        anyhow::ensure!(
            bytes.len() <= RECORD_BYTES_MAX,
            "inventory exceeds the metadata record bound"
        );
        Ok((blake3::hash(&bytes).to_hex().to_string(), bytes))
    }

    /// Destination of `path`; `None` outside the moved tree.
    pub(super) fn target(&self, path: &str) -> Option<String> {
        within(path, &self.from).then(|| format!("{}{}", self.to, &path[self.from.len()..]))
    }

    /// What a receiver must durably show afterwards; carried in receipts.
    pub(super) fn expectation(&self, id: &str) -> Result<String> {
        let files: Vec<_> = self
            .files
            .iter()
            .map(|f| (f.from.as_str(), f.to.as_str(), f.arrival.as_str()))
            .collect();
        let folders: Vec<_> = self
            .folders
            .iter()
            .map(|f| (f.path.as_str(), f.present))
            .collect();
        digest(&(
            "rpool-move-bundle-lab-expectation-v1",
            id,
            self.scope.as_str(),
            files,
            folders,
        ))
    }

    /// Structure only. Membership, signatures of authorship (device/worker)
    /// and dependencies need the delivered objects and the receiver's state.
    pub(super) fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.kind == KIND && self.version == 1,
            "unsupported lab inventory"
        );
        anyhow::ensure!(
            hex64(&self.scope) && hex64(&self.sender_device),
            "invalid inventory scope or sender binding"
        );
        anyhow::ensure!(!self.sender_worker.contains('/'), "invalid sender worker");
        valid_path(&self.sender_worker)?;
        anyhow::ensure!(
            (1..=MAX_RECEIVERS).contains(&self.receivers.len())
                && self
                    .receivers
                    .iter()
                    .all(|r| hex64(r) && *r != self.sender_device)
                && sorted_unique(self.receivers.iter().map(String::as_str)),
            "invalid named receivers"
        );
        valid_path(&self.from)?;
        valid_path(&self.to)?;
        let (from, to) = (self.from.to_lowercase(), self.to.to_lowercase());
        anyhow::ensure!(
            self.from != self.to && !below(&from, &to) && !below(&to, &from),
            "move paths must differ and cannot contain each other"
        );
        anyhow::ensure!(
            self.files.len() <= MAX_FILES
                && self.folders.len() <= MAX_FOLDERS
                && !(self.files.is_empty() && self.folders.is_empty()),
            "inventory size outside the lab bounds"
        );
        match &self.operation {
            Some(operation) => anyhow::ensure!(
                hex64(operation) && !self.files.is_empty(),
                "invalid move operation"
            ),
            None => anyhow::ensure!(self.files.is_empty(), "file members need an operation"),
        }
        anyhow::ensure!(
            sorted_unique(self.files.iter().map(|f| f.from.as_str())),
            "file members unsorted or repeated"
        );
        let mut members = BTreeSet::new();
        let mut sources = BTreeSet::new();
        for file in &self.files {
            valid_path(&file.from)?;
            valid_path(&file.to)?;
            anyhow::ensure!(
                self.target(&file.from).as_deref() == Some(file.to.as_str()),
                "file member outside the moved tree"
            );
            anyhow::ensure!(
                hex64(&file.source) && sources.insert(file.source.as_str()),
                "invalid or repeated file source"
            );
            for id in [&file.departure, &file.arrival] {
                anyhow::ensure!(
                    hex64(id) && members.insert(id.as_str()),
                    "invalid or repeated file member id"
                );
            }
        }
        anyhow::ensure!(
            sorted_unique(self.folders.iter().map(|f| f.id.as_str())),
            "folder members unsorted or repeated"
        );
        for folder in &self.folders {
            anyhow::ensure!(
                hex64(&folder.id) && members.insert(folder.id.as_str()),
                "invalid or repeated folder member id"
            );
            valid_path(&folder.path)?;
            let role = if folder.present {
                within(&folder.path, &self.to) || below(&self.from, &folder.path)
            } else {
                // `relocate_folders` removes every spelling of the source.
                within(&folder.path.to_lowercase(), &from)
            };
            anyhow::ensure!(role, "folder member outside the moved tree");
        }
        anyhow::ensure!(
            self.requires_events.len() <= MAX_DEPENDENCIES
                && self.requires_folders.len() <= MAX_DEPENDENCIES,
            "too many dependencies"
        );
        for list in [&self.requires_events, &self.requires_folders] {
            anyhow::ensure!(
                sorted_unique(list.iter().map(String::as_str))
                    && list
                        .iter()
                        .all(|id| hex64(id) && !members.contains(id.as_str())),
                "invalid dependency list"
            );
        }
        Ok(())
    }

    /// Sender side: describes exactly the difference between two durable
    /// loads (`Namespace::load_existing`) of the sender's own workspace
    /// around one grouped move. Refuses untagged (legacy v1) moves, mixed
    /// operations and anything it cannot classify; never guesses.
    pub(super) fn from_saved(
        before: &Namespace,
        after: &Namespace,
        pool: &str,
        from: &str,
        to: &str,
        receivers: &[String],
    ) -> Result<Self> {
        anyhow::ensure!(
            before.version == 6 && after.version == 6 && before.device == after.device,
            "the lab needs two v6 loads of the same sender workspace"
        );
        let mut operation: Option<&str> = None;
        let mut worker: Option<&str> = None;
        let mut halves: BTreeMap<&str, (Option<&str>, Option<&str>)> = BTreeMap::new();
        for (id, event) in after
            .events
            .iter()
            .filter(|(id, _)| !before.events.contains_key(*id))
        {
            let tag = event.moved.as_ref().context(
                "legacy untagged move event: v4 move lineage was not enabled for this pool; nothing bundled",
            )?;
            anyhow::ensure!(
                *operation.get_or_insert(tag.operation.as_str()) == tag.operation.as_str(),
                "more than one move operation since the previous save"
            );
            anyhow::ensure!(
                event.device == after.device
                    && *worker.get_or_insert(event.worker.as_str()) == event.worker.as_str(),
                "foreign or mixed writer in the local move"
            );
            let slot = halves.entry(tag.source.as_str()).or_default();
            let side = if event.content.is_some() {
                &mut slot.1
            } else {
                &mut slot.0
            };
            anyhow::ensure!(side.replace(id.as_str()).is_none(), "duplicate move half");
        }
        let links = crate::mount::move_lineage::complete(&after.events)?;
        let complete_pairs: BTreeSet<_> = links.iter().map(|l| (l.departure, l.arrival)).collect();
        let mut files = Vec::new();
        let mut requires_events = BTreeSet::new();
        for (&source, &(departure, arrival)) in &halves {
            let (Some(departure), Some(arrival)) = (departure, arrival) else {
                bail!("incomplete move pair in the saved state");
            };
            anyhow::ensure!(
                complete_pairs.contains(&(departure, arrival)),
                "the saved move group is not complete by the v4 rule"
            );
            let event = &after.events[arrival];
            let tag = event.moved.as_ref().context("untagged arrival")?;
            requires_events.insert(source.to_owned());
            requires_events.extend(event.parents.iter().cloned());
            files.push(FileMember {
                from: tag.from.clone(),
                to: tag.to.clone(),
                source: source.to_owned(),
                departure: departure.to_owned(),
                arrival: arrival.to_owned(),
            });
        }
        files.sort_by(|a, b| a.from.cmp(&b.from));
        if let Some(operation) = operation {
            anyhow::ensure!(
                links
                    .iter()
                    .filter(|l| l.tag.operation == operation)
                    .all(|l| l.tag.members as usize == files.len())
                    && links
                        .iter()
                        .filter(|l| l.tag.operation == operation)
                        .count()
                        == files.len(),
                "the saved group size differs from its members"
            );
        }
        let mut folders = Vec::new();
        let mut requires_folders = BTreeSet::new();
        for (id, record) in after
            .folder_records
            .iter()
            .filter(|(id, _)| !before.folder_records.contains_key(*id))
        {
            anyhow::ensure!(
                record.device == after.device,
                "foreign folder record in the local move"
            );
            requires_folders.extend(record.parents.iter().cloned());
            folders.push(FolderMember {
                id: id.clone(),
                path: record.path.clone(),
                present: record.present,
            });
        }
        anyhow::ensure!(
            !files.is_empty() || !folders.is_empty(),
            "no saved move: nothing to bundle"
        );
        let folder_members: BTreeSet<&str> = folders.iter().map(|f| f.id.as_str()).collect();
        requires_folders.retain(|id: &String| !folder_members.contains(id.as_str()));
        anyhow::ensure!(
            requires_events
                .iter()
                .all(|id| before.events.contains_key(id))
                && requires_folders
                    .iter()
                    .all(|id| before.folder_records.contains_key(id)),
            "the move depends on records the sender did not hold before it"
        );
        let mut receivers = receivers.to_vec();
        receivers.sort();
        receivers.dedup();
        let inventory = Self {
            kind: KIND.into(),
            version: 1,
            scope: crate::mount::pool_sync::scope(pool)?,
            sender_device: after.device.clone(),
            sender_worker: worker.unwrap_or(after.worker.as_str()).to_owned(),
            receivers,
            from: from.into(),
            to: to.into(),
            operation: operation.map(str::to_owned),
            files,
            folders,
            requires_events: requires_events.into_iter().collect(),
            requires_folders: requires_folders.into_iter().collect(),
        };
        inventory.validate()?;
        Ok(inventory)
    }

    /// The objects a sender would make available: the inventory and the
    /// exact member bytes from its own durable state. A value only; it is
    /// not written anywhere.
    pub(super) fn delivery(&self, after: &Namespace) -> Result<Vec<Object>> {
        let (id, bytes) = self.encode()?;
        let mut out = vec![Object {
            kind: Kind::Inventory,
            id,
            bytes,
        }];
        for file in &self.files {
            for id in [&file.departure, &file.arrival] {
                let event = after.events.get(id).context("member event missing")?;
                out.push(Object {
                    kind: Kind::Event,
                    id: id.clone(),
                    bytes: serde_json::to_vec(event)?,
                });
            }
        }
        for folder in &self.folders {
            let record = after
                .folder_records
                .get(&folder.id)
                .context("member folder record missing")?;
            out.push(Object {
                kind: Kind::Folder,
                id: folder.id.clone(),
                bytes: serde_json::to_vec(record)?,
            });
        }
        Ok(out)
    }
}
