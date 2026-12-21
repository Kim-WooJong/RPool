//! Shared, app-only file aliases. The only writes are immutable link records.
//! Paths in this overlay cannot be used as filesystem paths, commands, or
//! retention roots. Even a broken link can be moved or removed independently.
mod model;
mod replicas;
mod sources;

use super::{organize::planner, Family, Target, ADD_LIMIT, REMOVE_LIMIT};
use crate::pool::{browse::PoolBrowse, browse_local::MountedStamp};
use anyhow::{ensure, Context, Result};
use replicas::Snapshot;

/// A single stable link object. Paths may be plural after concurrent moves.
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct Item {
    pub id: String,
    pub paths: Vec<String>,
    pub original: String,
    pub revision: String,
    pub current: bool,
    pub conflict: bool,
    pub follow: bool,
    pub file_id: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct View {
    pub stamp: String,
    pub items: Vec<Item>,
    pub pending: usize,
}

/// UI gestures carry a complete review token, never a remote address.
#[derive(Clone, Debug)]
pub(crate) enum Command {
    Load,
    Create { stamp: String, alias: String, original: String, revision: String, follow: bool },
    Move { stamp: String, id: String, alias: String },
    Unlink { stamp: String, id: String },
    Resolve { stamp: String, id: String },
    Repair { stamp: String },
}

#[derive(Clone, Debug)]
pub(crate) enum Reply {
    View(View),
    Resolved { original: String, revision: String },
}

/// One operation keeps its own exact layout, workspace and metadata view.
struct Operation<'a> {
    rclone: &'a str,
    pool: &'a str,
    target: Target,
    local: Option<(PoolBrowse, MountedStamp)>,
    session: String,
}

impl<'a> Operation<'a> {
    fn start(rclone: &'a str, pool: &'a str) -> Result<Self> {
        let target = Target::open_family(rclone, pool, Family::FileLinks)?;
        let local = planner::local(pool).map_err(|_| anyhow::anyhow!("ambiguous or busy workspace"))?;
        let session = local.as_ref().map(|(_, stamp)| stamp.organizer_key()).unwrap_or_default();
        Ok(Self { rclone, pool, target, local, session })
    }

    /// The ordinary drive is only an input. No source body is read here.
    fn agrees(&self, path: &str, revision: &str, content: &crate::mount::history_bridge::Content) -> bool {
        blake3::Hash::from_hex(&content.hash).is_ok() && self.local.as_ref().is_none_or(|(listing, _)| {
            planner::matches_local(listing, path, revision, &content.hash, content.size)
        })
    }

    fn recheck(&self) -> Result<()> {
        let next = Target::open_family(self.rclone, self.pool, Family::FileLinks)?;
        ensure!(next.scope == self.target.scope && next.data_roots == self.target.data_roots
            && next.policy.native_crypt == self.target.policy.native_crypt, "link layout changed");
        let current = planner::local(self.pool).map_err(|_| anyhow::anyhow!("workspace no longer available"))?;
        ensure!(current.as_ref().map(|(_, s)| s) == self.local.as_ref().map(|(_, s)| s),
            "local listing changed; refresh before acting");
        Ok(())
    }

    fn can_write(&self) -> Result<()> {
        ensure!(self.local.as_ref().is_none_or(|(_, stamp)| stamp.writable_native),
            "local workspace does not authorize changes");
        Ok(())
    }

    fn view(&self, snapshot: &Snapshot, create: Option<(&str, &str, bool)>) -> Result<View> {
        let view = sources::project(self, snapshot, create)?;
        self.recheck()?;
        snapshot.unchanged(&self.target, &self.session)?;
        Ok(view)
    }

    /// Explicit repair may only fill missing copies with previously checked
    /// bytes. Never regenerate an operation or replay an uncertain write.
    fn repair(&self, snapshot: &Snapshot) -> Result<View> {
        self.can_write()?;
        ensure!(!snapshot.missing.is_empty(), "no incomplete link metadata");
        self.recheck()?;
        snapshot.unchanged(&self.target, &self.session)?;
        for (id, record) in &snapshot.missing {
            for (index, replica) in self.target.stores.iter().enumerate() {
                if !record.present.contains(&index) {
                    replica.publish(id, &record.bytes).context("link repair unconfirmed; refresh")?;
                }
            }
        }
        let observed = Snapshot::read(&self.target, &self.session)?;
        ensure!(snapshot.records.keys().all(|id| observed.records.contains_key(id)),
            "link history changed during repair");
        self.view(&observed, None)
    }

    fn publish(&self, snapshot: &Snapshot, change: (String, Vec<u8>), limit: (usize, u64)) -> Result<View> {
        self.can_write()?;
        let (id, bytes) = change;
        ensure!(snapshot.records.len() < limit.0 && bytes.len() <= 65536 &&
            snapshot.bytes.checked_add(bytes.len() as u64).is_some_and(|size| size <= limit.1),
            "link history is full; nothing was removed");
        self.recheck()?;
        snapshot.unchanged(&self.target, &self.session)?;
        // Exactly one logical event, not remove followed by create. No call to
        // a namespace writer, data archive, file copy, trash or cleanup path.
        for replica in &self.target.stores {
            replica.publish(&id, &bytes).context("link update unconfirmed; refresh")?;
        }
        let observed = Snapshot::read(&self.target, &self.session)?;
        ensure!(observed.records.contains_key(&id) && !observed.missing.contains_key(&id)
            && snapshot.records.keys().all(|key| observed.records.contains_key(key)),
            "link publication not confirmed; refresh before acting");
        self.view(&observed, None)
    }
}

/// No generic path dispatch. Resolve is a live check and supplies a revision to
/// the existing GUI review, never a downloaded file or a command to execute.
pub(crate) fn execute(rclone: &str, pool: &str, command: Command) -> Result<Reply> {
    let _lease = crate::config_sync::location_use::acquire(false)?;
    let op = Operation::start(rclone, pool)?;
    let snapshot = Snapshot::read(&op.target, &op.session)?;
    let create = match &command {
        Command::Create { original, revision, follow, .. } => Some((original.as_str(), revision.as_str(), *follow)),
        _ => None,
    };
    let view = op.view(&snapshot, create)?;
    match &command {
        Command::Load => return Ok(Reply::View(view)),
        Command::Repair { stamp } => {
            ensure!(&view.stamp == stamp, "link review is stale");
            return op.repair(&snapshot).map(Reply::View);
        }
        Command::Resolve { stamp, .. } => {
            // This is a live metadata query, not approval to open or change
            // anything. Preserve the link/session binding across file edits.
            let (membership, target) = stamp.split_once(':').context("link review is stale")?;
            ensure!(target.len() == 64 && target.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "link review is stale");
            snapshot.require(membership)?;
        }
        Command::Create { stamp, .. }
        | Command::Move { stamp, .. } | Command::Unlink { stamp, .. } => {
            ensure!(&view.stamp == stamp, "link review is stale");
        }
    }
    ensure!(snapshot.missing.is_empty(), "incomplete link metadata");
    let scope = &op.target.scope;
    let records = &snapshot.records;
    let (change, limit) = match command {
        Command::Resolve { id, .. } => {
            let row = view.items.into_iter().find(|row| row.id == id)
                .context("link no longer exists")?;
            ensure!(row.current && !row.conflict && row.paths.len() == 1, "link is no longer uniquely resolved");
            return Ok(Reply::Resolved { original: row.original, revision: row.revision });
        }
        Command::Create { alias, original, revision, follow, .. } => {
            // A new identity also needs one future unlink. Reserve enough
            // headroom for every observed live alias below the write ceiling.
            ensure!(records.len() + snapshot.rows.len() + 2 <= REMOVE_LIMIT.0,
                "link history has no remaining removal headroom");
            let create_link = if follow { model::create_following } else { model::create };
            (create_link(scope, records, &alias, &original, &revision)?, ADD_LIMIT)
        }
        Command::Move { id, alias, .. } => {
            ensure!(records.len() + snapshot.rows.len() < REMOVE_LIMIT.0,
                "link history has no remaining removal headroom");
            (model::move_link(scope, records, &id, &alias)?, ADD_LIMIT)
        }
        Command::Unlink { id, .. } => (model::unlink(scope, records, &id)?, REMOVE_LIMIT),
        Command::Repair { .. } | Command::Load => anyhow::bail!("invalid link command"),
    };
    op.publish(&snapshot, change, limit).map(Reply::View)
}
