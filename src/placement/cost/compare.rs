//! Compare the original order with single exchanges of equivalent targets.
//! A cheaper order is never an input to the placement algorithm.
use super::pricing::{Rate, Usage, Workload, DENOMINATOR};
use crate::models::shard_size::{crypt_size, MIB};
use crate::placement::assign_with_budget;
use crate::prelude::*;
use crate::storage::admin::budget::{BudgetSnapshot, TargetBudget};
use anyhow::ensure;

#[derive(Serialize)]
pub(super) struct Report {
    /// Physical slot order before applying the chosen exchange to original labels.
    #[serde(skip)]
    pub(super) route: Vec<usize>,
    slots: Vec<Usage>,
    pub(super) options: Vec<OptionCost>,
    pub(super) best: usize,
}

#[derive(Serialize)]
pub(super) struct OptionCost {
    /// One-based original --remote positions (not target indexes from another snapshot).
    pub(super) swap: Option<[usize; 2]>,
    numerator: String,
    micros_ceil: String,
}

impl OptionCost {
    fn new(swap: Option<[usize; 2]>, score: u128) -> Self {
        Self {
            swap,
            numerator: score.to_string(),
            micros_ceil: score.div_ceil(DENOMINATOR).to_string(),
        }
    }
}

/// Swapping the two labels must preserve each equivalence relation on slot
/// positions, not merely the number of unique groups. A shared quota may
/// move only as a whole; two aliases never turn into two independent budgets.
fn interchangeable(targets: &[TargetBudget], a: usize, b: usize) -> bool {
    let (x, y) = (&targets[a], &targets[b]);
    x.free == y.free
        && x.total == y.total
        && x.shard_cap == y.shard_cap
        && targets.iter().enumerate().all(|(i, t)| {
            i == a
                || i == b
                || ((x.capacity_domain == t.capacity_domain)
                    == (y.capacity_domain == t.capacity_domain)
                    && (x.failure_domain == t.failure_domain)
                        == (y.failure_domain == t.failure_domain)
                    && (x.backing == t.backing) == (y.backing == t.backing))
        })
}

/// Enforce the strict declared-outage bound even on FreeRatio, whose usual
/// even-share fallback is not proof of single-outage safety. Recheck the
/// shared quota using encrypted sizes, a stricter bound than plain placement.
fn usage(
    snapshot: &BudgetSnapshot,
    specs: &[PhysicalSpec],
    route: &[usize],
    m: usize,
) -> Result<Vec<Usage>> {
    ensure!(route.len() == specs.len(), "incomplete placement");
    let mut slots = vec![Usage::default(); snapshot.targets.len()];
    let mut budgets = snapshot.budgets();
    let mut start = 0;
    for group in specs.chunk_by(|a, b| a.group == b.group) {
        ensure!(group.len() > m, "invalid coded group");
        let mut outages = BTreeMap::<&str, usize>::new();
        for (offset, spec) in group.iter().enumerate() {
            let i = route[start + offset];
            let target = snapshot.targets.get(i).context("invalid placement index")?;
            let domain = target
                .failure_domain
                .as_deref()
                .context("missing outage domain")?;
            let count = outages.entry(domain).or_default();
            *count += 1;
            ensure!(
                *count <= m,
                "group {} exceeds the declared outage bound",
                spec.group
            );
            // crypt_size's header and tag arithmetic is safe for the validated put range.
            ensure!(
                (1..=MAX_SHARD_MIB * MIB).contains(&spec.size),
                "invalid shard size"
            );
            let bytes = crypt_size(spec.size);
            let free = budgets
                .get_mut(&target.capacity_domain)
                .context("missing capacity domain")?;
            *free = free
                .checked_sub(bytes)
                .context("encrypted shards exceed shared quota")?;
            let slot = &mut slots[i];
            slot.stored_bytes = slot
                .stored_bytes
                .checked_add(bytes)
                .context("storage size overflow")?;
            // physical_specs emits data first, then exactly M parity objects even in the tail group.
            if offset < group.len() - m {
                slot.data_bytes = slot
                    .data_bytes
                    .checked_add(bytes)
                    .context("read size overflow")?;
                slot.data_objects = slot
                    .data_objects
                    .checked_add(1)
                    .context("object count overflow")?;
            }
        }
        start += group.len();
    }
    Ok(slots)
}

pub(super) fn plans(
    snapshot: &BudgetSnapshot,
    specs: &[PhysicalSpec],
    policy: Placement,
    m: usize,
    workload: &Workload,
    mut rates: Vec<&Rate>,
) -> Result<Report> {
    let targets = &snapshot.targets;
    ensure!(
        matches!(policy, Placement::FreeRatio | Placement::Resilient) && m > 0 && !specs.is_empty(),
        "cost-plan requires protected coded placement"
    );
    ensure!(
        snapshot.rejected.is_empty()
            && (2..=32).contains(&targets.len())
            && targets.iter().all(|t| {
                t.declared && t.failure_domain.as_ref().is_some_and(|d| !d.is_empty())
            }),
        "declare every capacity and outage domain before cost-plan"
    );
    let mut pairs = Vec::new();
    for a in 0..targets.len() {
        for b in a + 1..targets.len() {
            if interchangeable(targets, a, b) {
                pairs.push((a, b));
            }
        }
    }
    let work = specs
        .len()
        .checked_mul(targets.len())
        .and_then(|n| n.checked_mul(1 + pairs.len()))
        .context("plan size overflow")?;
    ensure!(
        work <= 32_000_000,
        "too many target/shard comparisons for cost-plan"
    );
    let route = assign_with_budget(snapshot, specs, policy, Some(m))?;
    let slots = usage(snapshot, specs, &route, m)?;
    let mut lowest = workload.score(&slots, &rates)?;
    let mut options = vec![OptionCost::new(None, lowest)];
    let mut best = 0;
    for (a, b) in pairs {
        let mut trial = snapshot.clone();
        trial.targets.swap(a, b);
        // In particular, Resilient hashes the ordered remotes into its seed.
        // A structural tie alone does NOT prove it will pick the same slots.
        let Ok(next) = assign_with_budget(&trial, specs, policy, Some(m)) else {
            continue;
        };
        if next != route {
            continue;
        }
        // The exact same slot trace plus isomorphic domains and equal quotas
        // preserves every group's counts, utilization and remaining capacity.
        rates.swap(a, b);
        let score = workload.score(&slots, &rates)?;
        rates.swap(a, b);
        if score < lowest {
            lowest = score;
            best = options.len();
        }
        options.push(OptionCost::new(Some([a + 1, b + 1]), score));
    }
    Ok(Report {
        route,
        slots,
        options,
        best,
    })
}
