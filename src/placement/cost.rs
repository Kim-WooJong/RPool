//! Advisory cost plans and explicit opt-in tie breaking for a new CLI put.
mod compare;
mod pricing;
#[cfg(test)]
mod tests;

use crate::models::shard_size::{shard_bytes, shard_size_for};
use crate::prelude::*;
use crate::storage::admin::budget::BudgetSnapshot;
use crate::storage::admin::{BackendAdmin, RcloneAdmin};
use anyhow::ensure;
use pricing::Prices;

#[derive(clap::Args, Debug)]
pub(crate) struct Args {
    /// Explicit put destination, in the original order. Repeat per remote.
    #[arg(long = "remote", required = true)]
    remotes: Vec<String>,
    /// Local price/workload JSON. See docs/COST_PLACEMENT.md.
    #[arg(long)]
    prices: PathBuf,
    /// Size of one proposed new file; no source file is opened.
    #[arg(long)]
    source_bytes: u64,
    /// Maximum plaintext shard size, as in put.
    #[arg(long)]
    shard_mib: u64,
    #[arg(long)]
    data_shards: usize,
    #[arg(long)]
    parity_shards: usize,
    /// Protected policy to preserve, not a choice made by price.
    #[arg(long, value_enum)]
    placement: Policy,
}

#[derive(clap::ValueEnum, Copy, Clone, Debug)]
enum Policy {
    FreeRatio,
    Resilient,
}

/// Use the put layout including small-file shard reduction. Bound allocation
/// before calling physical_specs, which can otherwise reserve billions of slots.
fn shape(args: &Args) -> Result<(u64, Vec<PhysicalSpec>)> {
    let (k, m) = (args.data_shards, args.parity_shards);
    ensure!(
        args.source_bytes > 0,
        "coded uploads require a nonempty file"
    );
    k.checked_add(m).context("coding width overflow")?;
    crate::erasure::validate_rs_counts(k, m)?;
    let max = shard_bytes(args.shard_mib)?.get();
    let shard = shard_size_for(args.source_bytes, max, k, m);
    let data = args.source_bytes.div_ceil(shard);
    let count = data
        .div_ceil(k as u64)
        .checked_mul(m as u64)
        .and_then(|p| p.checked_add(data))
        .context("shard count overflow")?;
    ensure!(
        count <= 100_000,
        "cost-plan supports at most 100000 physical shards"
    );
    let coding = Coding {
        algorithm: RS_ALGORITHM.to_owned(),
        stripe_size: EC_STRIPE_SIZE,
        data_shards: k,
        parity_shards: m,
    };
    Ok((
        shard,
        crate::planning::physical_specs(args.source_bytes, shard, Some(&coding))?,
    ))
}

/// Work on the exact same ordered budget snapshot for the reference and all
/// trials. Translate the winning slots back to the original destination order
/// so a saved plan stays authoritative even if prices later change.
pub(crate) fn assign_new(
    rclone: &str, original: &[String], remotes: &[String], prices: &Path,
    specs: &[PhysicalSpec], policy: Placement, parity: usize,
) -> Result<Vec<usize>> {
    ensure!((2..=32).contains(&remotes.len()) && specs.len() <= 100_000,
        "priced upload requires 2–32 destinations and at most 100000 physical shards");
    ensure!(crate::remote_root::apply_remote_roots(original.to_vec())? == remotes
        && remotes.iter().collect::<BTreeSet<_>>().len() == remotes.len(),
        "remote roots changed or duplicated before pricing");
    let prices = Prices::load(prices)?;
    let rates = prices.ordered(original)?;
    let admin = RcloneAdmin::inherited(rclone);
    let catalog = admin.catalog()?;
    let snapshot = BudgetSnapshot::query(&admin, &catalog, remotes);
    ensure!(snapshot.rejected.is_empty() && snapshot.targets.iter().map(|t| &t.remote).eq(remotes),
        "incomplete capacity evidence for priced upload");
    let report = compare::plans(&snapshot, specs, policy, parity, &prices.workload, rates)?;
    let mut labels: Vec<usize> = (0..remotes.len()).collect();
    if let Some([a,b]) = report.options[report.best].swap {
        labels.swap(a - 1, b - 1);
    }
    eprintln!("[cost] protected alternatives={} selected={}", report.options.len(),report.best);
    Ok(report.route.into_iter().map(|slot| labels[slot]).collect())
}

pub(crate) fn run(rclone: &str, args: Args) -> Result<()> {
    ensure!(
        (2..=32).contains(&args.remotes.len()),
        "supply 2 to 32 remotes"
    );
    let prices = Prices::load(&args.prices)?;
    let rates = prices.ordered(&args.remotes)?;
    let (shard, specs) = shape(&args)?;
    let policy = match args.placement {
        Policy::FreeRatio => Placement::FreeRatio,
        Policy::Resilient => Placement::Resilient,
    };
    let remotes = crate::remote_root::apply_remote_roots(args.remotes.clone())?;
    ensure!(
        remotes.iter().collect::<BTreeSet<_>>().len() == remotes.len(),
        "duplicate destination after applying remote roots"
    );
    let admin = RcloneAdmin::inherited(rclone);
    for remote in &remotes {
        admin.ensure_encrypted(remote)?;
    }
    let catalog = admin.catalog()?;
    let snapshot = BudgetSnapshot::query(&admin, &catalog, &remotes);
    ensure!(
        snapshot.rejected.is_empty() && snapshot.targets.iter().map(|t| &t.remote).eq(&remotes),
        "incomplete or reordered quota snapshot; cannot compare prices"
    );
    let report = compare::plans(
        &snapshot,
        &specs,
        policy,
        args.parity_shards,
        &prices.workload,
        rates,
    )?;
    let mut recommended = args.remotes.clone();
    if let Some([a, b]) = report.options[report.best].swap {
        recommended.swap(a - 1, b - 1);
    }
    let output = serde_json::json!({
        "mode": "read-only",
        "placement": policy,
        "source_bytes": args.source_bytes,
        "shard_mib": args.shard_mib,
        "effective_shard_bytes": shard,
        "data_shards": args.data_shards,
        "parity_shards": args.parity_shards,
        "workload": prices.workload,
        "micros_denominator": pricing::DENOMINATOR as u64,
        "original_remotes": args.remotes,
        "recommended_remotes": recommended,
        "comparison": report,
    });
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &output)?;
    writeln!(stdout)?;
    Ok(())
}
