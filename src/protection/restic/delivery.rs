//! Mount-free replication of a complete, quiescent, dedicated restic repository.
//! The required restic ID, exact encrypted file tree and RPool index have different
//! roles. A successful transfer is not a plaintext restore or a peer receipt.
use super::{
    checkpoint, paths, report::object_id, restore, session::Session, Action, Data, Problem,
    Request, Target,
};
use crate::backup::transfer::{self, Endpoint, Tree};
use crate::drive_history::export_local::LocalRoot;
use crate::mount::offline::inspection as safe;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// All local generation evidence is created inside this module, never from a
/// user-provided inspection report or a dry-run summary.
pub(super) struct Generation {
    /// Directory entries and entire file lengths and hashes.
    pub(super) tree: Tree,
    /// Complete set of restic snapshots, not a claim that each capture was complete.
    pub(super) snapshots: u64,
    /// Count of physical repository files, not logical plaintext files.
    pub(super) files: u64,
    /// Pre-deduplication bytes of the encrypted objects.
    pub(super) bytes: u64,
}

/// The native transfer job and exact index separately bind the config digest
/// and all object bytes. This additional commitment selects the recovery point.
pub(super) fn binding(snapshot: &str) -> String {
    let key = blake3::derive_key("RPool restic required snapshot v1", snapshot.as_bytes());
    blake3::Hash::from(key).to_hex().to_string()
}

/// Never allow a key file, route document or other arbitrary extra in the
/// source. Reject even benign finder metadata instead of silently filtering it.
fn root_names(root: &LocalRoot) -> Result<(), Problem> {
    for entry in std::fs::read_dir(root.path()).map_err(|_| Problem::Path)? {
        let leaf = entry.map_err(|_| Problem::Path)?.file_name();
        if !matches!(
            leaf.to_str(),
            Some("config" | "keys" | "index" | "data" | "snapshots" | "locks")
        ) {
            return Err(Problem::Path);
        }
    }
    Ok(())
}

/// A standard restic store only. Apply the same allowlist to the committed
/// index before creating any recovery directory on another machine.
fn layout(tree: &Tree, required: &str) -> Result<BTreeSet<String>, Problem> {
    if !object_id(required) {
        return Err(Problem::Consent);
    }
    for dir in ["keys", "index", "data", "snapshots"] {
        if tree.get(dir) != Some(&None) {
            return Err(Problem::Transfer);
        }
    }
    if !matches!(tree.get("config"),Some(Some((size,_))) if *size>0 && *size<=1_048_576) {
        return Err(Problem::Transfer);
    }
    let mut snapshots = BTreeSet::new();
    let mut keys = 0usize;
    for (name, value) in tree {
        let components: Vec<_> = name.split('/').collect();
        let file = value.as_ref().is_some_and(|(size, _)| *size > 0);
        match components.as_slice() {
            ["config"] if file => (),
            ["keys" | "index" | "data" | "snapshots" | "locks"] if value.is_none() => (),
            ["keys", id] if file && object_id(id) => keys += 1,
            ["snapshots", id] if file && object_id(id) => {
                snapshots.insert((*id).to_owned());
            }
            ["index", id] if file && object_id(id) => (),
            ["data", prefix]
                if value.is_none()
                    && prefix.len() == 2
                    && prefix
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) =>
            {
                ()
            }
            ["data", prefix, id]
                if file
                    && object_id(id)
                    && prefix.len() == 2
                    && id.starts_with(*prefix)
                    && tree.get(&format!("data/{prefix}")) == Some(&None) =>
            {
                ()
            }
            _ => return Err(Problem::Transfer),
        }
    }
    if keys == 0 || !snapshots.contains(required) || snapshots.len() > 4096 {
        return Err(Problem::Transfer);
    }
    Ok(snapshots)
}

/// Reject ambiguous route locations and backend inputs before invoking storage.
fn endpoint<'a>(
    request: &Request,
    rclone: &'a str,
    target: &'a Target,
) -> Result<Endpoint<'a>, Problem> {
    if !super::POOL_WRITES {
        return Err(Problem::Disabled);
    }
    crate::pool::validate_pool_name(&target.pool).map_err(|_| Problem::Transfer)?;
    if !object_id(&target.snapshot)
        || !target.routes.is_absolute()
        || rclone.trim().is_empty()
        || paths::inside(&target.routes, &request.repository)
        || paths::inside(Path::new(rclone), &request.repository)
    {
        return Err(Problem::Path);
    }
    Ok(Endpoint {
        rclone,
        pool: &target.pool,
        routes: &target.routes,
    })
}

/// Full pack check bracketed by complete hashed local inventories. This is
/// intentionally expensive and requires an explicitly quiescent copy.
pub(super) fn verify(s: &Session<'_>, snapshot: &str) -> Result<Generation, Problem> {
    let root = s.selection.repository();
    root_names(root)?;
    safe::owner_only(root.directory(), true).map_err(|_| Problem::Path)?;
    let tree = transfer::scan(root, s.cancel).map_err(|_| Problem::Transfer)?;
    let snapshots = layout(&tree, snapshot)?;
    if s.ids()?.into_iter().collect::<BTreeSet<_>>() != snapshots {
        return Err(Problem::Changed);
    }
    let Data::Check {
        read_data: true, ..
    } = s.read(&Action::Check { read_data: true })?
    else {
        return Err(Problem::Incomplete);
    };
    if transfer::scan(root, s.cancel).map_err(|_| Problem::Transfer)? != tree {
        return Err(Problem::Changed);
    }
    s.stable()?;
    let files = tree.values().flatten().count() as u64;
    let bytes = tree
        .values()
        .flatten()
        .try_fold(0u64, |sum, (n, _)| sum.checked_add(*n))
        .ok_or(Problem::Limit)?;
    Ok(Generation {
        tree,
        files,
        bytes,
        snapshots: snapshots.len() as u64,
    })
}

/// No remote dispatch without explicit confirmation of the exact durable plan.
pub(super) fn transfer(
    s: &Session<'_>,
    rclone: &str,
    target: &Target,
    approved: Option<(&str, bool)>,
) -> Result<Data, Problem> {
    let remote = endpoint(s.req, rclone, target)?;
    let bound = binding(&target.snapshot);
    let expected = if let Some((ticket, _)) = approved {
        let (archive, pin) =
            transfer::describe_for_pool(ticket, &target.pool).map_err(|_| Problem::Consent)?;
        if pin != bound {
            return Err(Problem::Consent);
        }
        Some(archive)
    } else {
        None
    };
    let _guard = s.exclusive()?;
    if super::schedule::dedicated(s.selection.repository().path())? {
        return Err(Problem::Busy);
    }
    let generation = verify(s, &target.snapshot)?;
    // Preserve the original schedule owner guard through transfer and readback.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let _owner = super::schedule::freeze::guard(
        s.selection.repository(), &target.snapshot, &generation.tree,
    ).map_err(|_| Problem::Consent)?;
    checkpoint(s.cancel)?;
    if let Some((ticket, resumed)) = approved {
        let archive = transfer::publish(
            &remote,
            &s.req.repository,
            &generation.tree,
            &bound,
            ticket,
            resumed,
            s.cancel,
        )
        .map_err(|_| Problem::Unconfirmed)?;
        if Some(&archive) != expected.as_ref() {
            return Err(Problem::Unconfirmed);
        }
        s.stable().map_err(|_| Problem::Unconfirmed)?;
        return Ok(Data::Delivered {
            ticket: ticket.to_owned(),
            archive,
            snapshot: target.snapshot.clone(),
            resumed,
        });
    }
    let ticket = transfer::plan(
        &remote,
        &s.req.repository,
        &generation.tree,
        &bound,
        s.cancel,
    )
    .map_err(|_| Problem::Transfer)?;
    let (archive, pin) = transfer::describe(&ticket).map_err(|_| Problem::Transfer)?;
    if pin != bound {
        return Err(Problem::Transfer);
    }
    s.stable()?;
    Ok(Data::PoolPlan {
        ticket,
        archive,
        snapshot: target.snapshot.clone(),
        snapshots: generation.snapshots,
        files: generation.files,
        bytes: generation.bytes,
    })
}

/// Recover to a private sibling first. Publication of the requested name is
/// conditional on RPool and restic independently accepting the recovered data.
pub(super) fn recover(
    req: &Request,
    rclone: &str,
    target: &Target,
    ticket: &str,
    cancel: &AtomicBool,
) -> Result<Data, Problem> {
    let remote = endpoint(req, rclone, target)?;
    let (archive, pin) =
        transfer::describe_for_pool(ticket, &target.pool).map_err(|_| Problem::Consent)?;
    if pin != binding(&target.snapshot) {
        return Err(Problem::Consent);
    }
    let parent = paths::preflight_recovery(req, cancel)?;
    let leaf = req
        .repository
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or(Problem::Path)?;
    let pending = format!("rpool-incomplete-{}", crate::monitor::registry::new_id());
    let stage = parent.path().join(&pending);
    parent.check_path().map_err(|_| Problem::Path)?;
    checkpoint(cancel)?;
    // Only the verified inventory callback runs before the destination exists.
    // A later I/O failure must remain a possible partial restore, even on ENOSPC.
    let mut refused = None;
    let result = transfer::recover(&remote, ticket, &stage, cancel, |tree, scratch| {
        layout(tree, &target.snapshot).map_err(anyhow::Error::new)?;
        parent.check_path()?;
        #[cfg(target_os = "macos")]
        parent.check_staging_volume(scratch)?;
        if let Err(fault) = transfer::space::Demand::tree(tree)
            .and_then(|need| need.check_recovery(&parent, scratch))
        {
            refused = Some(fault);
            return Err(fault.into());
        }
        Ok(())
    })
    .map_err(|_| refused.map_or(Problem::PartialRestore, Problem::Space))?;
    if result != archive {
        return Err(Problem::PartialRestore);
    }
    let mut restored = req.clone();
    restored.repository = stage;
    restored.action = Action::Snapshots;
    let s = Session::open(&restored, cancel).map_err(|_| Problem::PartialRestore)?;
    let _guard = s.exclusive().map_err(|_| Problem::PartialRestore)?;
    let verified = verify(&s, &target.snapshot).map_err(|_| Problem::PartialRestore)?;
    transfer::verify_recovered(ticket, &verified.tree).map_err(|_| Problem::PartialRestore)?;
    s.stable().map_err(|_| Problem::PartialRestore)?;
    checkpoint(cancel).map_err(|_| Problem::PartialRestore)?;
    restore::finalize(&parent, s.selection.repository(), &pending, leaf)?;
    Ok(Data::Recovered {
        archive,
        snapshot: target.snapshot.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_missing_id_extra_material_and_wrong_pack_prefix() {
        let id = "a".repeat(64);
        let mut tree: Tree = ["data", "index", "keys", "snapshots", "locks", "data/aa"]
            .into_iter()
            .map(|d| (d.to_owned(), None))
            .collect();
        for name in [
            "config".into(),
            format!("keys/{id}"),
            format!("snapshots/{id}"),
            format!("data/aa/{id}"),
        ] {
            tree.insert(name, Some((3, "b".repeat(64))));
        }
        assert!(layout(&tree, &id).is_ok());
        assert!(layout(&tree, &"b".repeat(64)).is_err());
        for item in [
            "other".to_owned(),
            "locks/stale".to_owned(),
            format!("data/ab/{id}"),
        ] {
            tree.insert(item.clone(), Some((3, "b".repeat(64))));
            assert!(layout(&tree, &id).is_err());
            tree.remove(&item);
        }
    }
}
