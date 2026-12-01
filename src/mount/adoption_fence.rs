//! Mount-side guard of drive adoption (pool change migration, phase 3).
//!
//! - Opening a NEW pool-sync workspace of a pool whose drive was adopted
//!   initializes it on the adopted epoch, so a PC without the old workspace
//!   opens the migrated drive directly.
//! - Manually mounting a workspace on a superseded generation switches it first, as
//!   `pool migrate adopt --workspace` would (`adoption_workspace::switch`:
//!   the old workspace becomes a sibling backup, local-only writes are
//!   exported into it), then opens a new workspace on the adopted epoch.
//!   Login mounts and other openers still refuse it with that command.
//! - While a migration has frozen the workspace's generation, a mount may run
//!   but every publication (`VirtualDrive::sync`) is refused: changes stay in
//!   the local spool. Publication re-checks at most every [`CHECK_INTERVAL`];
//!   adoption waits longer than that after the freeze
//!   (`drive_adopt::SETTLE_SECONDS`), so nothing is published to the source
//!   generation after it was read for adoption.
use super::virtual_drive::VirtualDrive;
use crate::migration::drive_generations::{fence, fresh_workspace, Fence, Known};
use crate::migration::drive_model::GenerationRef;
use crate::prelude::*;
use std::time::{Duration, Instant};

/// Longest time a publishing mount relies on its last fence check.
pub(crate) const CHECK_INTERVAL: Duration = Duration::from_secs(120);

/// The drive generation a workspace is bound to (None: no binding yet, or
/// not a pool-sync workspace).
pub(crate) fn workspace_generation(root: &Path) -> Result<Option<GenerationRef>> {
    let path = root.join("virtual.json");
    if !path.exists() {
        return Ok(None);
    }
    #[derive(Deserialize)]
    struct Binding {
        version: u32,
        #[serde(default)]
        epoch: Option<String>,
    }
    let binding: Binding = crate::utils::read_json(&path)?;
    Ok(
        (binding.version == super::virtual_drive::FORMAT_VERSION).then_some(GenerationRef {
            epoch: binding.epoch,
        }),
    )
}

/// Before a pool-sync mount opens `workspace`: `Some(epoch)` when a new
/// workspace must be initialized on an adopted epoch; an error for a
/// workspace on a superseded generation.
pub(crate) fn before_open(
    rclone: &str,
    pool: &str,
    workspace: &Path,
    login_mount: bool,
) -> Result<Option<String>> {
    let known = crate::migration::drive_journal::known(rclone, pool)
        .context("cannot check this pool's migrations before mounting; local data is retained")?;
    if login_mount {
        open_existing_at_login(workspace, &known, pool)?;
        return Ok(None);
    }
    switch_then_decide(rclone, workspace, &known, pool)
}

/// A desktop login never initializes or replaces a workspace for a migration.
fn open_existing_at_login(workspace: &Path, known: &Known, pool: &str) -> Result<()> {
    let generation = workspace_generation(workspace)?
        .context("Login mount needs an existing workspace binding; mount manually first")?;
    open_decision(Some(generation), known, pool)
        .context("Login mount cannot switch a migrated workspace; mount manually first")?;
    Ok(())
}

/// [`before_open`] once the migrations are `known`: switches a workspace on
/// a superseded generation (see the module docs), then decides how to open.
pub(crate) fn switch_then_decide(
    rclone: &str,
    workspace: &Path,
    known: &Known,
    pool: &str,
) -> Result<Option<String>> {
    let mut generation = workspace_generation(workspace)?;
    if let Some(Fence::Superseded(adoption)) = generation.as_ref().map(|g| fence(g, known)) {
        println!(
            "Pool migration {} moved this drive to a new layout: switching this workspace automatically (the old one is kept as a backup)",
            adoption.migration_id
        );
        if let Some(switched) =
            super::adoption_workspace::switch_locked(rclone, workspace, &adoption)?
        {
            println!(
                "Previous workspace kept as {} (delete it later in Drive > Maintenance > Workspace backups, or with `rpool drive backups`)",
                switched.backup.display()
            );
            for change in &switched.local_only {
                eprintln!("[warning] only on this PC, not in the migrated drive: {change}");
            }
            if !switched.exported.is_empty() {
                eprintln!(
                    "[warning] {} local-only file(s) exported to {}; copy them into the drive after it is mounted (each has a .json receipt naming its drive path)",
                    switched.exported.len(),
                    switched.backup.join("recovered-writes").display()
                );
            }
        }
        generation = workspace_generation(workspace)?;
    }
    open_decision(generation, known, pool)
}

/// Decides how to open a workspace bound to `generation`: a fresh workspace (`None`) may get
/// the adopted epoch to initialize on; a superseded one is refused; a frozen one only warns.
/// Pure part of [`before_open`], tested directly.
pub(crate) fn open_decision(
    generation: Option<GenerationRef>,
    known: &Known,
    pool: &str,
) -> Result<Option<String>> {
    let Some(generation) = generation else {
        return Ok(fresh_workspace(known).map(|adoption| {
            println!(
                "Drive adopted by pool migration {}: this new workspace opens the migrated drive (epoch {})",
                adoption.migration_id,
                &adoption.epoch[..12]
            );
            adoption.epoch.clone()
        }));
    };
    let decision = fence(&generation, known);
    match (&decision, decision.message(pool)) {
        (Fence::Superseded(_), Some(message)) => bail!("{message}"),
        (Fence::Frozen(_), Some(message)) => eprintln!("[warning] {message}"),
        _ => {}
    }
    Ok(None)
}

/// "Apply pool changes" from a workspace whose generation a pool migration
/// froze or replaced would fork the drive into a private epoch: refused.
pub(crate) fn check_transition_source(rclone: &str, pool: &str, workspace: &Path) -> Result<()> {
    let Some(generation) = workspace_generation(workspace)? else {
        return Ok(());
    };
    let known = crate::migration::drive_journal::known(rclone, pool)
        .context("cannot check this pool's migrations before applying pool changes")?;
    match fence(&generation, &known).message(pool) {
        Some(message) => bail!("apply pool changes refused: {message}"),
        None => Ok(()),
    }
}

/// The last observed fence decision. Arc identity also distinguishes two
/// observations committed by overlapping scans, regardless of start order.
struct Observation {
    started: Instant,
    refusal: Option<String>,
}
impl Observation {
    fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) < CHECK_INTERVAL
    }
}

type Checks = BTreeMap<PathBuf, Arc<Observation>>;
/// Process-wide cache of [`Checks`].
fn checks() -> &'static Mutex<Checks> {
    static CHECKS: std::sync::OnceLock<Mutex<Checks>> = std::sync::OnceLock::new();
    CHECKS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Refuses publication from a workspace whose generation is frozen or
/// superseded. Drives without a pool-sync binding are not affected.
pub(crate) fn check_publish(drive: &VirtualDrive) -> Result<()> {
    if drive.pool_sync_roots.is_empty() {
        return Ok(());
    }
    let Some(generation) = workspace_generation(&drive.root)? else {
        return Ok(());
    };
    check_cached(&drive.root, Instant::now(), || {
        let known = crate::migration::drive_journal::known(&drive.rclone, &drive.pool)?;
        Ok(fence(&generation, &known).message(&drive.pool))
    })
}

/// The final check inside the reclamation locks is local-only. The caller
/// can refresh a missing or expired observation with `check_publish` outside
/// those locks; an absent, expired or refusing observation never allows unlink.
pub(super) fn permits_spool_reclaim(drive: &VirtualDrive) -> bool {
    drive.pool_sync_roots.is_empty()
        || observed(&drive.root)
            .is_some_and(|entry| entry.refusal.is_none() && entry.fresh(Instant::now()))
}

fn observed(root: &Path) -> Option<Arc<Observation>> {
    checks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(root)
        .cloned()
}

/// [`check_publish`] over an injectable check, cached for [`CHECK_INTERVAL`].
pub(crate) fn check_cached(
    root: &Path,
    now: Instant,
    check: impl FnOnce() -> Result<Option<String>>,
) -> Result<()> {
    let before = observed(root);
    if let Some(entry) = before.as_ref().filter(|entry| entry.fresh(now)) {
        return publish_decision(entry.refusal.as_deref());
    }
    let refusal = check().context(
        "cannot check this pool's migrations before publishing; changes stay local and are retried",
    )?;
    let mut cache = checks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if refusal.is_none() {
        if let Some(current) = cache.get(root) {
            let updated = before.as_ref().is_none_or(|old| !Arc::ptr_eq(old, current));
            // Never erase a refusal committed while our lookup ran. Start
            // timestamps alone do not determine which scan saw a freeze.
            if updated && (current.refusal.is_some() || current.started >= now) {
                return publish_decision(current.refusal.as_deref());
            }
        }
    }
    let entry = Arc::new(Observation {
        started: now,
        refusal,
    });
    cache.insert(root.to_owned(), entry.clone());
    publish_decision(entry.refusal.as_deref())
}

fn publish_decision(refusal: Option<&str>) -> Result<()> {
    match refusal {
        Some(message) => bail!("not published: {message}"),
        None => Ok(()),
    }
}

#[cfg(test)]
pub(super) fn expire_cached_for_test(root: &Path) {
    let mut cache = checks().lock().unwrap();
    let entry = cache.get_mut(root).unwrap();
    *entry = Arc::new(Observation {
        started: Instant::now() - CHECK_INTERVAL,
        refusal: entry.refusal.clone(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration::drive_model::{DriveAdoption, DriveFreeze};

    fn adoption(source: GenerationRef, epoch: &str, ts: u64) -> DriveAdoption {
        DriveAdoption {
            version: 1,
            migration_id: format!("m-{epoch}"),
            source,
            epoch: epoch.repeat(64),
            files: 1,
            dropped: vec![],
            pc_id: "pc".into(),
            ts_unix: ts,
        }
    }
    fn original() -> GenerationRef {
        GenerationRef { epoch: None }
    }

    #[test]
    fn a_late_success_does_not_clear_a_concurrent_refusal_in_either_start_order() {
        let now = Instant::now();
        for other_start in [now - Duration::from_secs(1), now + Duration::from_secs(1)] {
            let dir = tempfile::tempdir().unwrap();
            let result = check_cached(dir.path(), now, || {
                check_cached(dir.path(), other_start, || Ok(Some("frozen".into()))).unwrap_err();
                Ok(None)
            });
            assert!(result.unwrap_err().to_string().contains("frozen"));
            assert_eq!(
                observed(dir.path()).unwrap().refusal.as_deref(),
                Some("frozen")
            );
        }
    }

    #[test]
    fn a_fresh_scan_can_clear_an_expired_refusal_if_no_refusal_arrives_during_it() {
        let dir = tempfile::tempdir().unwrap();
        let now = Instant::now();
        check_cached(dir.path(), now - CHECK_INTERVAL, || {
            Ok(Some("frozen".into()))
        })
        .unwrap_err();
        check_cached(dir.path(), now, || Ok(None)).unwrap();
        assert!(observed(dir.path()).unwrap().refusal.is_none());
    }

    #[test]
    fn fresh_workspace_opens_the_adopted_epoch_and_old_one_is_refused() {
        let mut known = Known::default();
        assert_eq!(open_decision(None, &known, "p").unwrap(), None);
        known.adoptions.push(adoption(original(), "a", 10));
        assert_eq!(
            open_decision(None, &known, "p").unwrap(),
            Some("a".repeat(64))
        );
        let error = open_decision(Some(original()), &known, "p")
            .unwrap_err()
            .to_string();
        assert!(error.contains("pool migrate adopt p --id m-a"), "{error}");
        // The adopted generation itself mounts normally.
        let adopted = GenerationRef {
            epoch: Some("a".repeat(64)),
        };
        assert_eq!(open_decision(Some(adopted), &known, "p").unwrap(), None);
    }

    #[test]
    fn login_mount_never_initializes_or_switches_a_migrated_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let mut known = Known::default();
        known.adoptions.push(adoption(original(), "a", 10));
        assert!(open_existing_at_login(&workspace, &known, "p").is_err());
        assert!(!workspace.exists());

        fs::create_dir(&workspace).unwrap();
        let binding = workspace.join("virtual.json");
        let original = serde_json::to_vec(&serde_json::json!({
            "version": super::super::virtual_drive::FORMAT_VERSION,
            "pool": "p"
        }))
        .unwrap();
        fs::write(&binding, &original).unwrap();
        let error = open_existing_at_login(&workspace, &known, "p").unwrap_err();
        assert!(error.to_string().contains("mount manually"));
        assert_eq!(fs::read(&binding).unwrap(), original);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        crate::mount::namespace::durable_json(
            &binding,
            &serde_json::json!({
                "version": super::super::virtual_drive::FORMAT_VERSION,
                "pool": "p",
                "epoch": "a".repeat(64)
            }),
        )
        .unwrap();
        open_existing_at_login(&workspace, &known, "p").unwrap();
    }

    #[test]
    fn chained_adoptions_open_the_newest_and_frozen_workspaces_still_mount() {
        let mut known = Known::default();
        known.adoptions.push(adoption(original(), "a", 10));
        let a = GenerationRef {
            epoch: Some("a".repeat(64)),
        };
        known.adoptions.push(adoption(a.clone(), "b", 20));
        assert_eq!(
            open_decision(None, &known, "p").unwrap(),
            Some("b".repeat(64))
        );
        assert!(open_decision(Some(a.clone()), &known, "p").is_err());
        let b = GenerationRef {
            epoch: Some("b".repeat(64)),
        };
        known.freezes.push(DriveFreeze {
            version: 1,
            migration_id: "m3".into(),
            source: b.clone(),
            epoch: "c".repeat(64),
            pc_id: "pc".into(),
            ts_unix: 30,
        });
        assert_eq!(open_decision(Some(b), &known, "p").unwrap(), None);
    }

    #[test]
    fn publication_check_is_cached_and_refusals_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        let start = Instant::now();
        let calls = std::cell::Cell::new(0);
        let ok = || {
            calls.set(calls.get() + 1);
            Ok(None)
        };
        check_cached(&root, start, ok).unwrap();
        check_cached(&root, start + Duration::from_secs(5), || {
            calls.set(calls.get() + 1);
            Ok(Some("frozen".into()))
        })
        .unwrap();
        assert_eq!(
            calls.get(),
            1,
            "within the interval the last answer is reused"
        );
        let later = start + CHECK_INTERVAL + Duration::from_secs(1);
        let error = check_cached(&root, later, || Ok(Some("frozen by m1".into()))).unwrap_err();
        assert!(error.to_string().contains("frozen by m1"));
        // Still refused from the cache, and a failing check also refuses.
        assert!(check_cached(&root, later, || Ok(None)).is_err());
        let other = dir.path().join("other");
        assert!(check_cached(&other, later, || bail!("offline")).is_err());
    }

    #[test]
    fn binding_generation_is_read_from_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(workspace_generation(dir.path()).unwrap(), None);
        fs::write(
            dir.path().join("virtual.json"),
            format!(r#"{{"version":6,"pool":"p","epoch":"{}"}}"#, "e".repeat(64)),
        )
        .unwrap();
        assert_eq!(
            workspace_generation(dir.path()).unwrap(),
            Some(GenerationRef {
                epoch: Some("e".repeat(64)),
            })
        );
        fs::write(dir.path().join("virtual.json"), r#"{"version":7}"#).unwrap();
        assert_eq!(workspace_generation(dir.path()).unwrap(), None);
    }
}
