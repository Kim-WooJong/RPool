//! Opt-in, read-only online preview of one published folder tree, read from
//! the pool metadata of the unique current drive generation. It yields the
//! same scope and tree digest as a stopped capture of the same published
//! state, plus the displayed rows. It is never a receipt: no device, local
//! generation, saved or published mark, payload read, listing cache,
//! workspace, configuration or automatic action. The caller verifies a pinned
//! signed offer before calling and matches the returned candidate after.
use super::super::Binding;
use super::{digest, extract, Selection, GENERIC, SAFE, SCOPE};
use crate::drive_history::app_session;
use crate::migration::drive_generations::{self, Fence};
use crate::migration::drive_journal;
use crate::models::PoolDefinition;
use crate::mount::offline::hex;
use crate::mount::{metadata_browse, peer_projection};
use anyhow::{anyhow, ensure, Context, Result};

/// Upper bound on displayed rows (files plus subfolders); never truncated.
const MAX_ROWS: usize = 100_000;
/// Upper bound on the combined logical path bytes of all displayed rows.
const MAX_PATH_BYTES: usize = 8 << 20;
/// Shared lease against a concurrent location edit on this PC.
const LEASE: &str = "a storage location is being edited on this PC; wait until it finishes";
/// A mount, GUI workspace or starting session of the pool runs here.
const OWNED: &str = "the pool is mounted or open in a workspace on this PC; use its receipt instead";
/// An unreadable or unconfirmed local registration is never "no owner".
const AMBIGUOUS: &str = "ambiguous local workspace owner";
/// The pool is not configured on this PC.
const UNCONFIGURED: &str = "pool is not configured here";
/// Migration journals or generation listings could not be read strictly.
const GENERATIONS: &str = "unable to verify the current drive generation on all replicas";
/// Zero or several effective generations.
const UNIQUE: &str = "cannot identify a unique published drive generation";
/// A migration is moving or has moved the generation.
const FENCED: &str = "drive generation is frozen or superseded";
/// Generation roots disagree with the workspace binding derivation.
const LAYOUT: &str = "pool metadata layout mismatch";
/// Listing or strict reading of the generation failed.
const READ: &str = "unable to read all pool metadata replicas";
/// Projection of the read events failed.
const PROJECT: &str = "unable to project published metadata";
/// Concurrent heads anywhere in the generation.
const CONFLICTS: &str = "concurrent revisions in the published pool";
/// Policy, roots or generation moved during the read.
const CHANGED: &str = "pool changed during the read";
/// Fixed online diagnostics, in addition to [`SAFE`].
const ONLINE: &[&str] = &[
    LEASE,
    OWNED,
    AMBIGUOUS,
    UNCONFIGURED,
    GENERATIONS,
    UNIQUE,
    FENCED,
    LAYOUT,
    READ,
    PROJECT,
    CONFLICTS,
    CHANGED,
];

/// Online candidate: scope and tree digest comparable with a capture, and
/// the rows to display. No device, local generation or receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Published {
    /// Pool, metadata epoch and expanded roots, as in a capture.
    pub scope: String,
    /// Exact tree digest, as in a capture of the same published state.
    pub digest: String,
    /// Visible files below the selected folder.
    pub files: u64,
    /// Visible subfolders below the selected folder (excluding itself).
    pub folders: u64,
    /// Logical paths strictly below the selection, sorted: a folder is
    /// `None`, a file `Some(size)`; empty subfolders included.
    pub rows: Vec<(String, Option<u64>)>,
}

/// Read the published tree of `folder` (and prove `absent` invisible) from
/// the unique current generation of `pool`. Diagnostics never contain paths,
/// names or IDs.
pub(crate) fn published(
    rclone: &str,
    pool: &str,
    folder: &str,
    absent: Option<&str>,
) -> Result<Published> {
    read(rclone, pool, folder, absent).map_err(redact)
}

/// Keep the outermost fixed diagnostic and drop the rest of the chain.
fn redact(error: anyhow::Error) -> anyhow::Error {
    let safe = error
        .chain()
        .map(ToString::to_string)
        .find(|m| SAFE.contains(&m.as_str()) || ONLINE.contains(&m.as_str()));
    anyhow!(safe.unwrap_or_else(|| GENERIC.to_owned()))
}

/// No mount, GUI workspace or starting session owns `pool` on this PC. The
/// registry is read without pruning; any doubt refuses.
fn unowned(pool: &str) -> Result<()> {
    let owners = app_session::owners(pool).context(AMBIGUOUS)?;
    ensure!(
        owners.is_empty() && app_session::reservation().is_none_or(|(active, _)| active != pool),
        OWNED
    );
    Ok(())
}

/// The active pool policy and its unique, non-fenced current generation.
struct Pinned {
    /// Active, validated policy.
    policy: PoolDefinition,
    /// Canonical form of `policy`, for the recheck.
    canonical: serde_json::Value,
    /// Exact generation epoch (`None`: the original location).
    epoch: Option<String>,
    /// Generation metadata roots, as a mount would bind them.
    metadata_roots: Vec<String>,
    /// Scope digest, derived exactly as from a workspace binding.
    scope: String,
}

impl Pinned {
    /// Select the generation strictly, as collections do, and derive the
    /// scope through the same binding validation as a stopped capture.
    fn open(rclone: &str, pool: &str) -> Result<Self> {
        let policy = crate::pool::load_pool_store()?
            .pools
            .get(pool)
            .cloned()
            .context(UNCONFIGURED)?;
        crate::pool::validate_pool(&policy)?;
        let known = drive_journal::known_strict(rclone, pool).context(GENERATIONS)?;
        let generations =
            crate::pool::browse_generations::discover_strict(rclone, pool, &policy.remotes)
                .context(GENERATIONS)?;
        let effective = drive_generations::effective(generations, &known);
        let [generation] = effective.as_slice() else {
            anyhow::bail!(UNIQUE)
        };
        ensure!(
            matches!(
                drive_generations::fence(&drive_generations::generation_ref(generation), &known),
                Fence::Proceed
            ),
            FENCED
        );
        let epoch = generation.epoch.clone();
        ensure!(
            epoch.as_deref().is_none_or(hex),
            "invalid metadata epoch"
        );
        let metadata_roots = crate::mount::virtual_drive::drive_metadata_roots(
            pool,
            &policy.remotes,
            epoch.as_deref(),
        )
        .context(LAYOUT)?;
        ensure!(
            metadata_browse::generation_roots(pool, &policy, epoch.as_deref())?
                == metadata_roots,
            LAYOUT
        );
        let binding = Binding {
            version: 6,
            pool: pool.to_owned(),
            policy: policy.clone(),
            metadata_roots: metadata_roots.clone(),
            epoch: epoch.clone(),
        };
        let roots = binding.roots()?;
        let scope = digest(&(SCOPE, &binding.pool, &binding.epoch, &roots))?;
        let canonical = serde_json::to_value(&policy)?;
        Ok(Self {
            policy,
            canonical,
            epoch,
            metadata_roots,
            scope,
        })
    }

    /// Same active policy, roots, generation and scope.
    fn same(&self, other: &Self) -> bool {
        self.canonical == other.canonical
            && self.epoch == other.epoch
            && self.metadata_roots == other.metadata_roots
            && self.scope == other.scope
    }
}

/// Unredacted online read; all diagnostics pass through [`redact`].
fn read(rclone: &str, pool: &str, folder: &str, absent: Option<&str>) -> Result<Published> {
    crate::pool::validate_pool_name(pool).context("invalid pool name")?;
    let selection = Selection::new(folder, absent)?;
    // Held until return: no location edit can start during the read.
    let _lease = crate::config_sync::location_use::acquire(false).context(LEASE)?;
    unowned(pool)?;
    let pinned = Pinned::open(rclone, pool)?;

    // Exact generation only: one listing, a strict full read without any
    // prior snapshot or cache, nothing persisted.
    let source =
        metadata_browse::Source::open(rclone, pool, &pinned.policy, pinned.epoch.as_deref())
            .context(READ)?;
    let listed = source.list().context(READ)?;
    let snapshot = source
        .refresh_strict(listed, metadata_browse::Snapshot::default())
        .context(READ)?
        .snapshot;
    let projection = peer_projection::project(&snapshot.events).context(PROJECT)?;
    ensure!(projection.conflicts.is_empty(), CONFLICTS);
    let tree = extract(
        &pinned.scope,
        &selection,
        &snapshot.events,
        &snapshot.folders,
        &projection.files,
        MAX_ROWS,
        Some(MAX_PATH_BYTES),
    )?;
    ensure!(
        tree.rows.len() <= MAX_ROWS
            && tree.files.checked_add(tree.folders) == Some(tree.rows.len() as u64),
        "selection too large"
    );

    // The same active policy, roots and generation after the read, and still
    // no local owner.
    ensure!(Pinned::open(rclone, pool)?.same(&pinned), CHANGED);
    unowned(pool)?;
    Ok(Published {
        scope: pinned.scope,
        digest: tree.digest,
        files: tree.files,
        folders: tree.folders,
        rows: tree.rows,
    })
}
