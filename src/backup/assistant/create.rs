//! Consent commits to the selection, not to an archive name that could be
//! replayed. Each actual create still allocates fresh private archive IDs.
use super::{local, model, resume, run, uncertain_run, Reply, Store};
use crate::backup::{Entry, LocalRoot, ScratchFile};
use crate::utils::now_unix;
use anyhow::{ensure, Context, Result};
use serde_json::json;
use std::{collections::BTreeSet, fs::File, io::Write, path::Path};

/// Validity applies at dispatch, not as a deadline on an ongoing large transfer.
const TTL: u64 = 900;
/// Separate this commitment from all other assistant approvals and run policies.
const DOMAIN: &str = "rpool-assistant-backup-create-v1";

/// An absent create token must never turn a mutation into an implicit preview.
pub(super) enum Action<'a> {
    /// Inspect without opening a write journal.
    Preview,
    /// Approve precisely the reviewed selection.
    Create(&'a str),
}

/// Only accept a canonical, unexpired token, including after expensive planning.
fn issued(token: &str, now: u64) -> Option<u64> {
    let (time, digest) = token.split_once('.')?;
    let start = time.parse::<u64>().ok()?;
    (start != 0
        && start.to_string() == time
        && now.checked_sub(start)? < TTL
        && crate::backup::check::is_hex64(digest))
    .then_some(start)
}

/// Cheap rejection before opening any remote.
pub(super) fn fresh(token: &str) -> bool {
    issued(token, now_unix()).is_some()
}

/// Logical source size and unique, nonempty new uploads. Excludes parity and metadata.
#[derive(Default)]
struct Estimate {
    /// Number of regular files, including empties.
    files: usize,
    /// Sum before deduplication.
    logical_bytes: u64,
    /// Number of distinct new file archives.
    upload_files: usize,
    /// Sum of distinct new file payload sizes.
    upload_bytes: u64,
    /// Ordered per-file decisions; retained IDs remain exact, fresh IDs are normalized.
    assignments: String,
}

/// Bind each reuse decision, not just totals that could stay unchanged after a swap.
fn estimate(state: &run::State) -> Result<Estimate> {
    let mut result = Estimate::default();
    let mut new = BTreeSet::new();
    let mut hash = blake3::Hasher::new();
    for entry in state.entries.values() {
        let Entry::File(blob) = entry else { continue };
        result.files += 1;
        result.logical_bytes = result
            .logical_bytes
            .checked_add(blob.size)
            .context("size overflow")?;
        if let Some(id) = &blob.archive {
            if id == &resume::run_blob_id(&state.id, blob.size, &blob.hash) {
                hash.update(b"N");
                if new.insert(id) {
                    result.upload_files += 1;
                    result.upload_bytes = result
                        .upload_bytes
                        .checked_add(blob.size)
                        .context("size overflow")?;
                }
            } else {
                // Validated model archive IDs have fixed length.
                hash.update(b"R").update(id.as_bytes());
            }
        } else {
            hash.update(b"E");
        }
    }
    result.assignments = hash.finalize().to_hex().to_string();
    Ok(result)
}

/// Hash framed OS path bytes, not lossy strings. No paths or policy material are returned.
struct Selection<'a> {
    /// Physical configuration root, not a potentially aliased path.
    profile_id: (u64, u64),
    /// Exact executable selector.
    rclone: &'a str,
    /// Exact named pool.
    pool: &'a str,
    /// Exact backup set.
    job: &'a str,
    /// Pinned transport selection, or explicit absence for legacy.
    routes: Option<&'a Path>,
    /// Exact local selection as passed by the caller.
    source: &'a Path,
}

impl Selection<'_> {
    /// The token is a review commitment, not authentication or a retry capability.
    fn token(
        &self,
        time: u64,
        policy: &str,
        previous: Option<&str>,
        state: &run::State,
        estimate: &Estimate,
    ) -> Result<String> {
        let material = serde_json::to_vec(&(
            DOMAIN,
            self.profile_id,
            time,
            self.rclone,
            self.pool,
            self.job,
            self.source.as_os_str().as_encoded_bytes(),
            self.routes.map(|p| p.as_os_str().as_encoded_bytes()),
            state.version,
            policy,
            state.source_identity,
            &state.tree_hash,
            previous,
            state.reused_files,
            &estimate.assignments,
        ))?;
        Ok(format!("{time}.{}", blake3::hash(&material).to_hex()))
    }
}

/// Freeze exactly the same file/archive mapping that will be dispatched.
struct Prepared {
    /// Source handle retained throughout planning and upload.
    root: LocalRoot,
    /// Full original inventory for the final comparison.
    tree: resume::Tree,
    /// Exact journal/index plan including fresh private IDs.
    state: run::State,
    /// Most recent visible snapshot used by the planner.
    previous: Option<String>,
    /// Effective store policy with a stable domain instead of a random run ID.
    policy: String,
    /// Reviewed upload/reuse summary.
    estimate: Estimate,
}

impl Prepared {
    /// Require two complete matching walks bracketing catalog and payload reads.
    fn new(store: &Store<'_>, job: &str, source: &Path) -> Result<Self> {
        let root = local::source_root(source)?;
        store.check_destinations()?;
        let policy = store.policy(DOMAIN)?;
        let tree = resume::inventory(&root)?;
        let (state, previous) =
            resume::plan(store, job, &root, &tree, model::new_snapshot_id(job)?)?;
        resume::index_payload(job, &state)?;
        let estimate = estimate(&state)?;
        ensure!(
            resume::inventory(&root)? == tree
                && store.policy(DOMAIN)? == policy
                && store.policy(&state.id)? == state.policy,
            "unstable backup selection"
        );
        Ok(Self {
            root,
            tree,
            state,
            previous,
            policy,
            estimate,
        })
    }
}

/// Rerun the actual planner with the frozen ID. A newer index or a different
/// retained archive is a change, even if the byte totals and source match.
fn same_plan(
    store: &Store<'_>,
    job: &str,
    root: &LocalRoot,
    tree: &resume::Tree,
    state: &run::State,
    previous: Option<&str>,
) -> Result<()> {
    let (current, prior) = resume::plan(store, job, root, tree, state.id.clone())?;
    ensure!(
        prior.as_deref() == previous && serde_json::to_vec(&current)? == serde_json::to_vec(state)?,
        "backup plan changed"
    );
    Ok(())
}

/// Use the verified frozen walk for legacy too, but no resumable journal or
/// sidecars outside private scratch. Never call the unguarded legacy create.
fn legacy(store: &Store<'_>, job: &str, prepared: &Prepared) -> Result<()> {
    let Prepared {
        root,
        tree,
        state,
        previous,
        ..
    } = prepared;
    ensure!(store.journal_version() == 1, "legacy only");
    let scratch = local::scratch()?;
    let payload = resume::index_payload(job, state)?;
    resume::upload_files(store, job, root, state, |id, blob, file| {
        let input = ScratchFile::new(&scratch, id);
        let (size, hash) = local::capture(file, &input.path())?;
        ensure!(size == blob.size && hash == blob.hash, "source changed");
        store.put(&input.path(), id)
    })?;
    let input = ScratchFile::new(&scratch, &state.id);
    File::create_new(input.path())?.write_all(&payload)?;
    same_plan(store, job, root, tree, state, previous.as_deref())?;
    ensure!(
        &resume::inventory(root)? == tree && store.policy(&state.id)? == state.policy,
        "selection changed"
    );
    store.put(&input.path(), &state.id)
}

/// Plan a preview or consume the exact reviewed plan. No mutation before approval.
pub(super) fn execute(
    store: Store<'_>,
    rclone: &str,
    pool: &str,
    job: &str,
    routes: Option<&Path>,
    source: &Path,
    action: Action<'_>,
) -> Reply {
    let Ok(profile) = crate::config::app_config_dir().and_then(|path| LocalRoot::open(&path))
    else {
        return Reply::error("profile_unavailable", "check_profile");
    };
    let Ok(profile_id) = crate::drive_history::export_local::identity(profile.directory()) else {
        return Reply::error("profile_unavailable", "check_profile");
    };
    let selection = Selection {
        profile_id,
        rclone,
        pool,
        job,
        routes,
        source,
    };
    let Ok(mut prepared) = Prepared::new(&store, job, source) else {
        return Reply::error("backup_plan_unavailable", "inspect");
    };
    let now = now_unix();
    let time = match action {
        Action::Preview => now,
        Action::Create(token) => match issued(token, now) {
            Some(time) => time,
            None => return Reply::approval("backup_preview_required"),
        },
    };
    if profile.check_path().is_err() {
        return Reply::error("profile_changed", "check_profile");
    }
    let summary = &prepared.estimate;
    let Ok(token) = selection.token(
        time,
        &prepared.policy,
        prepared.previous.as_deref(),
        &prepared.state,
        summary,
    ) else {
        return Reply::error("backup_plan_unavailable", "inspect");
    };
    if !fresh(&token) {
        return Reply::approval("backup_preview_required");
    }
    match action {
        Action::Preview => {
            return Reply::ok(json!({
                "previous_snapshot":prepared.previous, "files":summary.files,
                "directories":prepared.tree.len() - summary.files, "logical_bytes":summary.logical_bytes,
                "reused_files":prepared.state.reused_files, "upload_files":summary.upload_files,
                "upload_bytes":summary.upload_bytes, "strict":routes.is_some(),
                "confirmation_token":token, "expires_unix":time.saturating_add(TTL)
            }))
        }
        Action::Create(given) if given != token => {
            return Reply::approval("backup_preview_required")
        }
        Action::Create(_) => (),
    }
    // A lost response must not become a second create under another job ID.
    if crate::assistant::reserve_preview(&token).is_err() {
        return Reply::unknown(
            "preview_claim_unavailable",
            json!({"dispatched_this_call":false}),
        );
    }
    if !fresh(&token) {
        return Reply::approval("backup_preview_required");
    }
    let result = if routes.is_some() {
        if store.journal_version() != 2 {
            return Reply::error("strict_routes_required", "inspect");
        }
        let Prepared {
            root,
            tree,
            state,
            previous,
            ..
        } = &mut prepared;
        let Ok(run) = run::Run::open(root, pool, job, false) else {
            return uncertain_run(pool, job, "journal_unavailable");
        };
        // The set may have changed between approval and lock acquisition.
        if same_plan(&store, job, root, tree, state, previous.as_deref()).is_err()
            || !matches!(resume::inventory(root), Ok(current) if current == *tree)
            || !fresh(&token)
        {
            return Reply::approval("backup_preview_required");
        }
        resume::publish_run(store, job, root, run, tree, state, |store, frozen| {
            same_plan(store, job, root, tree, frozen, previous.as_deref())
        })
        .map(|_| ())
    } else {
        legacy(&store, job, &prepared)
    };
    let id = &prepared.state.id;
    match result {
        Ok(()) => Reply::ok(
            json!({"snapshot":id,"uploaded_files":prepared.estimate.upload_files,
            "reused_files":prepared.state.reused_files,"strict":routes.is_some()}),
        ),
        Err(_) => Reply::unknown("backup_publication_unconfirmed", json!({"snapshot":id})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::Blob;

    #[test]
    fn expiry_is_exclusive_and_no_future_or_noncanonical_time_is_accepted() {
        let digest = "a".repeat(64);
        let token = format!("123.{digest}");
        assert_eq!(issued(&token, 123 + TTL - 1), Some(123));
        assert_eq!(issued(&token, 123 + TTL), None);
        assert_eq!(issued(&token, 122), None);
        for bad in [
            format!("0123.{digest}"),
            format!("0.{digest}"),
            format!("{token}."),
            "123.bad".into(),
        ] {
            assert_eq!(issued(&bad, 123), None);
        }
    }

    fn state(id: &str, retained: &str) -> run::State {
        let hash = "a".repeat(64);
        let new = Entry::File(Blob {
            archive: Some(resume::run_blob_id(id, 2, &hash)),
            size: 2,
            hash,
        });
        let old = Entry::File(Blob {
            archive: Some(format!("bkb-v1-{retained}")),
            size: 3,
            hash: "b".repeat(64),
        });
        run::State {
            version: 2,
            id: id.into(),
            source_identity: (1, 2),
            policy: "run-specific".into(),
            tree_hash: "source".into(),
            completed: false,
            reused_files: 2,
            transfer: None,
            entries: [
                ("a".into(), new.clone()),
                ("b".into(), new),
                ("c".into(), old),
            ]
            .into(),
        }
    }

    #[test]
    fn confirmation_binds_exact_selection_and_reuse_not_fresh_random_ids() {
        let selection = Selection {
            profile_id: (1, 2),
            rclone: "exe",
            pool: "pool",
            job: "job",
            routes: Some(Path::new("routes")),
            source: Path::new("private-path"),
        };
        let first = state("run-a", &"c".repeat(32));
        let summary = estimate(&first).unwrap();
        assert_eq!(
            (
                summary.files,
                summary.logical_bytes,
                summary.upload_files,
                summary.upload_bytes
            ),
            (3, 7, 1, 2)
        );
        let token = |s: &Selection<'_>, st: &run::State, previous: &str, policy: &str| {
            s.token(123, policy, Some(previous), st, &estimate(st).unwrap())
                .unwrap()
        };
        let expected = token(&selection, &first, "last", "policy");
        assert!(!expected.contains("private-path"));
        let mut second = state("run-b", &"c".repeat(32));
        assert_eq!(expected, token(&selection, &second, "last", "policy"));
        assert_ne!(
            expected,
            token(
                &selection,
                &state("run-b", &"d".repeat(32)),
                "last",
                "policy"
            )
        );
        assert_ne!(expected, token(&selection, &first, "other", "policy"));
        assert_ne!(expected, token(&selection, &first, "last", "changed"));
        second.tree_hash.push('x');
        assert_ne!(expected, token(&selection, &second, "last", "policy"));
        second.tree_hash.pop();
        second.source_identity.1 += 1;
        assert_ne!(expected, token(&selection, &second, "last", "policy"));
        for changed in [
            Selection {
                profile_id: (1, 3),
                ..selection
            },
            Selection {
                pool: "other",
                ..selection
            },
            Selection {
                job: "other",
                ..selection
            },
            Selection {
                source: Path::new("other"),
                ..selection
            },
            Selection {
                routes: None,
                ..selection
            },
            Selection {
                rclone: "other",
                ..selection
            },
        ] {
            assert_ne!(expected, token(&changed, &first, "last", "policy"));
        }
    }
}
