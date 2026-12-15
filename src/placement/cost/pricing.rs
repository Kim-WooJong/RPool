//! Price one placement without intermediate rounding. All rates use the same
//! user-selected currency, in millionths. No provider defaults or rate fetches.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;

const GIB: u128 = 1 << 30;
pub(super) const DENOMINATOR: u128 = GIB * 1000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Prices {
    pub(super) workload: Workload,
    rates: Vec<Rate>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Workload {
    months: u64,
    full_reads: u64,
    extra_lookups_per_data_shard: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rate {
    remote: String,
    storage_micros_per_gib_month: u64,
    egress_micros_per_gib: u64,
    lookup_micros_per_1000: u64,
}

/// Encrypted object sizes. A full read normally fetches data, not parity.
#[derive(Default, Clone, Serialize)]
pub(super) struct Usage {
    pub(super) stored_bytes: u64,
    pub(super) data_bytes: u64,
    pub(super) data_objects: u64,
}

impl Prices {
    pub(super) fn load(path: &Path) -> Result<Self> {
        const LIMIT: u64 = 256 * 1024;
        let file = File::open(path).context("cannot open local price file")?;
        ensure!(file.metadata()?.is_file(), "expected a regular price file");
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= LIMIT, "price file exceeds 256 KiB");
        serde_json::from_slice(&bytes).context("invalid cost-plan prices")
    }

    /// Bind to the original, explicit CLI addresses before root expansion.
    /// An array (not a JSON map) lets us reject duplicate price keys.
    pub(super) fn ordered(&self, remotes: &[String]) -> Result<Vec<&Rate>> {
        ensure!(self.workload.months > 0, "months must be positive");
        let prices: BTreeMap<_, _> = self.rates.iter().map(|r| (&r.remote, r)).collect();
        ensure!(
            prices.len() == self.rates.len(),
            "duplicate cost-plan price"
        );
        ensure!(
            remotes.iter().collect::<BTreeSet<_>>().len() == remotes.len(),
            "duplicate --remote"
        );
        ensure!(prices.len() == remotes.len(), "need one price per --remote");
        remotes
            .iter()
            .enumerate()
            .map(|(i, r)| {
                prices
                    .get(r)
                    .copied()
                    .with_context(|| format!("missing price for --remote #{}", i + 1))
            })
            .collect()
    }
}

fn product(factors: &[u128]) -> Result<u128> {
    factors
        .iter()
        .try_fold(1u128, |x, &y| x.checked_mul(y))
        .context("cost product overflow")
}

impl Workload {
    /// Result in 1 / DENOMINATOR micro-units. Do not serialize u128 as a JSON float.
    pub(super) fn score(&self, slots: &[Usage], rates: &[&Rate]) -> Result<u128> {
        ensure!(slots.len() == rates.len(), "incomplete cost-plan rates");
        let queries = u128::from(self.full_reads) + u128::from(self.extra_lookups_per_data_shard);
        let mut sum = 0u128;
        for (slot, rate) in slots.iter().zip(rates) {
            let storage = product(&[
                slot.stored_bytes.into(),
                rate.storage_micros_per_gib_month.into(),
                self.months.into(),
                1000,
            ])?;
            let egress = product(&[
                slot.data_bytes.into(),
                rate.egress_micros_per_gib.into(),
                self.full_reads.into(),
                1000,
            ])?;
            let lookup = product(&[
                slot.data_objects.into(),
                rate.lookup_micros_per_1000.into(),
                queries,
                GIB,
            ])?;
            for item in [storage, egress, lookup] {
                sum = sum.checked_add(item).context("cost sum overflow")?;
            }
        }
        Ok(sum)
    }
}
