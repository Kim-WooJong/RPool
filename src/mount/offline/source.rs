//! A stopped, fully published workspace. Never use VirtualDrive::open,
//! adapter preflight, transition lock creation, cache cleanup or fallback.
use super::{hex, local, selected, Entry, Part, Snapshot};
use crate::drive_history::export_local::LocalRoot;
use crate::models::{PoolDefinition, Shard};
use crate::mount::{
    cache_recovery, folders,
    namespace::{FullProjection, Namespace},
    pool_sync,
    shared_model::Content,
    spool,
};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

/// Read-only peer receipt evidence over the same stopped-workspace gate.
#[path = "receipt.rs"]
pub(crate) mod receipt;

/// Fields used from the existing workspace's virtual.json.
#[derive(Deserialize)]
struct Binding {
    /// Require pool-sync v6.
    version: u32,
    /// Saved pool name.
    pool: String,
    /// Bound aliases, before root expansion.
    policy: PoolDefinition,
    /// Actual expanded replica roots as saved by mount.
    metadata_roots: Vec<String>,
    /// Optional migration epoch.
    epoch: Option<String>,
}

impl Binding {
    /// Derive the exact expanded pool roots from the binding itself. Do not
    /// open the current config or resolve aliases as a side effect of status.
    fn roots(&self) -> Result<BTreeSet<String>> {
        crate::pool::validate_pool(&self.policy)?;
        crate::pool::validate_pool_name(&self.pool)?;
        ensure!(
            self.version == 6 && !self.metadata_roots.is_empty(),
            "existing v6 workspace required"
        );
        let mut suffix = format!(".rpool-sync/events-v6/{}", pool_sync::scope(&self.pool)?);
        if let Some(epoch) = &self.epoch {
            ensure!(hex(epoch), "invalid metadata epoch");
            suffix.push_str(&format!("/epochs/{epoch}"));
        }
        let mut roots = BTreeSet::new();
        for raw in &self.metadata_roots {
            let root = raw
                .strip_suffix(&suffix)
                .context("wrong pool or epoch in binding")?;
            ensure!(root.ends_with([':', '/']), "invalid pool root");
            let root = root.trim_end_matches('/');
            let (name, base) = root.split_once(':').context("unnamed pool root")?;
            ensure!(
                !name.is_empty()
                    && !name.starts_with('-')
                    && name.trim() == name
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._ -".contains(&b)),
                "unsafe remote alias"
            );
            if !base.is_empty() {
                crate::mount::namespace::valid_path(base)?;
            }
            ensure!(
                self.policy
                    .remotes
                    .iter()
                    .any(|r| r.trim_end_matches('/') == root || r == &format!("{name}:")),
                "unbound metadata replica"
            );
            ensure!(roots.insert(root.to_owned()), "duplicate metadata replica");
        }
        ensure!(
            self.policy
                .remotes
                .iter()
                .all(|r| roots.iter().any(|root| r.trim_end_matches('/') == root
                    || (r.ends_with(':') && root.starts_with(r)))),
            "missing metadata replica"
        );
        Ok(roots)
    }
}

/// No object address is taken from an offline receipt. Only canonical drive
/// data objects below the binding (including incremental owner archives).
fn data_object(shard: &Shard, roots: &BTreeSet<String>) -> Result<()> {
    ensure!(
        hex(&shard.blake3) && roots.contains(&shard.remote),
        "invalid or out-of-pool shard"
    );
    let key = crate::utils::relative_remote_object(&shard.remote, &shard.object)?;
    crate::mount::namespace::valid_path(&key)?;
    let mut parts = key.split('/');
    let owner = parts.next().context("missing archive")?;
    let folder = parts.next().context("missing archive folder")?;
    let number = parts
        .next()
        .and_then(|s| s.strip_suffix(".bin"))
        .context("not a data object")?;
    ensure!(
        !owner.starts_with('.')
            && matches!(folder, "data" | "shards")
            && parts.next().is_none()
            && (8..=10).contains(&number.len())
            && number.bytes().all(|b| b.is_ascii_digit())
            && crate::utils::remote_join(&shard.remote, &key) == shard.object,
        "unsafe data object"
    );
    Ok(())
}

/// A checked part of one plaintext shard.
pub(super) struct Range {
    /// Validated data shard, never parity.
    pub shard: Shard,
    /// Byte offset relative to the shard start.
    pub start: u64,
    /// Number of selected bytes in this shard.
    pub len: u64,
}

/// Validated snapshot plus transient transfer inputs, never serialized.
pub(super) struct Source {
    /// The only metadata eligible for local publication.
    pub snapshot: Snapshot,
    /// Pinned clean-cache directory, read-only.
    pub cache: LocalRoot,
    /// One deterministic recipe per content identity.
    pub jobs: BTreeMap<Part, Vec<Range>>,
    /// Canonical pinned workspace.
    pub root: LocalRoot,
    /// Used only to authorize a live transfer.
    binding: Binding,
    /// Keep both shared locks through verification and publication.
    _locks: Vec<File>,
}

/// Require an existing ordinary file, never create it.
fn required(dir: &LocalRoot, name: &str) -> Result<File> {
    local::file(dir, name)?.with_context(|| format!("missing workspace file: {name}"))
}

/// Against the exclusive locks acquired by mount and transitions.
fn lock(dir: &LocalRoot, name: &str) -> Result<File> {
    let file = required(dir, name)?;
    file.try_lock_shared()
        .context("stop the mount and all workspace operations first")?;
    Ok(file)
}

/// Normal mount replay tolerates a torn final append. Offline publication
/// requires a complete matching journal, not a possibly older visible head.
fn strict_journal(mut checkpoint: File, journal: Option<File>) -> Result<()> {
    let Some(journal) = journal else {
        return Ok(());
    };
    let prefix = br#"{"format":2,"blake3":""#;
    let mut head = vec![0; prefix.len() + 64];
    checkpoint.read_exact(&mut head)?;
    let data = local::read(journal, 512 << 20)?;
    ensure!(
        head.starts_with(prefix)
            && data.len() >= 104
            && &data[..8] == b"RPNSJ001"
            && data[8..72] == head[prefix.len()..]
            && blake3::hash(&data[..72]).as_bytes() == &data[72..104],
        "stale or invalid namespace journal; recover the workspace first"
    );
    let mut at = 104;
    while at < data.len() {
        let rest = &data[at..];
        ensure!(rest.len() >= 36, "incomplete namespace journal");
        let len = u32::from_le_bytes(rest[..4].try_into()?) as usize;
        ensure!(
            len != 0 && len <= rest.len() - 36,
            "incomplete journal record"
        );
        let mut chain = blake3::Hasher::new();
        chain.update(&data[at - 32..at]);
        chain.update(&rest[..4 + len]);
        ensure!(
            chain.finalize().as_bytes() == &rest[4 + len..36 + len],
            "damaged namespace journal"
        );
        at += 36 + len;
    }
    Ok(())
}

/// Unresolved recovery state invalidates the whole plan.
fn empty_if_present(dir: &LocalRoot, leaf: &str) -> Result<()> {
    if local::metadata(&dir.path().join(leaf))?.is_some() {
        let child = local::child(dir, leaf)?;
        ensure!(
            fs::read_dir(child.path())?.next().is_none(),
            "unresolved workspace recovery data"
        );
    }
    Ok(())
}

/// The existing VFS/spool proof walks by name. Reject nested volumes,
/// placeholders and links before asking it to inspect any file contents.
fn check_tree(dir: &LocalRoot, depth: usize) -> Result<()> {
    ensure!(depth <= 128, "workspace recovery tree too deep");
    for e in fs::read_dir(dir.path())? {
        let e = e?;
        let leaf = e.file_name();
        let leaf = leaf.to_str().context("invalid recovery entry")?;
        if local::metadata(&e.path())?
            .context("workspace changed")?
            .is_dir()
        {
            check_tree(&local::child(dir, leaf)?, depth + 1)?;
        } else {
            required(dir, leaf)?;
        }
    }
    Ok(())
}

/// Locked, fully published and conflict-free workspace state. Shared by
/// offline pinning and peer receipt evidence; plans no payload.
struct Stopped {
    /// Canonical pinned workspace.
    root: LocalRoot,
    /// Saved v6 binding, validated against its own expanded roots.
    binding: Binding,
    /// Exact expanded pool roots of the binding.
    roots: BTreeSet<String>,
    /// Strictly journaled, fully published namespace.
    state: Namespace,
    /// Conflict-free projection of `state`.
    view: Arc<FullProjection>,
    /// Shared transition and mount locks; held for the caller's lifetime.
    locks: Vec<File>,
}

impl Stopped {
    /// Acquire both existing workspace locks without creating a missing file,
    /// then require a quiescent, fully published and conflict-free state.
    fn open(path: &Path) -> Result<Self> {
        let root = local::workspace(path)?;
        let parent = LocalRoot::open(root.path().parent().context("invalid workspace")?)?;
        let name = root
            .path()
            .file_name()
            .and_then(|s| s.to_str())
            .context("invalid workspace name")?;
        let locks = vec![
            lock(&parent, &format!(".{name}.pool-transition.lock"))?,
            lock(&root, "virtual.lock")?,
        ];
        ensure!(
            local::metadata(&parent.path().join(format!(".{name}.pool-transition.json")))?
                .is_none(),
            "workspace transition not settled"
        );
        let meta = local::child(&root, ".rpool")?;
        ensure!(
            local::metadata(&meta.path().join("mount-process.json"))?.is_none(),
            "uncertain mount process; recover normally before pinning"
        );
        empty_if_present(&meta, "pending-cancellations")?;
        empty_if_present(&root, "recovered-native-cache")?;
        let binding: Binding =
            serde_json::from_slice(&local::read(required(&root, "virtual.json")?, 4 << 20)?)?;
        let roots = binding.roots()?;
        strict_journal(
            required(&root, "namespace.json")?,
            local::file(&root, "namespace.journal")?,
        )?;
        let state = Namespace::load_existing(root.path())?;
        ensure!(
            state.version == 6
                && state.folders_version == 1
                && state.pending.is_empty()
                && state.move_outbox.is_empty()
                && state.published.len() == state.events.len()
                && state.folders_published.len() == state.folder_records.len(),
            "pending or unconfirmed changes; finish synchronization first"
        );
        let view = state.full_projection()?;
        ensure!(
            view.conflicts.is_empty(),
            "resolve workspace conflicts first"
        );
        check_tree(&local::child(&root, "spool")?, 0)?;
        spool::only_verified_published_images(&root.path().join("spool"), &state)?;
        if local::metadata(&root.path().join("vfs-cache"))?.is_some() {
            check_tree(&local::child(&root, "vfs-cache")?, 0)?;
            cache_recovery::ensure_vfs_cache_clean(&root.path().join("vfs-cache"))?;
        }
        Ok(Self {
            root,
            binding,
            roots,
            state,
            view,
            locks,
        })
    }
}

impl Source {
    /// Only an explicitly network-enabled operation with missing bytes may
    /// acquire the machine location fence or consult live account settings.
    pub fn network_lease(&self) -> Result<File> {
        let lease = crate::config_sync::location_use::acquire(false)?;
        let pools = crate::pool::load_pool_store()?;
        let policy = pools
            .pools
            .get(&self.binding.pool)
            .context("pool is not configured here")?;
        crate::pool::validate_pool(policy)?;
        let roots = crate::mount::virtual_drive::drive_metadata_roots(
            &self.binding.pool,
            &policy.remotes,
            self.binding.epoch.as_deref(),
        )?;
        ensure!(
            roots == self.binding.metadata_roots,
            "pool locations changed; check the original workspace first"
        );
        Ok(lease)
    }

    /// Acquire both existing workspace locks without creating a missing file.
    pub fn load(path: &Path, selection: &str) -> Result<Self> {
        let Stopped {
            root,
            binding,
            roots,
            state,
            view,
            locks,
        } = Stopped::open(path)?;
        let cache = local::child(&root, "clean-cache")?;
        let scope = blake3::hash(&serde_json::to_vec(&(
            &binding.pool,
            &binding.epoch,
            &roots,
        ))?)
        .to_hex()
        .to_string();
        let mut snapshot = Snapshot {
            format: 1,
            scope,
            selection: selection.to_owned(),
            files: BTreeMap::new(),
            folders: BTreeMap::new(),
        };
        let mut jobs = BTreeMap::new();
        for (path, resolved) in view.files.iter().filter(|(p, _)| selected(selection, p)) {
            let event = state
                .events
                .get(&resolved.event_id)
                .context("missing event")?;
            ensure!(
                event.path == *path && event.id()? == resolved.event_id,
                "ambiguous alias or unverified event"
            );
            let content = event.content.as_ref().context("not a committed file")?;
            let parts = plan(content, &roots, &mut jobs)?;
            snapshot.files.insert(
                path.clone(),
                Entry {
                    revision: resolved.event_id.clone(),
                    size: content.size,
                    hash: content.hash.clone(),
                    parts,
                },
            );
        }
        let visible =
            folders::projected(&state.folder_records, &view.files.keys().cloned().collect());
        let mut referenced = BTreeSet::new();
        for record in state.folder_records.values() {
            for id in &record.parents {
                ensure!(
                    state
                        .folder_records
                        .get(id)
                        .is_some_and(|p| p.path == record.path),
                    "unconfirmed folder ancestry"
                );
                referenced.insert(id);
            }
        }
        let mut heads = BTreeSet::new();
        for (id, record) in state
            .folder_records
            .iter()
            .filter(|(id, _)| !referenced.contains(*id))
        {
            ensure!(heads.insert(&record.path), "concurrent folder revisions");
            if record.present && selected(selection, &record.path) {
                ensure!(visible.contains(&record.path), "ambiguous folder");
                snapshot.folders.insert(record.path.clone(), id.clone());
            }
        }
        ensure!(
            selection == "/" || !snapshot.files.is_empty() || !snapshot.folders.is_empty(),
            "no matching published file or folder"
        );
        snapshot.validate()?;
        root.check_path()?;
        Ok(Self {
            snapshot,
            cache,
            jobs,
            root,
            binding,
            _locks: locks,
        })
    }
}

/// Turn contiguous manifest extents into content-addressed restart units.
fn plan(
    content: &Content,
    roots: &BTreeSet<String>,
    jobs: &mut BTreeMap<Part, Vec<Range>>,
) -> Result<Vec<Part>> {
    let mut parts = Vec::new();
    let start = content.offset();
    let end = start
        .checked_add(content.size)
        .context("invalid archive slice")?;
    let mut packed = Vec::new();
    let mut cursor = start;
    for shard in crate::manifest::data_shards(&content.manifest) {
        let left = start.max(shard.offset);
        let right = end.min(
            shard
                .offset
                .checked_add(shard.size)
                .context("invalid shard extent")?,
        );
        if right <= left {
            continue;
        }
        ensure!(left == cursor, "non-contiguous archive");
        cursor = right;
        data_object(shard, roots)?;
        let range = Range {
            shard: shard.clone(),
            start: left - shard.offset,
            len: right - left,
        };
        if content.pack.is_some() {
            packed.push(range);
        } else {
            ensure!(
                range.start == 0 && range.len == shard.size,
                "partial standalone shard"
            );
            let part = Part {
                hash: shard.blake3.clone(),
                size: shard.size,
            };
            jobs.entry(part.clone()).or_insert_with(|| vec![range]);
            parts.push(part);
        }
    }
    ensure!(cursor == end, "incomplete archive coverage");
    if !packed.is_empty() {
        // Persist only the member, not adjacent unselected pack contents.
        let part = Part {
            hash: content.hash.clone(),
            size: content.size,
        };
        jobs.entry(part.clone()).or_insert(packed);
        parts.push(part);
    }
    Ok(parts)
}
