//! A receipt is about a namespace AND exact revisions, never a rendered path.
use super::super::drive_state::DriveTree;
use crate::mount::{folders::Records, namespace::valid_path};
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Same tuple as offline::source::Source::load. Only called on a worker.
fn scope(pool: &str, remotes: &[String], epoch: Option<&str>) -> Result<String> {
    ensure!(!remotes.is_empty() && epoch.is_none_or(digest), "unknown generation");
    let mut roots = BTreeSet::new();
    for root in crate::remote_root::apply_remote_roots(remotes.to_vec())? {
        let root = root.trim_end_matches('/');
        ensure!(root.contains(':'), "invalid replica");
        roots.insert(root.to_owned());
    }
    Ok(blake3::hash(&serde_json::to_vec(&(pool, epoch, roots))?).to_hex().to_string())
}

/// Only produced by the successful, generation-resolved live cloud listing.
/// A cache, a mount and an unresolved migration cannot supply this token.
#[derive(Debug, Clone)]
pub(crate) struct Origin {
    pub(super) pool: String,
    pub(super) scope: String,
    epoch: Option<String>,
    pub(super) rclone: String,
    heads: BTreeMap<String, String>,
}

impl Origin {
    pub(crate) fn capture(
        pool: &str, rclone: &str, remotes: &[String], epoch: Option<&str>, records: &Records,
    ) -> Result<Self> {
        let mut parents = BTreeSet::new();
        for (id, record) in records {
            ensure!(digest(id) && record.id()? == *id, "invalid folder revision");
            for parent in &record.parents {
                ensure!(records.get(parent).is_some_and(|p| p.path == record.path), "unknown parent");
                parents.insert(parent.as_str());
            }
        }
        let mut seen = BTreeSet::new();
        let mut heads = BTreeMap::new();
        for (id, record) in records {
            if !parents.contains(id.as_str()) {
                ensure!(seen.insert(&record.path), "ambiguous folder heads");
                if record.present {
                    heads.insert(record.path.clone(), id.clone());
                }
            }
        }
        Ok(Self {
            pool: pool.into(), scope: scope(pool, remotes, epoch)?, epoch: epoch.map(str::to_owned),
            rclone: rclone.into(), heads,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State { Unknown, Pending, Conflict, Published }

#[derive(Debug)]
pub(super) struct Selection {
    pub path: String,
    pub directory: bool,
    pub state: State,
    pub proof: Option<Proof>,
}

#[derive(Debug)]
pub(super) struct Proof {
    pub pool: String,
    pub scope: String,
    pub rclone: String,
    epoch: Option<String>,
    pub files: BTreeMap<String, (String, u64)>,
    pub folders: BTreeMap<String, String>,
}

impl Proof {
    /// Recheck local settings and external reservations before each source operation.
    /// The offline CLI additionally locks the exact workspace and enforces the ID.
    pub fn guard(&self) -> Result<()> {
        use crate::monitor::{model::MountEntry, registry};
        use std::io::Read;
        let profiles = crate::pool::load_pool_store()?;
        let policy = profiles.pools.get(&self.pool).context("pool removed")?;
        crate::pool::validate_pool(policy)?;
        ensure!(scope(&self.pool, &policy.remotes, self.epoch.as_deref())? == self.scope, "source changed");
        let dir = registry::registry_dir()?;
        // The general dashboard list deliberately skips unreadable files; a
        // write review must not turn an unreadable reservation into absence.
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if !path.extension().is_some_and(|s| s == "json") { continue; }
            ensure!(entry.file_type()?.is_file(), "unknown session record");
            let mut raw = Vec::new();
            std::fs::File::open(path)?.take(65537).read_to_end(&mut raw)?;
            ensure!(raw.len() <= 65536, "unknown session record");
            let mount: MountEntry = serde_json::from_slice(&raw)?;
            if mount.pool == self.pool {
                ensure!(registry::presence(&mount) == registry::Presence::Exited, "active or uncertain workspace");
            }
        }
        Ok(())
    }
}

fn descendants<'a, V>(map: &'a BTreeMap<String, V>, root: &str) -> impl Iterator<Item = (&'a String, &'a V)> {
    let prefix = format!("{root}/");
    map.range(prefix.clone()..).take_while(move |(p, _)| p.starts_with(&prefix))
}

impl Selection {
    /// Built once per selection/listing, not on every repaint. Walk the entire
    /// subtree even for a filtered view, including changes to hidden/deleted files.
    pub fn inspect(tree: &DriveTree, path: &str, current: bool) -> Option<Self> {
        let root = tree.find(path)?;
        let directory = tree.nodes[root].is_dir;
        let mut result = Self { path: path.into(), directory, state: State::Unknown, proof: None };
        if !current || valid_path(path).is_err() || path.is_empty() || path == "/" {
            return Some(result);
        }
        let mut pending = false;
        let mut unknown = false;
        for (_, v) in tree.versions.get_key_value(path).into_iter().chain(
            descendants(&tree.versions, path).take_while(|_| directory),
        ) {
            if v.conflict.is_some() {
                result.state = State::Conflict;
                return Some(result);
            }
            pending |= v.pending.is_some();
            unknown |= !v.visible.as_ref().is_some_and(|rev| digest(&rev.id));
        }
        if pending {
            result.state = State::Pending;
            return Some(result);
        }
        if unknown { return Some(result); }
        let mut files = BTreeMap::new();
        let mut visit = vec![root];
        while let Some(index) = visit.pop() {
            let node = &tree.nodes[index];
            if node.is_dir {
                visit.extend(node.children.iter().copied());
                if node.children.is_empty() && !tree.origin.as_ref().is_some_and(|o| o.heads.contains_key(&node.path)) {
                    return Some(result);
                }
            } else {
                let Some(v) = tree.versions.get(&node.path) else { return Some(result) };
                let Some(rev) = v.visible.as_ref().filter(|r| digest(&r.id)) else { return Some(result) };
                if v.published_content(node.size).is_none() { return Some(result); }
                files.insert(node.path.clone(), (rev.id.clone(), node.size));
            }
        }
        if !directory { result.state = State::Published; }
        let Some(origin) = tree.origin.as_ref().filter(|_| tree.mode == "v6") else { return Some(result) };
        let mut folders = BTreeMap::new();
        for (folder, head) in origin.heads.get_key_value(path).into_iter().chain(descendants(&origin.heads, path)) {
            if !directory || !tree.find(folder).is_some_and(|id| tree.nodes[id].is_dir) {
                return Some(result);
            }
            folders.insert(folder.clone(), head.clone());
        }
        result.state = State::Published;
        result.proof = Some(Proof {
            pool: origin.pool.clone(), scope: origin.scope.clone(), epoch: origin.epoch.clone(),
            rclone: origin.rclone.clone(), files, folders,
        });
        Some(result)
    }
}
