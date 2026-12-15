//! Reuse of unchanged stripe groups from a past version other than the edit
//! parent, and the read-only analysis behind it (`rpool reuse-scan`).
//!
//! `incremental` composes a new manifest from the unchanged stripe groups of
//! a base manifest plus freshly uploaded changed groups. The base used to be
//! only the edit parent (`Namespace::upload_base`). [`plan`] may pick an
//! older version of the same file instead, but only when it reuses strictly
//! more bytes than the parent and every safety condition below holds;
//! anything it cannot prove falls back to the unchanged parent route or to
//! the independent full upload.
//!
//! - Provenance (as for the parent): the version was uploaded by this
//!   workspace (exact commit receipt and manifest fingerprint), is published
//!   to this drive generation, is not a pack member, and its v2 manifest has
//!   exactly the layout a fresh upload of the new bytes gets.
//! - Garbage collection: drive cleanup deletes an archive folder only after a
//!   journal `Mark`, a grace period (at least [`PROTOCOL_MIN_GRACE`]) and a
//!   fresh re-check of every reference, including drive uploads no event
//!   names yet (`cleanup::live::unnamed_uploads`). A base whose folders carry
//!   no `Mark`/`Deleting`/`Deleted` when the journal is read (T0) cannot lose
//!   objects before T0 + grace. The composed manifest is replicated only
//!   before T0 + grace - [`SKEW_MARGIN`] ([`Fence::check`]) and every object
//!   it names is verified again afterwards (`incremental::upload_guarded`).
//! - Resumability: the chosen base is recorded durably ([`ROUTE_FILE`])
//!   before the first incremental write, so a retry never switches bases. A
//!   recorded base that became unusable before any manifest replication was
//!   attempted is abandoned for the full upload; after an attempt the intent
//!   stays pending (fail-closed, local data kept).
//!
//! Nothing here deletes, re-keys or rewrites remote data, and no remote
//! format changes: the composed manifest is the same v2 manifest the parent
//! route already publishes.
use super::incremental;
use super::namespace::{Intent, Namespace};
use super::shared_model::Content;
use crate::drive_history::cleanup::records::{self, Record};
use crate::drive_history::marks::MarkStore;
use crate::prelude::*;
use std::collections::VecDeque;

/// Durable base choice in the intent's spool directory.
pub(crate) const ROUTE_FILE: &str = "reuse-route.json";
/// The full-upload route receipt `VirtualDrive::upload_intent` honours.
const FULL_ROUTE_FILE: &str = "full-upload.json";
/// Shortest grace period any PC can configure for drive cleanup marks
/// (`retention::update_cleanup` enforces at least one day).
pub(crate) const PROTOCOL_MIN_GRACE: u64 = crate::drive_history::retention::DAY;
/// Allowance for clock differences between PCs and listing lag.
pub(crate) const SKEW_MARGIN: u64 = 6 * 60 * 60;
/// Past versions examined per upload.
pub(crate) const MAX_VERSIONS: usize = 32;
/// Events visited per ancestry walk.
const MAX_VISITS: usize = 512;
/// Format of [`ROUTE_FILE`].
const ROUTE_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Which base an incremental staging directory was planned against.
enum Kind {
    /// `Namespace::upload_base` (the behaviour without this module).
    Parent,
    /// An older version of the same file.
    Past,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Contents of [`ROUTE_FILE`].
struct RouteRecord {
    /// Always [`ROUTE_VERSION`].
    version: u32,
    /// Intent the route belongs to.
    intent: String,
    /// Archive id of the composed manifest.
    archive_id: String,
    /// Chosen base kind.
    kind: Kind,
    /// `Past`: event id of the base version.
    event: Option<String>,
    /// `Past`: manifest fingerprint of the base version.
    manifest: Option<String>,
}

#[derive(Serialize, Deserialize)]
/// Checkpoint wrapper carrying a fingerprint of its value.
struct Checked<T> {
    /// BLAKE3 of `value`'s JSON.
    hash: String,
    /// Stored value.
    value: T,
}

/// BLAKE3 hex of the value's JSON serialization.
fn fingerprint<T: Serialize>(value: &T) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(value)?)
        .to_hex()
        .to_string())
}

/// Durably writes a route record with its fingerprint.
fn save_route(path: &Path, value: &RouteRecord) -> Result<()> {
    super::namespace::durable_json(
        path,
        &Checked {
            hash: fingerprint(value)?,
            value: value.clone(),
        },
    )
}

/// Reads a route record (`None`: never written); rejects symlinks and
/// checksum mismatches.
fn load_route(path: &Path) -> Result<Option<RouteRecord>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        bail!("invalid version reuse route; preserve spool");
    }
    let stored: Checked<RouteRecord> = crate::utils::read_json(path)?;
    if fingerprint(&stored.value)? != stored.hash {
        bail!("version reuse route checksum mismatch; preserve spool");
    }
    Ok(Some(stored.value))
}

/// Event id of the past base recorded in an intent's spool directory, if
/// any (drive cleanup on this PC keeps it like an upload's parent).
pub(crate) fn recorded_past_base(spool_dir: &Path) -> Option<String> {
    match load_route(&spool_dir.join(ROUTE_FILE)) {
        Ok(Some(record)) if record.kind == Kind::Past => record.event,
        _ => None,
    }
}

#[derive(Debug, Clone)]
/// One past version of the file an intent writes.
pub(crate) struct Version {
    /// Namespace event id.
    pub event: String,
    /// Edges from the intent's parent (1: the parent's parent).
    pub distance: usize,
    /// Stored content of that version.
    pub content: Content,
}

/// The event `Namespace::upload_base` starts from, if there is exactly one.
fn parent_event(state: &Namespace, intent: &Intent) -> Option<String> {
    match &intent.depends_on {
        Some(id) => state.committed_intents.get(id).cloned(),
        None if intent.parents.len() == 1 => Some(intent.parents[0].clone()),
        None => None,
    }
}

/// Older versions of the intent's file (same event path), nearest first,
/// excluding the parent itself. Deletions contribute no version but are
/// walked through. Bounded by `limit` versions and [`MAX_VISITS`] events.
pub(crate) fn past_versions(state: &Namespace, intent: &Intent, limit: usize) -> Vec<Version> {
    let mut out = Vec::new();
    let Some(start) = parent_event(state, intent) else {
        return out;
    };
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([(start, 0usize)]);
    while let Some((id, distance)) = queue.pop_front() {
        if out.len() >= limit || seen.len() >= MAX_VISITS {
            break;
        }
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(event) = state.events.get(&id) else {
            continue;
        };
        if event.path != intent.event_path {
            continue;
        }
        if distance > 0 {
            if let Some(content) = &event.content {
                out.push(Version {
                    event: id.clone(),
                    distance,
                    content: content.clone(),
                });
            }
        }
        for parent in &event.parents {
            queue.push_back((parent.clone(), distance + 1));
        }
    }
    out
}

/// Archive id (`virtual-<receipt>`) -> event the receipt's upload produced.
fn receipts(state: &Namespace) -> BTreeMap<String, String> {
    state
        .committed_intents
        .iter()
        .map(|(receipt, event)| (format!("virtual-{receipt}"), event.clone()))
        .collect()
}

/// Whether `content` is exactly what one of this workspace's uploads
/// committed (the provenance rule of `Namespace::upload_base`: imported or
/// other-workspace archives may still be owned by a legacy GC).
fn own_upload(
    state: &Namespace,
    receipts: &BTreeMap<String, String>,
    content: &Content,
) -> Result<bool> {
    let Some(event) = receipts.get(&content.manifest.archive_id) else {
        return Ok(false);
    };
    let Some(uploaded) = state.events.get(event).and_then(|e| e.content.as_ref()) else {
        return Ok(false);
    };
    Ok(crate::manifest::manifest_fingerprint(&uploaded.manifest)?
        == crate::manifest::manifest_fingerprint(&content.manifest)?)
}

/// Why `content` cannot serve as an incremental base for `size` new bytes
/// under `policy` (layout only), or `None`.
pub(crate) fn layout_refusal(
    policy: &PoolDefinition,
    size: u64,
    content: &Content,
) -> Result<Option<&'static str>> {
    let manifest = &content.manifest;
    if content.pack.is_some() {
        return Ok(Some("pack member"));
    }
    if manifest.version != 2 {
        return Ok(Some("manifest is not v2"));
    }
    if size == 0 || content.size != size || manifest.original_size != size {
        return Ok(Some("size differs"));
    }
    if !incremental::placement_allows_reuse(policy.placement) {
        return Ok(Some("placement needs a topology proof"));
    }
    let (shard_size, coding) = incremental::layout(policy, size)?;
    if manifest.shard_size != shard_size || manifest.coding != coding {
        return Ok(Some("shard layout differs"));
    }
    if crate::manifest::validate_manifest(manifest).is_err() {
        return Ok(Some("manifest invalid"));
    }
    Ok(None)
}

/// Why `version` cannot be a past base (layout and provenance), or `None`.
fn refusal(
    policy: &PoolDefinition,
    state: &Namespace,
    receipts: &BTreeMap<String, String>,
    size: u64,
    version: &Version,
) -> Result<Option<&'static str>> {
    if let Some(reason) = layout_refusal(policy, size, &version.content)? {
        return Ok(Some(reason));
    }
    if !state.published.contains(&version.event) {
        return Ok(Some("not published to this drive generation"));
    }
    if !own_upload(state, receipts, &version.content)? {
        return Ok(Some("not uploaded by this workspace"));
    }
    Ok(None)
}

/// Memoized BLAKE3 of byte ranges of the new file (each range read once).
pub(crate) struct SourceHashes<'a> {
    /// The sealed image.
    path: &'a Path,
    /// (offset, size) -> hex hash.
    cache: BTreeMap<(u64, u64), String>,
}
impl<'a> SourceHashes<'a> {
    /// Hashes of `path`, computed on demand.
    pub(crate) fn new(path: &'a Path) -> Self {
        Self {
            path,
            cache: BTreeMap::new(),
        }
    }
    /// BLAKE3 hex of `size` bytes at `offset`.
    fn range(&mut self, offset: u64, size: u64) -> Result<String> {
        if let Some(hash) = self.cache.get(&(offset, size)) {
            return Ok(hash.clone());
        }
        let hash = crate::utils::hash_file_range(self.path, offset, size)?;
        self.cache.insert((offset, size), hash.clone());
        Ok(hash)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
/// What one base would let an incremental upload keep.
pub(crate) struct Reuse {
    /// Logical bytes of whole unchanged stripe groups.
    pub bytes: u64,
    /// Unchanged stripe groups.
    pub groups: usize,
    /// Stripe groups of the layout.
    pub total_groups: usize,
}

/// Whole stripe groups of `base` whose data shards all equal the new bytes
/// (the rule `incremental::upload_with` applies, minus the remote checks it
/// makes itself: eligible accounts, object verification, FreeRatio caps).
pub(crate) fn reusable(hashes: &mut SourceHashes<'_>, base: &Manifest) -> Result<Reuse> {
    let data = crate::manifest::data_shards(base);
    let width = base.coding.as_ref().map_or(1, |c| c.data_shards).max(1);
    let mut out = Reuse::default();
    for members in data.chunks(width) {
        out.total_groups += 1;
        let mut same = true;
        let mut bytes = 0u64;
        for shard in members {
            bytes = bytes
                .checked_add(shard.size)
                .context("group size overflow")?;
            if same && hashes.range(shard.offset, shard.size)? != shard.blake3 {
                same = false;
            }
        }
        if same {
            out.groups += 1;
            out.bytes = out.bytes.checked_add(bytes).context("reuse overflow")?;
        }
    }
    Ok(out)
}

/// The candidate reusing the most bytes, strictly more than the parent's
/// `parent` bytes; ties go to the nearer version.
fn pick<T>(parent: u64, scored: Vec<(Reuse, usize, T)>) -> Option<(Reuse, T)> {
    let mut best: Option<(Reuse, usize, T)> = None;
    for (reuse, distance, item) in scored {
        if reuse.groups == 0 || reuse.bytes <= parent {
            continue;
        }
        let better = match &best {
            None => true,
            Some((b, d, _)) => reuse.bytes > b.bytes || (reuse.bytes == b.bytes && distance < *d),
        };
        if better {
            best = Some((reuse, distance, item));
        }
    }
    best.map(|(reuse, _, item)| (reuse, item))
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Latest time the composed manifest may still be replicated.
pub(crate) struct Fence {
    /// Unix seconds (this PC's clock).
    pub deadline: u64,
}
impl Fence {
    /// Called by `incremental::upload_guarded` before each replication.
    pub(crate) fn check(&self) -> Result<()> {
        if crate::utils::now_unix() >= self.deadline {
            bail!("version reuse fence expired before publication; local data retained for retry");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Outcome of [`fence`].
pub(crate) enum Verdict {
    /// The base may be referenced until the fence's deadline.
    Open(Fence),
    /// The base must not be (newly) referenced.
    Refused(String),
}

/// Fence for referencing the archive `folders` given the cleanup journal
/// read at `now`. `Deleting`/`Deleted` always refuse. A pending `Mark`
/// refuses a new choice (`allow_marked == false`); when resuming a recorded
/// choice it only moves the deadline before the mark's due time (cleanup
/// re-checks references at that time and then keeps folders a replicated
/// manifest names).
pub(crate) fn fence(
    records: &[Record],
    folders: &BTreeSet<String>,
    now: u64,
    allow_marked: bool,
) -> Verdict {
    let journal = records::fold(records);
    let mut deadline = now.saturating_add(PROTOCOL_MIN_GRACE);
    for folder in folders {
        let Some(state) = journal.get(folder) else {
            continue;
        };
        if state.deleted {
            return Verdict::Refused(format!("{folder} was deleted by drive cleanup"));
        }
        if state.deleting {
            return Verdict::Refused(format!("{folder} is being deleted by drive cleanup"));
        }
        if let Some(due) = state.due() {
            if !allow_marked {
                return Verdict::Refused(format!("{folder} is marked for drive cleanup"));
            }
            deadline = deadline.min(due);
        }
    }
    let deadline = deadline.saturating_sub(SKEW_MARGIN);
    if deadline <= now {
        return Verdict::Refused("drive cleanup may delete the base before publication".into());
    }
    Verdict::Open(Fence { deadline })
}

/// Every cleanup record on the drive generation's metadata replicas
/// (read only). Any unreadable replica is an error.
pub(crate) fn read_journal(rclone: &str, roots: &[String], native_crypt: bool) -> Result<Vec<Record>> {
    if roots.is_empty() {
        bail!("drive metadata roots missing");
    }
    let stores = crate::drive_history::marks::Remote::open(rclone, roots, native_crypt)?;
    let stores: Vec<&dyn MarkStore> = stores.iter().map(|s| s as _).collect();
    records::read(&stores)
}

/// What `VirtualDrive::upload_intent` needs to plan one upload.
pub(crate) struct Inputs<'a> {
    /// rclone executable.
    pub rclone: &'a str,
    /// Pool policy.
    pub policy: &'a PoolDefinition,
    /// Pool-sync metadata roots of this drive generation (cleanup journal).
    pub roots: &'a [String],
    /// The intent's spool directory (`spool/<id>`).
    pub spool_dir: &'a Path,
    /// Staged hard link of the sealed image (`spool/<id>/upload/<name>`).
    pub staged: &'a Path,
    /// Archive id of the upload (`virtual-<intent id>`).
    pub archive_id: &'a str,
    /// A snapshot of the namespace (O(1) clone, taken without holding the lock).
    pub state: &'a Namespace,
    /// The pending intent.
    pub intent: &'a Intent,
}

/// How to upload one intent.
pub(crate) enum Route {
    /// Incremental against the edit parent: `incremental::upload` (unchanged).
    Parent(Content),
    /// Incremental against an older version: `incremental::upload_guarded`
    /// with `fence.check()` as the guard.
    Past {
        /// Base version content.
        base: Content,
        /// Replication deadline.
        fence: Fence,
    },
    /// Full upload.
    Full,
}

/// The route without a past base: exactly the previous behaviour.
fn parent_route(parent: Option<Content>) -> Route {
    parent.map_or(Route::Full, Route::Parent)
}

/// Chooses (or resumes) the base of one upload. Called only when the
/// full route has not started (`full-upload.json` absent). Errors keep the
/// intent pending; the parent route's errors are unchanged.
pub(crate) fn plan(inputs: &Inputs<'_>) -> Result<Route> {
    let parent = inputs.state.upload_base(inputs.intent)?;
    let staging = incremental::staging_root(inputs.staged, inputs.archive_id)?;
    let route_path = inputs.spool_dir.join(ROUTE_FILE);
    if staging.try_exists()? {
        return resume(inputs, parent, &staging, &route_path);
    }
    // No staging: no incremental write of this intent happened yet, so any
    // base may still be chosen.
    choose(inputs, parent, &route_path)
}

/// Follows the route recorded for an existing staging directory.
fn resume(
    inputs: &Inputs<'_>,
    parent: Option<Content>,
    staging: &Path,
    route_path: &Path,
) -> Result<Route> {
    // No record: staged by the parent route (or an older binary).
    let Some(record) = load_route(route_path)? else {
        return Ok(parent_route(parent));
    };
    if record.version != ROUTE_VERSION
        || record.intent != inputs.intent.id
        || record.archive_id != inputs.archive_id
    {
        bail!("version reuse route identity mismatch; preserve staging");
    }
    if record.kind == Kind::Parent {
        return Ok(parent_route(parent));
    }
    let (Some(event), Some(recorded)) = (&record.event, &record.manifest) else {
        bail!("version reuse route incomplete; preserve staging");
    };
    let Some(base) = inputs
        .state
        .events
        .get(event)
        .and_then(|e| e.content.clone())
    else {
        return abandon(inputs, staging, "the recorded base is no longer in the drive state");
    };
    if crate::manifest::manifest_fingerprint(&base.manifest)? != *recorded {
        bail!("version reuse base changed; preserve staging");
    }
    // A read error is transient: retry later, never abandon on it.
    let records = read_journal(inputs.rclone, inputs.roots, inputs.policy.native_crypt)?;
    let folders = crate::drive_history::cleanup::select::folders(&base.manifest);
    match fence(&records, &folders, crate::utils::now_unix(), false) {
        Verdict::Open(fence) => Ok(Route::Past { base, fence }),
        Verdict::Refused(reason) => abandon(inputs, staging, &reason),
    }
}

/// Gives up a recorded past base. Only safe while no replica of the
/// composed manifest can exist; then the same archive identity is uploaded
/// in full (its own folder; uploaded group parts stay as unreferenced-by-
/// events drive uploads).
fn abandon(inputs: &Inputs<'_>, staging: &Path, reason: &str) -> Result<Route> {
    if staging.join(incremental::PUBLISH_ATTEMPT).try_exists()? {
        bail!(
            "version reuse base unusable ({reason}) after its composed manifest may have been published; local data retained, preserve staging"
        );
    }
    super::namespace::durable_json(&inputs.spool_dir.join(FULL_ROUTE_FILE), &inputs.archive_id)?;
    eprintln!(
        "[version reuse] {}: {reason}; uploading the whole file instead",
        inputs.intent.path
    );
    Ok(Route::Full)
}

/// Keeps the parent route; overwrites a stale past choice so a later resume
/// cannot follow it.
fn keep_parent(inputs: &Inputs<'_>, parent: Option<Content>, route_path: &Path) -> Result<Route> {
    if route_path.try_exists()? {
        save_route(
            route_path,
            &RouteRecord {
                version: ROUTE_VERSION,
                intent: inputs.intent.id.clone(),
                archive_id: inputs.archive_id.into(),
                kind: Kind::Parent,
                event: None,
                manifest: None,
            },
        )?;
    }
    Ok(parent_route(parent))
}

/// A fresh choice: local filters first (no I/O when no past version
/// qualifies), then hashing, then the cleanup journal only for a winner.
fn choose(inputs: &Inputs<'_>, parent: Option<Content>, route_path: &Path) -> Result<Route> {
    let size = inputs.intent.size;
    let mut eligible = Vec::new();
    let mut index: Option<BTreeMap<String, String>> = None;
    for version in past_versions(inputs.state, inputs.intent, MAX_VERSIONS) {
        if parent
            .as_ref()
            .is_some_and(|p| p.manifest.archive_id == version.content.manifest.archive_id)
        {
            continue;
        }
        // Cheap layout filter first; the receipt index only when needed.
        if layout_refusal(inputs.policy, size, &version.content)?.is_some() {
            continue;
        }
        let index = index.get_or_insert_with(|| receipts(inputs.state));
        if refusal(inputs.policy, inputs.state, index, size, &version)?.is_none() {
            eligible.push(version);
        }
    }
    if eligible.is_empty() {
        return keep_parent(inputs, parent, route_path);
    }
    let mut hashes = SourceHashes::new(inputs.staged);
    let parent_bytes = match &parent {
        Some(p) if layout_refusal(inputs.policy, size, p)?.is_none() => {
            reusable(&mut hashes, &p.manifest)?.bytes
        }
        _ => 0,
    };
    let mut scored = Vec::new();
    for version in eligible {
        let reuse = reusable(&mut hashes, &version.content.manifest)?;
        scored.push((reuse, version.distance, version));
    }
    let Some((reuse, version)) = pick(parent_bytes, scored) else {
        return keep_parent(inputs, parent, route_path);
    };
    let records = match read_journal(inputs.rclone, inputs.roots, inputs.policy.native_crypt) {
        Ok(records) => records,
        Err(error) => {
            eprintln!("[version reuse] cleanup journal unreadable ({error:#}); keeping the parent route");
            return keep_parent(inputs, parent, route_path);
        }
    };
    let folders = crate::drive_history::cleanup::select::folders(&version.content.manifest);
    let fence = match fence(&records, &folders, crate::utils::now_unix(), false) {
        Verdict::Open(fence) => fence,
        Verdict::Refused(reason) => {
            eprintln!("[version reuse] {}: {reason}; keeping the parent route", inputs.intent.path);
            return keep_parent(inputs, parent, route_path);
        }
    };
    save_route(
        route_path,
        &RouteRecord {
            version: ROUTE_VERSION,
            intent: inputs.intent.id.clone(),
            archive_id: inputs.archive_id.into(),
            kind: Kind::Past,
            event: Some(version.event.clone()),
            manifest: Some(crate::manifest::manifest_fingerprint(&version.content.manifest)?),
        },
    )?;
    eprintln!(
        "[version reuse] {}: base {} version(s) before the parent keeps {}/{} groups ({} bytes; parent: {} bytes)",
        inputs.intent.path,
        version.distance,
        reuse.groups,
        reuse.total_groups,
        reuse.bytes,
        parent_bytes
    );
    Ok(Route::Past {
        base: version.content,
        fence,
    })
}

// ---------------------------------------------------------------------------
// Read-only analysis: `rpool reuse-scan`.
// ---------------------------------------------------------------------------

/// Read-only analysis of which stored versions an upload could reuse.
#[derive(clap::Args, Debug)]
pub(crate) struct Args {
    /// Online-drive workspace directory. Read only; the drive may stay mounted.
    #[arg(long)]
    pub workspace: PathBuf,
    /// Only this file (its event path, normally the drive path).
    #[arg(long)]
    pub path: Option<String>,
    /// Compare this local file with every stored version of `--path`
    /// instead of the pending uploads.
    #[arg(long, requires = "path")]
    pub file: Option<PathBuf>,
    /// Also read the drive cleanup journal (cloud listing/reads only).
    #[arg(long)]
    pub journal: bool,
    /// Past versions examined per file.
    #[arg(long, default_value_t = MAX_VERSIONS)]
    pub max_versions: usize,
    /// Machine-readable output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Deserialize)]
/// Fields of `virtual.json` the scan needs.
struct Binding {
    /// Pool of the workspace.
    pool: String,
    /// Metadata epoch of an epoch-pinned workspace.
    #[serde(default)]
    epoch: Option<String>,
}

#[derive(Debug, Serialize)]
/// One stored version in the scan.
struct Row {
    /// `parent`, or versions before the parent (`-1`, `-2`, ...), or `stored`.
    relation: String,
    /// Event id.
    event: String,
    /// Archive id of its manifest.
    archive: String,
    /// Why it cannot be a base (`None`: usable).
    refused: Option<String>,
    /// What it would keep (zero when refused).
    reuse: Reuse,
    /// Drive cleanup state of its folders (`not read` without `--journal`).
    cleanup: String,
}

#[derive(Debug, Serialize)]
/// One file in the scan.
struct FileReport {
    /// Event path.
    path: String,
    /// Pending intent id (`None` with `--file`).
    intent: Option<String>,
    /// Bytes of the new content.
    size: u64,
    /// Parent and older versions.
    versions: Vec<Row>,
    /// The base `plan` would pick now (conservative).
    choice: String,
    /// Logical bytes that would still be uploaded with that choice.
    upload_bytes: u64,
    /// Problems reading this file.
    notes: Vec<String>,
}

#[derive(Debug, Serialize)]
/// Whole scan output.
struct ScanReport {
    /// Pool name.
    pool: String,
    /// `not read`, `read`, or the read error.
    journal: String,
    /// Files examined.
    files: Vec<FileReport>,
}

/// Cleanup state of an archive's folders according to the folded journal.
fn cleanup_state(journal: Option<&BTreeMap<String, records::State>>, manifest: &Manifest) -> String {
    let Some(journal) = journal else {
        return "not read".into();
    };
    let folders = crate::drive_history::cleanup::select::folders(manifest);
    let mut due: Option<u64> = None;
    for folder in &folders {
        if let Some(state) = journal.get(folder) {
            if state.deleted {
                return format!("deleted ({folder})");
            }
            if state.deleting {
                return format!("being deleted ({folder})");
            }
            if let Some(d) = state.due() {
                due = Some(due.map_or(d, |old: u64| old.min(d)));
            }
        }
    }
    due.map_or_else(|| "unmarked".into(), |d| format!("marked, due {d}"))
}

/// `rpool reuse-scan`: reads the workspace's namespace (never saves it),
/// hashes local images, optionally reads the cleanup journal; writes nothing.
pub(crate) fn run(rclone: &str, args: Args) -> anyhow::Result<()> {
    anyhow::ensure!((1..=MAX_VERSIONS).contains(&args.max_versions), "max-versions must be between 1 and 32");
    let binding: Binding = crate::utils::read_json(&args.workspace.join("virtual.json"))
        .with_context(|| format!("not an RPool online-drive workspace: {}", args.workspace.display()))?;
    let policy = crate::pool::load_pool_store()?
        .pools
        .get(&binding.pool)
        .cloned()
        .with_context(|| format!("pool not found: {}", binding.pool))?;
    crate::pool::validate_pool(&policy)?;
    let state = Namespace::load_existing(&args.workspace)?;
    let (journal_label, journal) = if args.journal {
        let roots = super::virtual_drive::drive_metadata_roots(
            &binding.pool,
            &policy.remotes,
            binding.epoch.as_deref(),
        )?;
        match read_journal(rclone, &roots, policy.native_crypt) {
            Ok(records) => ("read".to_string(), Some(records::fold(&records))),
            Err(error) => (format!("unreadable: {error:#}"), None),
        }
    } else {
        ("not read".to_string(), None)
    };
    let index = receipts(&state);
    let mut files = Vec::new();
    if let Some(file) = &args.file {
        let path = args.path.clone().context("--file needs --path")?;
        let size = fs::metadata(file)?.len();
        let versions: Vec<Version> = state
            .events
            .iter()
            .filter(|(_, e)| e.path == path)
            .filter_map(|(id, e)| {
                e.content.as_ref().map(|content| Version {
                    event: id.clone(),
                    distance: 0,
                    content: content.clone(),
                })
            })
            .take(args.max_versions)
            .collect();
        files.push(scan_file(&policy, &state, &index, journal.as_ref(), &path, None, file, size, None, versions));
    } else {
        for intent in &state.pending {
            if intent.spool.is_none() || intent.size == 0 || intent.hash.is_empty() {
                continue;
            }
            if args.path.as_ref().is_some_and(|p| *p != intent.event_path && *p != intent.path) {
                continue;
            }
            let image = args.workspace.join("spool").join(&intent.id).join("content");
            let parent = state.upload_base(intent).ok().flatten();
            let versions = past_versions(&state, intent, args.max_versions);
            files.push(scan_file(
                &policy,
                &state,
                &index,
                journal.as_ref(),
                &intent.event_path,
                Some(intent.id.clone()),
                &image,
                intent.size,
                parent,
                versions,
            ));
        }
    }
    let report = ScanReport {
        pool: binding.pool,
        journal: journal_label,
        files,
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_report(&report);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)] // one call site per mode; a struct adds nothing
/// Rows and the conservative choice for one file.
fn scan_file(
    policy: &PoolDefinition,
    state: &Namespace,
    index: &BTreeMap<String, String>,
    journal: Option<&BTreeMap<String, records::State>>,
    path: &str,
    intent: Option<String>,
    image: &Path,
    size: u64,
    parent: Option<Content>,
    versions: Vec<Version>,
) -> FileReport {
    let mut out = FileReport {
        path: path.into(),
        intent,
        size,
        versions: Vec::new(),
        choice: "full upload".into(),
        upload_bytes: size,
        notes: Vec::new(),
    };
    match fs::metadata(image) {
        Ok(m) if m.is_file() && m.len() == size => {}
        Ok(_) => {
            out.notes.push(format!("{} has another size; skipped", image.display()));
            return out;
        }
        Err(error) => {
            out.notes.push(format!("{}: {error}", image.display()));
            return out;
        }
    }
    let mut hashes = SourceHashes::new(image);
    let mut parent_bytes = 0;
    if let Some(p) = &parent {
        let mut row = Row {
            relation: "parent".into(),
            event: String::new(),
            archive: p.manifest.archive_id.clone(),
            refused: None,
            reuse: Reuse::default(),
            cleanup: cleanup_state(journal, &p.manifest),
        };
        match layout_refusal(policy, size, p) {
            Ok(Some(reason)) => row.refused = Some(reason.into()),
            Ok(None) => match reusable(&mut hashes, &p.manifest) {
                Ok(reuse) => {
                    row.reuse = reuse;
                    parent_bytes = reuse.bytes;
                    if reuse.groups > 0 {
                        out.choice = "parent".into();
                        out.upload_bytes = size - reuse.bytes;
                    }
                }
                Err(error) => row.refused = Some(format!("{error:#}")),
            },
            Err(error) => row.refused = Some(format!("{error:#}")),
        }
        out.versions.push(row);
    }
    let mut scored = Vec::new();
    for version in versions {
        let mut row = Row {
            relation: if version.distance == 0 {
                "stored".into()
            } else {
                format!("-{}", version.distance)
            },
            event: version.event.clone(),
            archive: version.content.manifest.archive_id.clone(),
            refused: None,
            reuse: Reuse::default(),
            cleanup: cleanup_state(journal, &version.content.manifest),
        };
        let same_as_parent = parent
            .as_ref()
            .is_some_and(|p| p.manifest.archive_id == version.content.manifest.archive_id);
        if same_as_parent {
            row.refused = Some("same archive as the parent".into());
        } else {
            match refusal(policy, state, index, size, &version) {
                Ok(Some(reason)) => row.refused = Some(reason.into()),
                Ok(None) => match reusable(&mut hashes, &version.content.manifest) {
                    Ok(reuse) => {
                        row.reuse = reuse;
                        // Conservative: a fresh choice needs an unmarked base;
                        // without the journal the choice stays tentative.
                        let fenced_ok = journal.is_none() || row.cleanup == "unmarked";
                        if fenced_ok {
                            scored.push((reuse, version.distance, row.relation.clone()));
                        }
                    }
                    Err(error) => row.refused = Some(format!("{error:#}")),
                },
                Err(error) => row.refused = Some(format!("{error:#}")),
            }
        }
        out.versions.push(row);
    }
    if let Some((reuse, relation)) = pick(parent_bytes, scored) {
        out.choice = if journal.is_some() {
            format!("version {relation}")
        } else {
            format!("version {relation} (if the cleanup journal shows it unmarked)")
        };
        out.upload_bytes = size - reuse.bytes;
    }
    out
}

/// Human-readable report.
fn print_report(report: &ScanReport) {
    let bytes = crate::presentation::format_bytes;
    println!("pool {}; cleanup journal: {}", report.pool, report.journal);
    if report.files.is_empty() {
        println!("no pending uploads to analyse");
    }
    for file in &report.files {
        println!();
        println!(
            "{} ({}{})",
            file.path,
            bytes(file.size),
            file.intent
                .as_ref()
                .map(|i| format!(", pending {}", &i[..i.len().min(12)]))
                .unwrap_or_default()
        );
        for row in &file.versions {
            let what = match &row.refused {
                Some(reason) => format!("not usable: {reason}"),
                None => format!(
                    "keeps {}/{} groups ({})",
                    row.reuse.groups,
                    row.reuse.total_groups,
                    bytes(row.reuse.bytes)
                ),
            };
            println!(
                "  {:>7}  {:<24}  {what}; cleanup: {}",
                row.relation,
                &row.archive[..row.archive.len().min(24)],
                row.cleanup
            );
        }
        for note in &file.notes {
            println!("  note: {note}");
        }
        println!(
            "  choice: {}; uploads {} of {}",
            file.choice,
            bytes(file.upload_bytes),
            bytes(file.size)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drive_history::cleanup::records::{Info, Step};

    fn archives(name: &str) -> BTreeMap<String, Info> {
        [(name.to_string(), Info::default())].into()
    }
    fn folders(name: &str) -> BTreeSet<String> {
        [name.to_string()].into()
    }

    #[test]
    fn unmarked_base_gets_grace_minus_margin() {
        let now = 1_000_000;
        assert_eq!(
            fence(&[], &folders("virtual-a"), now, false),
            Verdict::Open(Fence {
                deadline: now + PROTOCOL_MIN_GRACE - SKEW_MARGIN
            })
        );
    }

    #[test]
    fn marks_refuse_a_new_choice_but_only_shorten_a_resumed_one() {
        let now = 1_000_000;
        let mut mark = Record::new(Step::Mark, "m", archives("virtual-a"), "pc", now);
        mark.grace_seconds = 10 * 60 * 60;
        let records = vec![mark.clone()];
        assert!(matches!(
            fence(&records, &folders("virtual-a"), now, false),
            Verdict::Refused(_)
        ));
        assert_eq!(
            fence(&records, &folders("virtual-a"), now, true),
            Verdict::Open(Fence {
                deadline: now + 10 * 60 * 60 - SKEW_MARGIN
            })
        );
        // Due within the margin: refused even when resuming.
        mark.grace_seconds = SKEW_MARGIN;
        assert!(matches!(
            fence(&[mark], &folders("virtual-a"), now, true),
            Verdict::Refused(_)
        ));
        // Unrelated folders do not matter.
        assert!(matches!(
            fence(&records, &folders("virtual-b"), now, false),
            Verdict::Open(_)
        ));
    }

    #[test]
    fn deletion_always_refuses() {
        let now = 1_000_000;
        for step in [Step::Deleting, Step::Deleted] {
            let records = vec![Record::new(step, "run", archives("virtual-a"), "pc", now)];
            assert!(matches!(
                fence(&records, &folders("virtual-a"), now, true),
                Verdict::Refused(_)
            ));
        }
    }

    #[test]
    fn expired_fence_fails_the_guard() {
        assert!(Fence { deadline: 0 }.check().is_err());
        assert!(Fence { deadline: u64::MAX }.check().is_ok());
    }

    fn manifest(bytes: &[u8], shard: usize, id: &str) -> Manifest {
        let mut shards = Vec::new();
        for (n, chunk) in bytes.chunks(shard).enumerate() {
            shards.push(Shard {
                index: n as u32,
                offset: (n * shard) as u64,
                size: chunk.len() as u64,
                remote: "crypt:".into(),
                object: format!("crypt:{id}/d{n}"),
                blake3: blake3::hash(chunk).to_hex().to_string(),
                kind: ShardKind::Data,
                group: 0,
                slot: 0,
            });
        }
        Manifest {
            shared: None,
            version: 2,
            archive_id: id.into(),
            original_name: "file".into(),
            original_size: bytes.len() as u64,
            shard_size: shard as u64,
            created_unix: 1,
            content_root_blake3: crate::manifest::content_root_v2(
                bytes.len() as u64,
                shard as u64,
                &None,
                &shards,
            ),
            coding: None,
            shards,
        }
    }

    #[test]
    fn reusable_counts_only_identical_groups_and_picks_the_best_older_version() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("new");
        let new: Vec<u8> = (0..4u8).flat_map(|v| vec![v; 8]).collect();
        fs::write(&source, &new).unwrap();
        let mut parent = new.clone();
        parent[0] = 9;
        parent[8] = 9;
        parent[16] = 9;
        let mut older = new.clone();
        older[24] = 9;
        let mut hashes = SourceHashes::new(&source);
        let p = reusable(&mut hashes, &manifest(&parent, 8, "virtual-p")).unwrap();
        let o = reusable(&mut hashes, &manifest(&older, 8, "virtual-o")).unwrap();
        assert_eq!((p.groups, p.bytes, p.total_groups), (1, 8, 4));
        assert_eq!((o.groups, o.bytes), (3, 24));
        let same = reusable(&mut hashes, &manifest(&new, 8, "virtual-s")).unwrap();
        assert_eq!(same.bytes, 32);
        // Strictly better than the parent; ties go to the nearer version.
        assert_eq!(pick(p.bytes, vec![(o, 2, "o"), (p, 1, "p")]).unwrap().1, "o");
        assert_eq!(pick(p.bytes, vec![(same, 5, "far"), (same, 3, "near")]).unwrap().1, "near");
        assert!(pick(24, vec![(o, 2, "o")]).is_none());
    }

    #[test]
    fn route_records_are_checksummed() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(ROUTE_FILE);
        assert!(load_route(&path).unwrap().is_none());
        let record = RouteRecord {
            version: ROUTE_VERSION,
            intent: "i".into(),
            archive_id: "virtual-i".into(),
            kind: Kind::Past,
            event: Some("e".into()),
            manifest: Some("m".into()),
        };
        save_route(&path, &record).unwrap();
        assert_eq!(load_route(&path).unwrap(), Some(record));
        assert_eq!(recorded_past_base(temp.path()), Some("e".into()));
        let mut value: Value = crate::utils::read_json(&path).unwrap();
        value["value"]["event"] = serde_json::json!("other");
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(load_route(&path).is_err());
        assert_eq!(recorded_past_base(temp.path()), None);
    }
}
