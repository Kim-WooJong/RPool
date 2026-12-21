//! State of the Library's pool drive browser: the selected pool, the
//! background listing per pool, and a folder tree built from the flat,
//! read-only listing returned by `crate::pool::browse::browse`.

use super::explorer::ExplorerState;
use super::history::HistoryForm;
use crate::pool::browse::{PoolBrowse, Versions};
use crate::pool::browse_local::{MountedRead, MountedStamp};
use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{Receiver, TryRecvError};

/// Outcome of one background `pool::browse` listing; errors as display text.
pub(crate) type BrowseResult = Result<PoolBrowse, String>;

/// One file or folder of the drive tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DriveNode {
    /// Normalized drive path (`Docs/a.txt`, no leading `/`).
    pub(crate) path: String,
    /// Last path segment.
    pub(crate) name: String,
    /// Folder (explicit or implied by a file path).
    pub(crate) is_dir: bool,
    /// File size, or the total size of every file below a folder.
    pub(crate) size: u64,
    /// Files below a folder (recursively); 0 for files.
    pub(crate) files: usize,
    /// Child node ids, sorted folders first, then by name.
    pub(crate) children: Vec<usize>,
    /// Parent folder id (`None` at the top level).
    parent: Option<usize>,
    /// Lowercased path, for case-insensitive search.
    lower: String,
}

/// Folder tree of one pool's drive.
#[derive(Debug, Clone, Default)]
pub(crate) struct DriveTree {
    /// Listing mode from `PoolBrowse`: `v6`, or `none` when the pool has no drive yet.
    pub(crate) mode: String,
    /// Notes from the listing (conflict copies and similar).
    pub(crate) notes: Vec<String>,
    pub(crate) versions: Versions,
    /// Absent for cached, mounted, sample or generation-ambiguous listings.
    pub(crate) origin: Option<super::offline::Origin>,
    /// Every node; ids are indices into this vector.
    pub(crate) nodes: Vec<DriveNode>,
    /// Top-level node ids, sorted.
    pub(crate) roots: Vec<usize>,
    /// Number of files.
    pub(crate) files: usize,
    /// Number of folders.
    pub(crate) dirs: usize,
    /// Total bytes of all files.
    pub(crate) bytes: u64,
    /// Node id by normalized path, for jumping to a folder by its path.
    index: HashMap<String, usize>,
}

impl DriveTree {
    /// Builds the tree. Tolerates unsorted input, leading/trailing or
    /// doubled slashes and folders that are only implied by a file path.
    pub(crate) fn build(browse: PoolBrowse) -> Self {
        let mut tree = Self {
            mode: browse.mode,
            notes: browse.notes,
            versions: browse.versions,
            ..Default::default()
        };
        let mut index = HashMap::new();
        for entry in browse.entries {
            let path = normalize(&entry.path);
            if path.is_empty() {
                continue;
            }
            if entry.is_dir {
                tree.ensure_dir(&mut index, &path);
            } else if let Some(&existing) = index.get(&path) {
                // A duplicate: keep a folder a folder, otherwise take the size.
                let node: &mut DriveNode = &mut tree.nodes[existing];
                if !node.is_dir {
                    node.size = entry.size;
                }
            } else {
                let parent = parent_of(&path).map(|parent| tree.ensure_dir(&mut index, parent));
                tree.push(&mut index, path, false, entry.size, parent);
            }
        }
        tree.finish();
        tree.index = index;
        tree
    }

    /// The node at a normalized path ("" is the drive root, not a node).
    pub(crate) fn find(&self, path: &str) -> Option<usize> {
        self.index.get(path).copied()
    }

    /// The folder at `path`: `Some(None)` for the root, `Some(Some(id))` for
    /// a folder, `None` when the path is missing or names a file.
    pub(crate) fn folder(&self, path: &str) -> Option<Option<usize>> {
        if path.is_empty() {
            return Some(None);
        }
        self.find(path)
            .filter(|&id| self.nodes[id].is_dir)
            .map(Some)
    }

    /// Sorted entries of a folder (`None` is the root).
    pub(crate) fn children(&self, folder: Option<usize>) -> &[usize] {
        match folder {
            Some(id) => &self.nodes[id].children,
            None => &self.roots,
        }
    }

    /// Id of the folder at `path`, creating it and its parents when missing.
    fn ensure_dir(&mut self, index: &mut HashMap<String, usize>, path: &str) -> usize {
        if let Some(&existing) = index.get(path) {
            self.nodes[existing].is_dir = true;
            return existing;
        }
        let parent = parent_of(path).map(|parent| self.ensure_dir(index, parent));
        self.push(index, path.to_string(), true, 0, parent)
    }

    /// Append a node, index it and link it to its parent (or the roots).
    fn push(
        &mut self,
        index: &mut HashMap<String, usize>,
        path: String,
        is_dir: bool,
        size: u64,
        parent: Option<usize>,
    ) -> usize {
        let id = self.nodes.len();
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        self.nodes.push(DriveNode {
            lower: path.to_lowercase(),
            name,
            path: path.clone(),
            is_dir,
            size,
            files: 0,
            children: Vec::new(),
            parent,
        });
        index.insert(path, id);
        match parent {
            Some(parent) => self.nodes[parent].children.push(id),
            None => self.roots.push(id),
        }
        id
    }

    /// Count files/folders, roll file sizes up into their folders and sort children.
    fn finish(&mut self) {
        for id in 0..self.nodes.len() {
            if self.nodes[id].is_dir {
                self.dirs += 1;
                continue;
            }
            let size = self.nodes[id].size;
            self.files += 1;
            self.bytes = self.bytes.saturating_add(size);
            let mut parent = self.nodes[id].parent;
            while let Some(dir) = parent {
                let node = &mut self.nodes[dir];
                node.size = node.size.saturating_add(size);
                node.files += 1;
                parent = node.parent;
            }
        }
        let nodes = &self.nodes;
        let order = |left: &usize, right: &usize| {
            let (a, b) = (&nodes[*left], &nodes[*right]);
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        };
        let mut roots = std::mem::take(&mut self.roots);
        roots.sort_by(order);
        let mut children: Vec<Vec<usize>> = self
            .nodes
            .iter()
            .map(|node| {
                let mut children = node.children.clone();
                children.sort_by(order);
                children
            })
            .collect();
        self.roots = roots;
        for (node, sorted) in self.nodes.iter_mut().zip(children.iter_mut()) {
            node.children = std::mem::take(sorted);
        }
    }
}

impl DriveNode {
    /// The lowercased name, for case-insensitive search.
    pub(crate) fn lower_name(&self) -> &str {
        self.lower.rsplit('/').next().unwrap_or(&self.lower)
    }

    /// Path of the containing folder ("" for top-level entries).
    pub(crate) fn folder_path(&self) -> &str {
        parent_of(&self.path).unwrap_or("")
    }
}

/// `/a//./b/` -> `a/b`.
fn normalize(path: &str) -> String {
    path.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Parent path of `path` (`None` at the top level).
fn parent_of(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

#[derive(Debug, Clone)]
/// Listing state of one pool.
pub(crate) enum DriveLoad {
    /// Listing loaded and built into a tree.
    Ready(DriveTree),
    /// Listing failed; the error text is shown with a retry.
    Failed(String),
}

/// [`DriveForm::parts`].
pub(crate) struct DriveParts<'a> {
    /// Selected pool.
    pub(crate) pool: &'a str,
    /// Its listing, if any arrived yet.
    pub(crate) load: Option<&'a DriveLoad>,
    /// Explorer state (folder, sort, selection).
    pub(crate) explorer: &'a mut ExplorerState,
    /// Search text.
    pub(crate) query: &'a mut String,
    /// Trash/versions/rollback views.
    pub(crate) history: &'a mut HistoryForm,
}

/// Where the shown listing of a pool came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// The workspace of a drive mounted on this PC.
    Mounted,
    /// The pool's cloud metadata.
    Cloud,
    /// This PC's Library cache, saved at this Unix time (may be out of date).
    Cache(u64),
}

/// When a pool's listing arrived, from where, and whether the latest
/// refresh failed (the previous listing is then kept).
#[derive(Debug, Clone)]
struct Freshness {
    /// When the listing arrived.
    at: std::time::Instant,
    /// Where it came from.
    source: Source,
    /// Error of the latest failed refresh, if any.
    error: Option<String>,
    stamp: Option<MountedStamp>,
    local_busy: bool,
}

/// What the background listing thread reports.
enum Message {
    /// The cached listing, before the cloud is read.
    Cached(PoolBrowse, u64),
    /// Result of reading the cloud (or the mounted workspace).
    Done(BrowseResult, Option<super::offline::Origin>),
    Mounted(Result<MountedRead, String>),
}

#[derive(Debug, Default)]
/// Library › Drive files form state: the selected pool, its listings
/// (one background listing at a time) and the explorer/history views.
pub(crate) struct DriveForm {
    /// The pool being browsed; empty until one is picked (no "All pools").
    pub(crate) pool: String,
    /// Search text of the explorer.
    pub(crate) query: String,
    /// Current folder, history, sort, view and selection of the explorer.
    pub(crate) explorer: ExplorerState,
    pub(crate) matched: super::matched::Panel,
    pub(crate) organize: super::organize::Panel,
    pub(crate) workspace: super::workspace::Panel,
    pub(crate) opening: super::open_file::Panel,
    /// Trash, versions and rollback (per pool, in memory).
    pub(crate) history: HistoryForm,
    pub(crate) archive_drop: super::archive_drop::QueueDrop,
    pub(crate) drive_drop: super::drive_drop::DriveDrop,
    pub(crate) new_folder: super::drive_drop::NewFolder,
    pub(crate) explorer_move: super::explorer_move::ExplorerMove,
    pub(crate) explorer_delete: super::explorer_delete::ExplorerDelete,
    pub(crate) folder_checkpoints: super::folder_checkpoints::FolderCheckpoints,
    /// Ephemeral offline selection, separate from the sync and history state.
    pub(crate) offline: super::offline::Panel,
    /// Shared collection registrations of the selected pool.
    pub(crate) shared_collections: super::shared_collections::SharedCollections,
    /// Named aliases use their own overlay, never ordinary drive nodes.
    pub(crate) links: super::links::Panel,
    /// Latest listing per pool.
    results: BTreeMap<String, DriveLoad>,
    /// Listing runs off the UI thread: reading cloud metadata takes seconds.
    pending: BTreeMap<String, (bool, Receiver<Message>)>,
    /// Freshness of each pool's shown listing.
    loaded: BTreeMap<String, Freshness>,
    local_probe: Option<std::time::Instant>,
}

/// How often the listing of a pool mounted on this PC is re-read.
pub(crate) const MOUNTED_REFRESH: std::time::Duration = std::time::Duration::from_secs(3);
const CLOUD_REFRESH: std::time::Duration = std::time::Duration::from_secs(30);

impl DriveForm {
    /// Keeps the selection valid for the current pools: preselects the only
    /// pool, clears a removed one, and forgets listings of removed pools.
    pub(crate) fn sync_pools(&mut self, pools: &[String]) {
        self.results.retain(|pool, _| pools.contains(pool));
        self.loaded.retain(|pool, _| pools.contains(pool));
        self.pending.retain(|pool, _| pools.contains(pool));
        if !pools.contains(&self.pool) {
            let only = if pools.len() == 1 {
                pools[0].clone()
            } else {
                String::new()
            };
            self.select(only);
        }
        self.history.sync(pools, &self.pool);
    }

    /// Switch to `pool`, resetting search and explorer state when it changes.
    pub(crate) fn select(&mut self, pool: String) {
        if pool != self.pool {
            self.matched.leave();
            self.organize.leave();
            self.workspace.cancel_review();
            self.opening.leave();
            self.offline.leave();
            self.pool = pool;
            self.query.clear();
            self.explorer = ExplorerState::default();
            self.history.versions = None;
            self.history.rollback = None;
            self.history.dialog = None;
            #[cfg(windows)]
            self.history.windows_drag.clear();
            self.archive_drop.reset();
            self.drive_drop.cancel_review();
            self.new_folder.cancel();
            self.explorer_move.cancel();
            self.explorer_delete.cancel();
            self.folder_checkpoints.close();
            self.shared_collections.close();
            self.links.leave();
            self.local_probe = None;
        }
    }

    /// Listing of the selected pool, if one has arrived.
    pub(crate) fn current(&self) -> Option<&DriveLoad> {
        self.results.get(&self.pool)
    }

    pub(crate) fn mounted_stamp(&self) -> Option<MountedStamp> {
        let freshness = self.loaded.get(&self.pool)?;
        (freshness.error.is_none())
            .then(|| freshness.stamp.clone())
            .flatten()
    }

    /// Candidate for review, not proof of current worker state. An unchanged
    /// passive probe can preserve a draft but must finish before submission.
    pub(super) fn explorer_delete_listing(
        &self,
    ) -> Option<(&DriveTree, &MountedStamp, std::time::Instant)> {
        let DriveLoad::Ready(tree) = self.current()? else {
            return None;
        };
        let freshness = self.loaded.get(&self.pool)?;
        if tree.mode != "v6-explorer"
            || freshness.source != Source::Mounted
            || freshness.error.is_some()
            || freshness.local_busy
            || self.is_loading()
        {
            return None;
        }
        Some((tree, freshness.stamp.as_ref()?, freshness.at))
    }

    pub(super) fn explorer_delete_probe_pending(&self) -> bool {
        self.pending.contains_key(&self.pool)
    }

    /// The pool, its listing, the explorer, the search and the history
    /// views, borrowed apart.
    pub(crate) fn parts(&mut self) -> DriveParts<'_> {
        DriveParts {
            pool: &self.pool,
            load: self.results.get(&self.pool),
            explorer: &mut self.explorer,
            query: &mut self.query,
            history: &mut self.history,
        }
    }

    /// An explicit listing (not an automatic probe) of the shown pool is running.
    pub(crate) fn is_loading(&self) -> bool {
        self.pending
            .get(&self.pool)
            .is_some_and(|(explicit, _)| *explicit)
    }

    /// The selected pool has no listing yet and none is running.
    pub(crate) fn needs_load(&self) -> bool {
        !self.pool.is_empty() && !self.results.contains_key(&self.pool) && !self.is_loading()
    }

    /// The shown pool is due for a cheap, local-only mount probe.
    pub(crate) fn needs_refresh(&self) -> bool {
        !self.pending.contains_key(&self.pool)
            && self.current().is_some()
            && self
                .local_probe
                .is_none_or(|probe| probe.elapsed() >= MOUNTED_REFRESH)
    }

    pub(crate) fn refresh_mounted(&mut self) {
        if !self.needs_refresh() {
            return;
        }
        let previous = self.loaded.get(&self.pool).and_then(|f| f.stamp.clone());
        self.probe_local(previous, false);
    }

    /// A completed Explorer command supersedes any pre-command listing. Do
    /// not let the periodic debounce, a coarse mtime or an old reply hide a
    /// successful local save. Never issue another write or a remote refresh.
    pub(super) fn refresh_after_change(&mut self, ctx: &eframe::egui::Context) {
        if self.pool.is_empty() { return; }
        if let Some(old) = self.loaded.get_mut(&self.pool) { old.stamp = None; }
        self.probe_local(None, true);
        ctx.request_repaint_after(std::time::Duration::from_millis(20));
    }

    fn probe_local(&mut self, previous: Option<MountedStamp>, explicit: bool) {
        self.probe_local_for(self.pool.clone(), previous, explicit);
    }

    fn probe_local_for(&mut self, pool: String, previous: Option<MountedStamp>, explicit: bool) {
        let (tx, rx) = std::sync::mpsc::channel();
        if pool == self.pool {
            self.local_probe = Some(std::time::Instant::now());
        }
        let target = pool.clone();
        std::thread::spawn(move || {
            let result = crate::pool::browse_local::refresh_mounted(&target, previous.as_ref())
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(Message::Mounted(result));
        });
        self.pending.insert(pool, (explicit, rx));
    }

    /// An applied listing (including errors) changes the review key. Only
    /// actual cloud refreshes and failed/changed probes replace this timestamp.
    pub(crate) fn listing_token(&self) -> Option<std::time::Instant> {
        self.loaded.get(&self.pool).map(|f| f.at)
    }

    /// Preserve cloud listing refresh for a pool not listed from a mount.
    /// A local snapshot error never triggers an automatic cloud fallback.
    pub(crate) fn needs_cloud_refresh(&self) -> bool {
        !self.pending.contains_key(&self.pool)
            && matches!(self.current(), Some(DriveLoad::Ready(_)))
            && self
                .loaded
                .get(&self.pool)
                .is_some_and(|f| {
                    // The local review must not trigger periodic cloud reads or
                    // expire mid-consent every 30 s. The panel bounds its age.
                    f.source != Source::Mounted && !self.offline.reviewing()
                        && f.at.elapsed() >= CLOUD_REFRESH
                })
    }

    /// Explicit refresh or first load; the cache may be shown while it runs.
    pub(crate) fn start(&mut self, rclone: &str) {
        if self.pool.is_empty() || self.is_loading() {
            return;
        }
        if crate::drive_history::app_session::session_id(&self.pool).is_some() {
            // Read namespace, journal, writable bit and generation together.
            // An app worker failure cannot silently select a cloud listing.
            self.probe_local(None, true);
            return;
        }
        let cached_first = !self.results.contains_key(&self.pool);
        let (tx, rx) = std::sync::mpsc::channel();
        let (rclone, pool) = (rclone.to_string(), self.pool.clone());
        std::thread::spawn(move || {
            if cached_first {
                if let Some((browse, saved)) = crate::pool::browse::browse_cached(&pool) {
                    let _ = tx.send(Message::Cached(browse, saved));
                }
            }
            // A location edit must not change the expanded roots between the
            // actual listing and the observer. Failure preserves browsing only.
            let lease = crate::config_sync::location_use::acquire(false).ok();
            let mut origin = None;
            let result = crate::pool::browse::browse_observed(
                &rclone,
                &pool,
                |remotes, epoch, records| {
                    if lease.is_some() {
                        origin = super::offline::Origin::capture(
                            &pool, &rclone, remotes, epoch, records,
                        ).ok();
                    }
                },
            ).map_err(|error| format!("{error:#}"));
            let _ = tx.send(Message::Done(result, origin));
        });
        // Explicit work supersedes this pool’s harmless read-only probe.
        self.pending.insert(self.pool.clone(), (true, rx));
    }

    /// Poll only the selected pool. Other pools cannot block this one's work
    /// or change its display. Each pool still has at most one explicit read.
    pub(crate) fn poll(&mut self) -> bool {
        let pool = self.pool.clone();
        loop {
            let Some((explicit, rx)) = self.pending.get(&pool) else {
                return false;
            };
            let explicit = *explicit;
            match rx.try_recv() {
                Ok(Message::Cached(browse, saved)) => {
                    self.apply_cached(pool.clone(), browse, saved)
                }
                Ok(Message::Done(result, origin)) => {
                    self.pending.remove(&pool);
                    let matched = matches!(&result, Ok(b) if b.pool == pool && b.mode == "v6");
                    self.apply(pool.clone(), result);
                    if matched {
                        if let Some(DriveLoad::Ready(tree)) = self.results.get_mut(&pool) {
                            tree.origin = origin;
                            self.explorer.filter_selection(tree, &self.query);
                        }
                    }
                    return false;
                }
                Ok(Message::Mounted(result)) => {
                    self.pending.remove(&pool);
                    self.apply_mounted(pool, result);
                    return false;
                }
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => {
                    self.pending.remove(&pool);
                    let error =
                        crate::gui::i18n::tr("Listing stopped unexpectedly; refresh to try again.")
                            .to_owned();
                    if explicit {
                        self.apply(pool, Err(error));
                    } else {
                        self.apply_mounted(pool, Err(error));
                    }
                    return false;
                }
            }
        }
    }

    /// Shows a cached listing until the cloud listing arrives; never
    /// replaces a listing already shown.
    pub(crate) fn apply_cached(&mut self, pool: String, browse: PoolBrowse, saved_unix: u64) {
        if self.results.contains_key(&pool) {
            return;
        }
        self.loaded.insert(
            pool.clone(),
            Freshness {
                at: std::time::Instant::now(),
                source: Source::Cache(saved_unix),
                error: None,
                stamp: None,
                local_busy: false,
            },
        );
        self.results
            .insert(pool, DriveLoad::Ready(DriveTree::build(browse)));
    }

    /// A finished listing. A failed refresh keeps the listing shown (marked
    /// as not current) instead of replacing it with the error.
    pub(crate) fn apply(&mut self, pool: String, result: BrowseResult) {
        let now = std::time::Instant::now();
        self.local_probe = Some(now);
        match result {
            Ok(browse) => {
                if self.pool == pool {
                    if let Some(panel) = self
                        .history
                        .versions
                        .as_mut()
                        .filter(|panel| panel.pool == pool)
                    {
                        let path = panel.path.trim_start_matches('/');
                        let old = match self.results.get(&pool) {
                            Some(DriveLoad::Ready(tree)) => tree.versions.get(path),
                            _ => None,
                        };
                        let new = browse.versions.get(path);
                        if old.and_then(|v| v.visible.as_ref())
                            != new.and_then(|v| v.visible.as_ref())
                            || old.and_then(|v| v.conflict.as_ref())
                                != new.and_then(|v| v.conflict.as_ref())
                        {
                            panel.observe_change();
                        }
                    }
                }
                let source = if matches!(browse.mode.as_str(), "v6-mounted" | "v6-explorer") {
                    Source::Mounted
                } else {
                    Source::Cloud
                };
                self.loaded.insert(
                    pool.clone(),
                    Freshness {
                        at: now,
                        source,
                        error: None,
                        stamp: None,
                        local_busy: false,
                    },
                );
                let tree = DriveTree::build(browse);
                if self.pool == pool {
                    self.explorer.sync(&tree);
                }
                self.results.insert(pool, DriveLoad::Ready(tree));
            }
            Err(error) => {
                if matches!(self.results.get(&pool), Some(DriveLoad::Ready(_))) {
                    if let Some(freshness) = self.loaded.get_mut(&pool) {
                        freshness.at = now;
                        freshness.error = Some(error);
                        return;
                    }
                }
                self.loaded.insert(
                    pool.clone(),
                    Freshness {
                        at: now,
                        source: Source::Cloud,
                        error: Some(error.clone()),
                        stamp: None,
                    local_busy: false,
                    },
                );
                self.results.insert(pool, DriveLoad::Failed(error));
            }
        }
    }

    fn apply_mounted(&mut self, pool: String, result: Result<MountedRead, String>) {
        match result {
            Ok(MountedRead::Changed(browse, stamp)) => {
                self.apply(pool.clone(), Ok(browse));
                if let Some(f) = self.loaded.get_mut(&pool) {
                    f.stamp = Some(stamp);
                }
            }
            Ok(MountedRead::Unchanged) => {
                if let Some(f) = self.loaded.get_mut(&pool) {
                    f.error = None;
                    f.local_busy = false;
                }
            }
            Ok(MountedRead::Absent) => {
                if let Some(f) = self
                    .loaded
                    .get_mut(&pool)
                    .filter(|f| f.source == Source::Mounted)
                {
                    f.stamp = None;
                    f.error = Some(
                        crate::gui::i18n::tr("The local mount is no longer available.").into(),
                    );
                }
            }
            Ok(MountedRead::Ambiguous) => {
                if self.pool == pool {
                    self.suspend_ambiguous_mount_view();
                }
                self.loaded.remove(&pool);
                self.results.insert(pool, DriveLoad::Failed(crate::gui::i18n::tr(
                    "Multiple workspaces for this pool are mounted; unmount the others before browsing this view",
                ).into()));
            }
            Ok(MountedRead::Busy) => {
                if let Some(f) = self.loaded.get_mut(&pool) {
                    f.local_busy = true;
                }
            }
            Err(error) => {
                if self
                    .loaded
                    .get(&pool)
                    .is_some_and(|f| f.source == Source::Mounted)
                {
                    self.apply(pool, Err(error));
                }
            }
        }
    }

    pub(crate) fn poll_workspace(&mut self, mount: &mut crate::gui::screens::storage::mount::MountForm, settings: &mut crate::gui::settings::GuiSettings) {
        self.opening.poll();
        self.links.poll();
        let moved = self.organize.poll();
        let deleted = self.explorer_delete.poll();
        for pool in moved.into_iter().chain(deleted) {
            // Even an error can be ambiguous after dispatch. Supersede any
            // pre-command listing, without a cloud fallback or another write.
            if let Some(old) = self.loaded.get_mut(&pool) {
                old.stamp = None;
                self.probe_local_for(pool, None, true);
            }
        }
        if let Some(pool) = self.workspace.poll(mount, settings) {
            if pool == self.pool {
                self.suspend_ambiguous_mount_view();
            } else {
                self.pending.remove(&pool);
                self.loaded.remove(&pool);
                self.results.remove(&pool);
            }
        }
    }

    /// Drop only the old view and unsubmitted confirmations, not running jobs.
    pub(crate) fn suspend_ambiguous_mount_view(&mut self) {
        self.matched.leave();
        self.organize.leave();
        self.opening.leave();
        // An identical display path in a different workspace is not the
        // previously selected revision. Require a fresh user selection.
        self.explorer = ExplorerState::default();
        self.query.clear();
        self.pending.remove(&self.pool);
        self.loaded.remove(&self.pool);
        self.results.remove(&self.pool);
        self.history.dialog = None;
        self.history.rollback = None;
        self.history.versions = None;
        self.history.trash_open = false;
        self.new_folder.cancel();
        self.explorer_move.cancel();
        self.explorer_delete.cancel();
        self.drive_drop.cancel_review();
        self.archive_drop.reset();
        self.folder_checkpoints.close();
        self.shared_collections.suspend();
        self.links.leave();
        self.offline.leave();
    }

    pub(crate) fn history_actions_ready(&self) -> bool {
        !self.is_loading()
            && self
                .loaded
                .get(&self.pool)
                .is_some_and(|f| f.error.is_none() && !matches!(f.source, Source::Cache(_)))
    }

    /// The published revision the latest listing of the selected pool shows
    /// for the file at `path`: only when that listing is current (no failed
    /// refresh, not a saved cache) and the file has no conflict or local change.
    pub(crate) fn published_revision(&self, path: &str) -> Option<String> {
        if !self.history_actions_ready() {
            return None;
        }
        let Some(DriveLoad::Ready(tree)) = self.current() else {
            return None;
        };
        let id = tree.find(path)?;
        if tree.nodes[id].is_dir {
            return None;
        }
        let version = tree.versions.get(path)?;
        if version.conflict.is_some() || version.pending.is_some() {
            return None;
        }
        version.visible.as_ref().map(|visible| visible.id.clone())
    }

    /// Opens the folder of the file at `path` and selects only that file.
    /// Navigation only: nothing is opened or changed.
    pub(crate) fn reveal_file(&mut self, path: &str) -> bool {
        let Some(DriveLoad::Ready(tree)) = self.results.get(&self.pool) else {
            return false;
        };
        let Some(id) = tree.find(path).filter(|&id| !tree.nodes[id].is_dir) else {
            return false;
        };
        let folder = tree.nodes[id].folder_path().to_owned();
        // A fresh state drops any multi-selection; sort, view and history stay.
        let previous = std::mem::take(&mut self.explorer);
        self.explorer.nav = previous.nav;
        self.explorer.sort = previous.sort;
        self.explorer.view = previous.view;
        self.explorer.search_all = previous.search_all;
        self.explorer.nav.open(&folder);
        self.explorer.selected = Some(path.to_owned());
        self.explorer.reveal = true;
        self.query.clear();
        true
    }

    /// Age and origin of the last successful listing, not a sync guarantee.
    pub(crate) fn freshness(&self) -> Option<String> {
        use crate::gui::i18n::trf;
        if !matches!(self.current(), Some(DriveLoad::Ready(_))) {
            return None;
        }
        let freshness = self.loaded.get(&self.pool)?;
        let loading = self.is_loading();
        match (&freshness.error, freshness.source) {
            (Some(error), _) if !loading => Some(trf(
                "Refresh failed; showing the last listing: {error}",
                &[("error", error)],
            )),
            (_, Source::Cache(saved)) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(saved);
                let age = age_label(now.saturating_sub(saved));
                Some(if loading {
                    trf(
                        "Saved listing from {age} ago; refreshing…",
                        &[("age", &age)],
                    )
                } else {
                    trf("Saved listing from {age} ago", &[("age", &age)])
                })
            }
            (_, Source::Mounted) => Some(
                crate::gui::i18n::tr(
                    "Last applied on this PC; remote saves appear after synchronization.",
                )
                .into(),
            ),
            (_, Source::Cloud) => {
                let age = age_label(freshness.at.elapsed().as_secs());
                Some(trf("Updated {age} ago", &[("age", &age)]))
            }
        }
    }
}

/// "12 s", "5 min", "3 h", "2 d".
fn age_label(seconds: u64) -> String {
    use crate::gui::i18n::trf;
    match seconds {
        0..60 => trf("{n} s", &[("n", &seconds)]),
        60..3_600 => trf("{n} min", &[("n", &(seconds / 60))]),
        3_600..86_400 => trf("{n} h", &[("n", &(seconds / 3_600))]),
        _ => trf("{n} d", &[("n", &(seconds / 86_400))]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::browse::BrowseEntry;

    fn entry(path: &str, size: u64, is_dir: bool) -> BrowseEntry {
        BrowseEntry {
            path: path.into(),
            size,
            is_dir,
        }
    }

    fn sample() -> PoolBrowse {
        PoolBrowse {
            pool: "family".into(),
            mode: "v6".into(),
            entries: vec![
                entry("Photos", 0, true),
                entry("Photos/2024", 0, true),
                entry("Photos/2024/b.jpg", 20, false),
                entry("Photos/2024/A.jpg", 10, false),
                entry("Photos/cover.png", 5, false),
                entry("docs/notes/todo.txt", 7, false),
                entry("readme.md", 3, false),
            ],
            notes: vec!["conflict copy".into()],
            versions: Versions::new(),
        }
    }

    #[test]
    fn tree_nests_sorts_and_totals() {
        let tree = DriveTree::build(sample());
        assert_eq!(tree.mode, "v6");
        assert_eq!((tree.files, tree.dirs, tree.bytes), (5, 4, 45));
        let roots: Vec<_> = tree
            .children(None)
            .iter()
            .map(|&id| tree.nodes[id].name.as_str())
            .collect();
        assert_eq!(roots, ["docs", "Photos", "readme.md"]);
        let photos = tree.nodes.iter().find(|n| n.path == "Photos").unwrap();
        assert_eq!(
            (photos.size, photos.files, photos.children.len()),
            (35, 3, 2)
        );
        // The implied "docs/notes" folder exists and is a folder.
        let notes = tree.nodes.iter().find(|n| n.path == "docs/notes").unwrap();
        assert!(notes.is_dir);
        assert_eq!((notes.size, notes.files), (7, 1));
    }

    #[test]
    fn paths_resolve_to_folders_and_files() {
        let tree = DriveTree::build(sample());
        assert_eq!(tree.folder(""), Some(None));
        let photos = tree.folder("Photos").unwrap().unwrap();
        assert_eq!(tree.children(Some(photos)).len(), 2);
        assert_eq!(tree.folder("readme.md"), None, "a file is not a folder");
        assert_eq!(tree.folder("missing"), None);
        let file = tree.find("Photos/2024/A.jpg").unwrap();
        assert_eq!(tree.nodes[file].lower_name(), "a.jpg");
        assert_eq!(tree.nodes[file].folder_path(), "Photos/2024");
        assert_eq!(
            tree.nodes[tree.find("readme.md").unwrap()].folder_path(),
            ""
        );
    }

    #[test]
    fn odd_paths_and_duplicates_are_tolerated() {
        let tree = DriveTree::build(PoolBrowse {
            mode: "v6".into(),
            entries: vec![
                entry("/a//b.txt", 4, false),
                entry("a/", 0, true),
                entry("a/b.txt", 9, false),
                entry("", 0, true),
            ],
            ..Default::default()
        });
        assert_eq!((tree.files, tree.dirs, tree.bytes), (1, 1, 9));
        assert_eq!(tree.nodes[tree.roots[0]].path, "a");
    }

    #[test]
    fn preselects_the_only_pool_and_requires_a_pick_otherwise() {
        let mut form = DriveForm::default();
        form.sync_pools(&["family".to_string()]);
        assert_eq!(form.pool, "family");
        assert!(form.needs_load());

        let mut form = DriveForm::default();
        form.sync_pools(&["a".to_string(), "b".to_string()]);
        assert!(form.pool.is_empty());
        assert!(!form.needs_load());
        form.select("b".into());
        form.sync_pools(&["a".to_string(), "b".to_string()]);
        assert_eq!(form.pool, "b");
        form.sync_pools(&["a".to_string()]);
        assert_eq!(form.pool, "a");
        form.sync_pools(&[]);
        assert!(form.pool.is_empty());
    }

    #[test]
    fn results_are_cached_per_pool() {
        let mut form = DriveForm::default();
        form.sync_pools(&["a".to_string(), "b".to_string()]);
        form.select("a".into());
        form.apply("a".into(), Ok(sample()));
        form.apply("b".into(), Err("offline".into()));
        assert!(!form.needs_load());
        assert!(matches!(form.current(), Some(DriveLoad::Ready(tree)) if tree.files == 5));
        form.explorer.nav.open("Photos");
        form.query = "jpg".into();
        form.select("b".into());
        assert_eq!(form.explorer.nav.current(), "");
        assert!(form.query.is_empty());
        assert!(matches!(form.current(), Some(DriveLoad::Failed(e)) if e == "offline"));
        form.sync_pools(&["a".to_string()]);
        assert_eq!(form.pool, "a");
        form.select("b".into());
        assert!(form.current().is_none());
    }

    #[test]
    fn cached_listing_shows_first_and_a_failed_refresh_keeps_it() {
        let mut form = DriveForm::default();
        form.sync_pools(&["family".to_string()]);
        form.apply_cached("family".into(), sample(), 0);
        assert!(!form.needs_load());
        assert!(matches!(form.current(), Some(DriveLoad::Ready(tree)) if tree.files == 5));
        assert!(form.freshness().unwrap().contains("Saved listing"));
        // The cloud listing replaces it; a cached one never replaces a shown one.
        let mut newer = sample();
        newer.entries.truncate(3);
        form.apply("family".into(), Ok(newer.clone()));
        form.apply_cached("family".into(), sample(), 0);
        assert!(matches!(form.current(), Some(DriveLoad::Ready(tree)) if tree.files == 1));
        assert!(form.freshness().unwrap().starts_with("Updated"));
        assert!(!form.needs_refresh(), "fresh listings are not re-read");
        // A failed background refresh keeps the listing and says so.
        form.apply("family".into(), Err("offline".into()));
        assert!(matches!(form.current(), Some(DriveLoad::Ready(tree)) if tree.files == 1));
        assert!(form.freshness().unwrap().contains("offline"));
        // Only the local mount probe is automatically due.
        form.local_probe = Some(std::time::Instant::now() - MOUNTED_REFRESH);
        assert!(form.needs_refresh());
        let mut mounted = newer;
        mounted.mode = "v6-mounted".into();
        form.apply("family".into(), Ok(mounted));
        assert!(form
            .freshness()
            .unwrap()
            .contains("Last applied on this PC"));
        assert!(!form.needs_refresh());
        form.local_probe = Some(std::time::Instant::now() - MOUNTED_REFRESH);
        assert!(form.needs_refresh());
    }

    #[test]
    fn an_offline_pool_listing_does_not_block_another_pool() {
        let mut form = DriveForm::default();
        form.select("offline".into());
        let (_offline, rx) = std::sync::mpsc::channel();
        form.pending.insert("offline".into(), (true, rx));
        assert!(form.is_loading());
        form.select("mounted".into());
        assert!(form.needs_load());
        let (done, rx) = std::sync::mpsc::channel();
        form.pending.insert("mounted".into(), (true, rx));
        done.send(Message::Done(Ok(sample()), None)).unwrap();
        assert!(!form.poll());
        assert!(matches!(form.current(), Some(DriveLoad::Ready(_))));
        assert!(form.pending.contains_key("offline"));
        form.loaded.get_mut("mounted").unwrap().at -= CLOUD_REFRESH;
        assert!(form.needs_cloud_refresh());
        form.loaded.get_mut("mounted").unwrap().source = Source::Mounted;
        assert!(!form.needs_cloud_refresh());
    }

    #[test]
    fn same_size_remote_update_keeps_open_selected_revision_and_marks_history_old() {
        use crate::pool::browse::{FileVersion, ObservedRevision};
        let mut form = DriveForm::default();
        form.select("family".into());
        let mut listing = sample();
        let version = |id: &str| FileVersion {
            visible: Some(ObservedRevision {
                id: id.into(),
                worker: "peer".into(),
            }),
            ..Default::default()
        };
        listing.versions.insert("readme.md".into(), version("old"));
        form.apply("family".into(), Ok(listing.clone()));
        form.explorer.selected = Some("readme.md".into());
        form.history.open_versions("family", "/readme.md".into());
        form.history.versions.as_mut().unwrap().selected = Some("old".into());
        form.apply("family".into(), Ok(listing.clone()));
        assert!(!form.history.versions.as_ref().unwrap().outdated());
        listing.versions.insert("readme.md".into(), version("new"));
        form.apply("family".into(), Ok(listing));
        let panel = form.history.versions.as_ref().unwrap();
        assert!(panel.outdated());
        assert_eq!(panel.selected.as_deref(), Some("old"));
        assert_eq!(form.explorer.selected.as_deref(), Some("readme.md"));
        let Some(DriveLoad::Ready(tree)) = form.current() else {
            panic!("missing listing")
        };
        assert_eq!(
            tree.versions["readme.md"].visible.as_ref().unwrap().id,
            "new"
        );
    }

    #[test]
    fn ambiguous_workspaces_drop_stale_selection_and_query() {
        let mut form = DriveForm::default();
        form.pool = "example".into();
        form.query = "dup:yes".into();
        form.explorer.selected = Some("notes.txt".into());
        form.suspend_ambiguous_mount_view();
        assert!(form.explorer.single_selection().is_none());
        assert!(form.query.is_empty());
        assert!(form.published_revision("notes.txt").is_none());
    }

    #[test]
    fn age_labels() {
        assert_eq!(age_label(5), "5 s");
        assert_eq!(age_label(125), "2 min");
        assert_eq!(age_label(7_300), "2 h");
        assert_eq!(age_label(200_000), "2 d");
    }

    #[test]
    fn background_listing_arrives() {
        let mut form = DriveForm::default();
        form.sync_pools(&["family".to_string()]);
        form.start("rclone-that-is-not-called");
        assert!(form.is_loading());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while form.poll() {
            assert!(
                std::time::Instant::now() < deadline,
                "listing never finished"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!form.is_loading());
        assert!(form.current().is_some());
    }
}
