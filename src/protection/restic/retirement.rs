//! Explicitly retire one unsubmitted plan. No credential or provider access.
use super::{Problem, POOL_WRITES};
use crate::backup::transfer;
use crate::mount::offline::inspection as safe;
use std::path::PathBuf;

/// Requires the original publisher profile and the exact original ticket.
#[derive(clap::Args)]
pub(crate) struct Options {
    /// Original local repository, not a recovered copy.
    #[arg(long)]
    repo: PathBuf,
    /// Exact named pool.
    #[arg(long)]
    pool: String,
    /// Full retained plan ticket.
    #[arg(long)]
    ticket: String,
    /// I verified that this plan was never sent and want a fresh plan later.
    #[arg(long)]
    confirm_retire: bool,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RetirePlan([private])")
    }
}

/// Use the same repository and transfer locks as normal dispatch, in order.
pub(crate) fn run(o: Options) -> anyhow::Result<()> {
    if !POOL_WRITES {
        return Err(Problem::Disabled.into());
    }
    if !o.confirm_retire {
        return Err(Problem::Consent.into());
    }
    transfer::describe_for_pool(&o.ticket, &o.pool).map_err(|_| Problem::Consent)?;
    safe::plain(&o.repo).map_err(|_| Problem::Path)?;
    let root = safe::directory(&o.repo).map_err(|_| Problem::Path)?;
    safe::owner_only(root.directory(), true).map_err(|_| Problem::Path)?;
    let lock = safe::file(&root, "config")
        .map_err(|_| Problem::Path)?
        .ok_or(Problem::Path)?;
    lock.try_lock().map_err(|_| Problem::Busy)?;
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Busy)?;
    transfer::retire(&root, &o.pool, &o.ticket).map_err(|_| Problem::Transfer)?;
    println!("{{\"operation\":\"retired-before-dispatch\",\"delivered\":false}}");
    Ok(())
}
