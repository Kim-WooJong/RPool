//! Preview-bound local capture. Never interpret a timeout, partial exit or an
//! unverified ID as permission to resend. No mutable native backup state here.
use super::{
    checkpoint, inventory, process::Step, report, restore, session::Session, Action, Data, Problem,
    LOCAL_WRITES,
};
use crate::backup::transfer::{self, space, Tree};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::{Component, Path};

/// Validity from the end of preview until confirmation, in seconds.
const VALID_FOR: u64 = 30 * 60;

/// Early refusal only. The final lifetime check in `save_bound` is unchanged.
fn current(issued: u64, now: u64) -> bool {
    now.checked_sub(issued).is_some_and(|age| age <= VALID_FOR)
}

/// Where the incremental size of one approved capture comes from. Never the
/// whole source size and never a caller-supplied number on the manual wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Estimate {
    /// Manual confirmation: one fresh dry run under the same locks, before the
    /// source rescan that verifies the approval.
    Fresh,
    /// Scheduled capture: the authenticated R2 preview that issued this approval.
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
    Previewed {
        /// Restic `data_added`.
        added: u64,
        /// Restic `data_added_packed`.
        packed: u64,
    },
}

/// Resolve the estimate. A fresh dry run is a read; its approval is discarded.
fn measured(s: &Session<'_>, path: &Path, estimate: Estimate) -> Result<(u64, u64), Problem> {
    match estimate {
        Estimate::Previewed { added, packed } => Ok((added, packed)),
        Estimate::Fresh => match s.read(&Action::Preview {
            source: path.to_path_buf(),
        })? {
            Data::Preview {
                data_added,
                data_added_packed,
                ..
            } => Ok((data_added, data_added_packed)),
            _ => Err(Problem::Output),
        },
    }
}

/// Volatile repository room; repeated just before the dispatch barrier.
fn fits(s: &Session<'_>, (added, packed): (u64, u64)) -> Result<(), Problem> {
    space::Demand::incremental(added, packed)
        .check(s.selection.repository())
        .map_err(Problem::Space)
}

/// A complete, content-hashed ordinary-file tree, not a database snapshot.
fn source(s: &Session<'_>) -> Result<Tree, Problem> {
    let root = s.selection.source()?;
    let tree = transfer::scan_capture(root, s.cancel);
    checkpoint(s.cancel)?;
    tree.map_err(|_| Problem::Path)
}

/// A change detector, not a signature or a substitute for operator approval.
fn approval(s: &Session<'_>, tree: &Tree, issued: u64) -> Result<String, Problem> {
    let mut digest = s.selection.binding(s.req)?;
    digest.update(&issued.to_le_bytes());
    digest.update(&serde_json::to_vec(tree).map_err(|_| Problem::Output)?);
    Ok(format!(
        "{issued:016x}{}",
        &digest.finalize().to_hex().as_str()[..48]
    ))
}

/// Default builds keep the read-only preview. In the development build a
/// confirmation is returned only for a stable source, repository and command.
pub(super) fn preview(s: &Session<'_>) -> Result<Data, Problem> {
    if !LOCAL_WRITES {
        return s.read(&s.req.action);
    }
    let _lock = s.exclusive()?;
    let before = source(s)?;
    let mut data = s.read(&s.req.action)?;
    if source(s)? != before {
        return Err(Problem::Changed);
    }
    s.stable()?;
    let Data::Preview {
        approval: token, ..
    } = &mut data
    else {
        return Err(Problem::Output);
    };
    *token = approval(s, &before, crate::utils::now_unix())?;
    Ok(data)
}

/// An authoritative summary for a real, complete append. A dry-run ID is never valid here.
#[derive(Deserialize)]
struct Saved {
    /// Full identifier for a fresh metadata read.
    snapshot_id: String,
    /// Restic omits this for actual writes.
    #[serde(default)]
    dry_run: bool,
    /// Total regular files reported.
    total_files_processed: u64,
    /// Total logical source bytes reported.
    total_bytes_processed: u64,
    /// Bytes restic says were packed; not a pool or durability measure.
    data_added_packed: u64,
}

/// Bind tree layout to the one absolute source path, including its ancestors.
fn expected_layout(path: &Path, tree: &Tree) -> Result<restore::Layout, Problem> {
    let mut expected = restore::Layout::new();
    let mut prefix = String::new();
    for component in path.components() {
        match component {
            Component::RootDir => (),
            Component::Normal(name) => {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(name.to_str().ok_or(Problem::Path)?);
                crate::mount::namespace::valid_path(&prefix).map_err(|_| Problem::Path)?;
                expected.insert(prefix.clone(), None);
            }
            _ => return Err(Problem::Path),
        }
    }
    if prefix.is_empty() {
        return Err(Problem::Path);
    }
    for (name, file) in tree {
        let key = format!("{prefix}/{name}");
        if key.split('/').count() > 64 {
            return Err(Problem::Limit);
        }
        expected.insert(key, file.as_ref().map(|(n, _)| *n));
    }
    if expected.len() > 100_000 {
        return Err(Problem::Limit);
    }
    Ok(expected)
}

/// Re-read the exact ID, not whichever snapshot is now latest.
fn reconcile(
    s: &Session<'_>,
    path: &Path,
    before: &Tree,
    old_ids: &BTreeSet<String>,
    old: &inventory::Objects,
    receipt: &[u8],
) -> Result<Data, Problem> {
    #[derive(Deserialize)]
    struct Details {
        id: String,
        paths: Vec<String>,
        tree: String,
    }
    let saved: Saved =
        serde_json::from_slice(report::summary(receipt)?).map_err(|_| Problem::Output)?;
    let id = &saved.snapshot_id;
    if !report::object_id(id) || saved.dry_run || old_ids.contains(id) {
        return Err(Problem::Output);
    }
    let now = Session::open(s.req, s.cancel)?;
    let mut ids: BTreeSet<_> = now.ids()?.into_iter().collect();
    if !ids.remove(id) || ids != *old_ids {
        return Err(Problem::Changed);
    }
    let after = inventory::objects(now.selection.repository(), s.cancel)?;
    inventory::require_append(old, &after, id)?;
    let raw = now.step(Step::Details(id))?;
    let details: Vec<Details> = serde_json::from_slice(&raw.0).map_err(|_| Problem::Output)?;
    let [d] = details.as_slice() else {
        return Err(Problem::Output);
    };
    if d.id != *id
        || !report::object_id(&d.tree)
        || d.paths.len() != 1
        || Path::new(&d.paths[0]) != path
    {
        return Err(Problem::Changed);
    }
    let actual = restore::snapshot_layout(&now, id)?;
    let files = before.values().flatten().count() as u64;
    let bytes = before
        .values()
        .flatten()
        .try_fold(0u64, |sum, (n, _)| sum.checked_add(*n))
        .ok_or(Problem::Limit)?;
    if files != saved.total_files_processed
        || bytes != saved.total_bytes_processed
        || actual != expected_layout(path, before)?
        || source(s)? != *before
    {
        return Err(Problem::Changed);
    }
    now.stable()?;
    Ok(Data::Saved {
        snapshot: id.to_owned(),
        files,
        bytes,
        data_added_packed: saved.data_added_packed,
    })
}

/// Only this path admits `backup` without `--dry-run`. The normal restic lock
/// stays enabled. All post-dispatch failures require inspection, never retry.
/// The public wire is unchanged: room is measured by a fresh dry run.
pub(super) fn save(s: &Session<'_>, path: &Path, token: &str) -> Result<Data, Problem> {
    save_bound(s, path, token, None, Estimate::Fresh, |_| Ok(None))
}

/// Standing consent cannot be borrowed by another local profile or a manual save.
///
/// `intent` is called at most once, after every preflight including the final
/// room check and immediately before dispatch. Nothing is dispatched unless it
/// returns `Ok`; its error is returned unchanged. Every error raised before it
/// is called is a refusal without a write; `Problem::Space` only from room.
pub(super) fn save_bound<G>(
    s: &Session<'_>,
    path: &Path,
    token: &str,
    owner: Option<(u64, u64)>,
    estimate: Estimate,
    intent: G,
) -> Result<Data, Problem>
where
    G: FnOnce(u64) -> Result<Option<super::process::DispatchWindow>, Problem>,
{
    if !report::object_id(token) {
        return Err(Problem::Consent);
    }
    let issued = u64::from_str_radix(&token[..16], 16).map_err(|_| Problem::Consent)?;
    if !current(issued, crate::utils::now_unix()) {
        return Err(Problem::Changed);
    }
    let _lock = s.exclusive()?;
    // Planning and publication take the same repository inode lock. Never
    // invalidate a frozen generation, including with a scheduled local save.
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Busy)?;
    if super::schedule::frozen(s.selection.repository().path())? {
        return Err(Problem::Busy);
    }
    let dedicated = super::schedule::dedicated(s.selection.repository().path())?;
    match owner {
        Some(pin)
            if super::schedule::ENABLED && dedicated && super::schedule::profile()? == pin =>
        {
            ()
        }
        None if !dedicated => (),
        _ => return Err(Problem::Busy),
    }
    transfer::allow_capture(s.selection.repository()).map_err(|_| Problem::Busy)?;
    // Before the rescan below, so the approval is still verified afterwards.
    let room = measured(s, path, estimate)?;
    fits(s, room)?;
    let old_ids: BTreeSet<_> = s.ids()?.into_iter().collect();
    if old_ids.len() >= 4096 {
        return Err(Problem::Limit);
    }
    let old = inventory::objects(s.selection.repository(), s.cancel)?;
    let before = source(s)?;
    expected_layout(path, &before)?;
    if crate::utils::now_unix()
        .checked_sub(issued)
        .is_none_or(|n| n > VALID_FOR)
        || approval(s, &before, issued)? != token
    {
        return Err(Problem::Changed);
    }
    let source_bytes = before
        .values()
        .flatten()
        .try_fold(0u64, |sum, (n, _)| sum.checked_add(*n))
        .ok_or(Problem::Limit)?;
    s.stable()?;
    fits(s, room)?;
    let window = intent(source_bytes)?.map(|mut window| {
        window.exclusive_end = window
            .exclusive_end
            .min(issued.saturating_add(VALID_FOR + 1));
        window
    });
    let result = s.step(Step::Save(path, window)).map_err(|e| {
        if e == Problem::Incomplete {
            Problem::PartialBackup
        } else {
            Problem::Unconfirmed
        }
    })?;
    reconcile(s, path, &before, &old_ids, &old, &result.0).map_err(|_| Problem::Unconfirmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_preserves_ancestors_empty_dirs_and_file_sizes() {
        if cfg!(windows) {
            return;
        }
        let tree = Tree::from([
            ("a".to_string(), Some((4, "x".into()))),
            ("empty".to_string(), None),
        ]);
        let layout = expected_layout(Path::new("/disk/stage"), &tree).unwrap();
        assert_eq!(layout.len(), 4);
        assert_eq!(layout.get("disk/stage/a"), Some(&Some(4)));
        assert_eq!(layout.get("disk/stage/empty"), Some(&None));
    }
}

#[cfg(test)]
mod room_tests {
    use super::*;

    /// Mirror of the unchanged final predicate in `save_bound`.
    fn final_rejects(issued: u64, now: u64) -> bool {
        now.checked_sub(issued).is_none_or(|n| n > VALID_FOR)
    }

    #[test]
    fn early_token_check_never_admits_what_the_final_check_rejects() {
        let issued = 1_000_000;
        for now in [
            0,
            issued - 1,
            issued,
            issued + 1,
            issued + VALID_FOR - 1,
            issued + VALID_FOR,
            issued + VALID_FOR + 1,
            u64::MAX,
        ] {
            assert_eq!(current(issued, now), !final_rejects(issued, now), "{now}");
        }
        assert!(current(issued, issued + VALID_FOR));
        assert!(!current(issued, issued + VALID_FOR + 1));
        assert!(!current(issued, issued - 1));
    }
}
