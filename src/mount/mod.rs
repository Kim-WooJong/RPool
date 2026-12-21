//! Mounted virtual drive and everything behind it: pool-sync metadata (v6
//! events, checkpoints, compaction), the shard cache, local spool, upload
//! workers, OS frontends (WinFsp / FUSE / macFUSE / WebDAV), pool transitions
//! and account recovery. Entry point: `run` for `rpool mount`.

mod account_recovery;
pub(crate) mod adapter;
pub(crate) mod additional_workspaces;
pub(crate) mod adoption_fence;
pub(crate) mod adoption_workspace;
mod app_workspace;
pub(crate) mod cache_recovery;
pub(crate) mod capacity;
pub(crate) mod capacity_balance;
pub(crate) mod crash;
mod dav;
pub(crate) mod file_times;
/// Logical file identity is a separate projection, not an archive hash.
pub(crate) mod file_identity;
/// Additional immutable move evidence for legacy-compatible file events.
pub(crate) mod file_moves;
pub(crate) mod drive_generation_read;
pub(crate) mod drive_generation_write;
pub(crate) mod drive_references;
mod frontend;
pub(crate) mod fs_core;
#[cfg(target_os = "macos")]
pub(crate) use frontend::{macfuse_diagnostics, macfuse_installed};
#[cfg(test)]
mod add_accounts_tests;
pub(crate) mod folders;
pub(crate) mod history_bridge;
mod incremental;
pub(crate) mod version_reuse;
pub(crate) mod offline;
pub(crate) mod layout_refresh;
mod lifecycle;
mod maintenance;
pub(crate) mod metadata_backfill;
pub(crate) mod metadata_browse;
mod metadata_cache;
pub(crate) mod metadata_checkpoint;
pub(crate) mod metadata_checkpoint_model;
pub(crate) mod metadata_compaction;
mod metadata_dir;
pub(crate) mod metadata_limits;
pub(crate) mod metadata_pool;
#[cfg(test)]
mod metadata_tests;
pub(crate) mod move_lineage;
/// Isolated compatibility experiment. Never compiled into the shipped reader.
#[cfg(test)]
mod move_bundle_lab;
pub(crate) mod namespace;
mod native_ancestry;
mod path_projection;
pub(crate) mod peer_projection;
pub(crate) mod pool_sync;
mod pool_transition;
pub(crate) mod rclone_import;
pub(crate) mod shard_cache;
mod shared_model;
pub(crate) mod shutdown_signal;
mod spool;
pub(crate) mod workspace_backups;
/// A drive namespace event, whose content manifests the provider storage
/// manager reads (`provider::storage::observe`).
pub(crate) use shared_model::Event as DriveEvent;
/// A pack member's position, used by drive migration (`migration::drive_model`).
pub(crate) use shared_model::PackSlice;
/// Synthetic metadata for read-only listing tests outside `mount`.
#[cfg(test)]
pub(crate) use shared_model::{Content as TestContent, Event as TestEvent};
mod publisher;
pub(crate) mod shared_transport;
mod upload;
mod upload_worker;
/// The mounted drive itself (`VirtualDrive`): open/read/write/rename,
/// upload queue and rounds, pool sync, capacity and recovery.
pub(crate) mod virtual_drive;

use anyhow::Result;

/// `rpool mount`: the virtual drive with automatic pool sync (v6), or one of
/// its offline actions (pool change, account recovery, import, sync-only...).
pub(crate) fn run(rclone: &str, args: crate::cli::MountArgs) -> Result<()> {
    args.check_mount_safety()?;
    if args.recovery_reprocess_plan.is_some()
        && args.account_recovery_from.is_none()
        && !args.apply_pool_changes
    {
        anyhow::bail!("Reprocess plan requires account recovery or --apply-pool-changes");
    }
    if !args.recovery_skip_remote.is_empty() && args.account_recovery_from.is_none() {
        // clap cannot enforce this `requires` against the conflicting modes.
        anyhow::bail!("--recovery-skip-remote requires --account-recovery-from");
    }
    // Authenticate and start watching the GUI pipe before acquiring locks or
    // beginning workspace/migration discovery. No frontend is selected here.
    let app = args
        .app_workspace
        .as_deref()
        .map(|path| app_workspace::Session::start(path, &args.workspace))
        .transpose()?;
    if args.apply_pool_changes {
        let config = crate::config::app_config_dir()?;
        let _additional_gate =
            crate::login_mount::additional_mount_gate(&config, &args.pool, true)?;
        let _additional_workspaces =
            additional_workspaces::protect_inactive(&config, &args.pool, Some(&args.workspace))?;
        if additional_workspaces::is_tracked(&config, &args.pool, &args.workspace)? {
            additional_workspaces::remember(&config, &args.pool, &args.workspace)?;
        }
        return pool_transition::run(rclone, &args);
    }
    let config = crate::config::app_config_dir()?;
    let _additional_gate = if args.additional_gui_mount || app.is_some() {
        Some(crate::login_mount::additional_mount_gate(
            &config, &args.pool, false,
        )?)
    } else {
        None
    };
    // Manual mounts can coexist across different workspaces. An automatic
    // mount or app-only session excludes all peers for its lifetime.
    let _login_gate = if app.is_some()
        || (args.mountpoint.is_some()
            && !args.sync_only
            && !args.capacity_only
            && !args.cleanup_cache
            && !args.recover_spool)
    {
        Some(crate::login_mount::pool_gate(
            &config,
            &args.pool,
            args.login_mount || app.is_some(),
        )?)
    } else {
        None
    };
    if args.login_mount && !args.workspace.is_dir() {
        anyhow::bail!("Login mount cannot create a workspace");
    }
    let _transition_lock = pool_transition::lock_workspace_transition(&args.workspace)?;
    let tracked = args.additional_gui_mount
        || additional_workspaces::is_tracked(&config, &args.pool, &args.workspace)?;
    // Check under the workspace lock: an extra run might have registered this
    // workspace since the command began. Both lock acquisitions are nonblocking.
    let _reopen_gate = if tracked && !args.additional_gui_mount && app.is_none() {
        Some(crate::login_mount::additional_mount_gate(
            &config, &args.pool, false,
        )?)
    } else {
        None
    };
    if args.login_mount {
        crate::login_mount::authorize(&args, rclone)?;
    }
    pool_transition::assert_no_incomplete_transition(&args.workspace)?;
    if args.account_recovery_from.is_some() {
        return account_recovery::run(rclone, &args);
    }
    if app.is_none() {
        crate::storage::admin::domains::update(&args.capacity_domain, &args.failure_domain)?;
    }
    let target = tracked.then(|| (args.pool.clone(), args.workspace.clone()));
    let result = virtual_drive::run(
        rclone,
        args,
        tracked.then_some(config.as_path()),
        app.as_ref(),
    );
    if result.is_ok() {
        if let Some((pool, workspace)) = target {
            match additional_workspaces::settle(&config, &pool, &workspace) {
                Ok(()) => println!("Additional workspace checked: no unprotected local changes; safe to retire this workspace."),
                Err(error) => eprintln!("Additional workspace still protects local data; cleanup is deferred: {error:#}"),
            }
        }
    }
    result
}

#[cfg(test)]
mod native_sync_tests;
#[cfg(test)]
mod virtual_tests;
