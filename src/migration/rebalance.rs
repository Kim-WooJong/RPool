//! Logical, after-retirement rebalance scoring, NOT a physical write budget.
//! Forced moves, limit repair, read spread, then capacity balance run in that
//! order. `storage_budget` must independently admit every created output while
//! originals remain. A logical source credit never authorizes a physical write.
//!
//! Staged batches (`plan_batch`): every unit's mandatory departures are
//! charged before ANY optional move of the batch, so optional balancing sees
//! the post-departure state instead of refilling a new disk that the pending
//! departures fill anyway. Optional moves then go first to units that are
//! already being written; in full-copy mode the remaining units are ordered by
//! previewed moved bytes per copied byte. Order is the only change: every move
//! still passes the same `transition` (identity, logical capacity, limits) and
//! the same gap/no-overshoot rules, and frozen plans are never re-planned.
//!
//! Physical peak gate (`with_peak_gate`, opt-in per rebalancer): copies are
//! written while every original is kept, and a full copy rewrites the kept
//! shards of a touched unit on their own (often nearly full) disk. A unit's
//! mandatory work is always charged to a per-domain peak ledger; its optional
//! moves are kept only when no domain they add bytes to goes below zero.
//! Otherwise the unit keeps exactly its departures. The gate only removes
//! optional moves that `storage_preview` would reject anyway; it never admits
//! a write (execution admission is unchanged) and ignores outputs it does not
//! plan (re-encodes, later batches).
use crate::prelude::*;
use crate::storage::admin::budget::TargetBudget;

pub(crate) const MIN_GAP: f64 = 0.05;

/// Stable start of the plan note that lists optional moves left out by the
/// physical peak gate (read by the GUI; wording after it may change).
pub(crate) const PEAK_DEFERRED_NOTE: &str = "physical peak: optional balance deferred";
/// Marker before the comma-separated capacity domains short at the peak.
pub(crate) const PEAK_DEFERRED_DOMAINS: &str = "Short at the peak: ";

#[derive(Debug)]
struct Account {
    remote: String,
    capacity_domain: String,
    /// Manual account limits and legacy protection count backing accounts.
    backing_key: String,
    /// Resilient protection counts outage domains, independently of backing.
    failure_key: Option<String>,
    /// Independent disks spread independently; capacity aliases count once.
    spread_key: String,
    total: u64,
    shard_cap: Option<usize>,
}

impl Account {
    fn count_keys(&self) -> impl Iterator<Item = &String> {
        [&self.backing_key, &self.spread_key]
            .into_iter()
            .chain(self.failure_key.iter())
    }
}

#[derive(Debug)]
pub(crate) struct Rebalancer {
    placement: Placement,
    accounts: Vec<Account>,
    /// Logical free bytes AFTER retiring originals, for scoring only.
    budgets: Mutex<BTreeMap<String, u64>>,
    initial: BTreeMap<String, u64>,
    tally: Mutex<BTreeMap<String, Tally>>,
    /// What staged batches did, for the plan notes only.
    order: Mutex<OrderTally>,
    /// Physical peak ledger; None keeps the logical-only behaviour.
    peak: Option<Mutex<PeakLedger>>,
}

/// Free bytes per capacity domain while every original is retained, minus
/// the bytes this rebalancer's units write (signed: mandatory work may
/// already exceed it), plus what the gate left out (plan notes only).
#[derive(Debug, Default)]
struct PeakLedger {
    free: BTreeMap<String, i128>,
    /// Domains whose shortfall made the gate refuse at least once.
    short: BTreeSet<String>,
    units: usize,
    moves: usize,
    full_copy: bool,
}

/// One unit (archive or drive file) of a staged rebalance batch.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BatchUnit<'a> {
    pub manifest: &'a Manifest,
    /// Shards that must leave their current account (removed remote, outage
    /// bound). Shards on remotes outside the pool always depart as well.
    pub forced: &'a BTreeSet<u32>,
    /// The unit is relocated (written) even without optional moves.
    pub relocating: bool,
}

#[derive(Debug, Default)]
struct OrderTally {
    batches: usize,
    departures: usize,
    rides: usize,
    optional: usize,
}

/// Result of the optional stage of one unit (departures included in `moves`).
#[derive(Debug, Default)]
struct Settled {
    moves: Moves,
    capped: usize,
    spread: usize,
    balanced: usize,
    remaining_limits: usize,
    /// Optional moves left out by the physical peak gate, and where.
    peak_deferred: usize,
    peak_short: Vec<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tally {
    pub data_before: usize,
    pub data_after: usize,
    pub parity_before: usize,
    pub parity_after: usize,
}

pub(crate) type Moves = BTreeMap<u32, String>;
type Locations = BTreeMap<usize, Option<usize>>;
type Counts = BTreeMap<String, usize>;

impl Rebalancer {
    pub(crate) fn new(
        target: &PoolDefinition,
        quotas: &[TargetBudget],
        failure_domain: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let name = |r: &str| r.split_once(':').map_or(r, |(n, _)| n).to_owned();
        let mut accounts = Vec::new();
        let mut budgets = BTreeMap::<String, u64>::new();
        let mut totals = BTreeMap::new();
        for remote in &target.remotes {
            let quota = if let Some(exact) = quotas.iter().find(|q| &q.remote == remote) {
                exact
            } else {
                let mut aliases = quotas.iter().filter(|q| name(&q.remote) == name(remote));
                let first = aliases.next().with_context(|| format!("quota of {remote} is unknown"))?;
                if aliases.any(|q| q.capacity_domain != first.capacity_domain || q.backing != first.backing) {
                    bail!("quota identity of {remote} is ambiguous; an exact path quota is required");
                }
                first
            };
            if quota.capacity_domain.is_empty() || quota.backing.is_empty()
                || quota.total == 0 || quota.free > quota.total {
                bail!("invalid quota or identity of {remote}");
            }
            if totals.insert(quota.capacity_domain.clone(), quota.total)
                .is_some_and(|old| old != quota.total) {
                bail!("inconsistent quota total for {}", quota.capacity_domain);
            }
            let failure_key = if target.placement == Placement::Resilient {
                let domain = failure_domain(remote)
                    .filter(|d| !d.is_empty())
                    .with_context(|| format!("outage group of {remote} is not declared"))?;
                Some(format!("failure:{domain}"))
            } else { None };
            budgets.entry(quota.capacity_domain.clone())
                .and_modify(|f| *f = (*f).min(quota.free)).or_insert(quota.free);
            accounts.push(Account {
                remote: remote.clone(),
                capacity_domain: quota.capacity_domain.clone(),
                backing_key: format!("backing:{}", quota.backing),
                failure_key,
                spread_key: format!("spread:{}", quota.capacity_domain),
                total: quota.total,
                shard_cap: quota.shard_cap,
            });
        }
        if accounts.is_empty() { bail!("the pool has no remotes"); }
        Ok(Self { placement: target.placement, accounts, initial: budgets.clone(),
            budgets: Mutex::new(budgets), tally: Mutex::new(BTreeMap::new()),
            order: Mutex::new(OrderTally::default()), peak: None })
    }

    /// Enables the physical peak gate, seeded with the same per-domain free
    /// bytes (originals retained) the logical budget started from.
    pub(crate) fn with_peak_gate(mut self) -> Self {
        let free = self.initial.iter().map(|(k, v)| (k.clone(), i128::from(*v))).collect();
        self.peak = Some(Mutex::new(PeakLedger { free, ..PeakLedger::default() }));
        self
    }

    /// Independent bounds. Retain the existing rebalance policy's bounds:
    /// RR and protected spread use even/backing; free-ratio and protected
    /// capacity-first use max(M, even/backing); Resilient uses M/failure.
    /// Unprotected spread's even bound belongs to the spread identity, not
    /// the backing identity. Manual backing bounds always apply separately.
    fn limits(&self, size: usize, parity: usize) -> Counts {
        let backings = self.accounts.iter().map(|a| &a.backing_key)
            .collect::<BTreeSet<_>>().len().max(1);
        let disks = self.accounts.iter().map(|a| &a.spread_key)
            .collect::<BTreeSet<_>>().len().max(1);
        let even = size.div_ceil(backings);
        let protected = match self.placement {
            Placement::RoundRobin | Placement::RoundRobinProtected
                | Placement::ProportionalProtected => Some(even),
            Placement::FreeRatio | Placement::CapacityFirstProtected =>
                (parity > 0).then_some(parity.max(even)),
            _ => None,
        };
        let mut limits = Counts::new();
        let mut bound = |key: &String, limit: usize| {
            limits.entry(key.clone()).and_modify(|n| *n = (*n).min(limit))
                .or_insert(limit);
        };
        for a in &self.accounts {
            if let Some(n) = protected { bound(&a.backing_key, n); }
            if let Some(n) = a.shard_cap { bound(&a.backing_key, n); }
            if let Some(key) = &a.failure_key {
                if parity > 0 { bound(key, parity); }
            }
            if self.placement == Placement::Proportional {
                bound(&a.spread_key, size.div_ceil(disks));
            }
        }
        limits
    }

    fn counts(&self, at: &Locations) -> Counts {
        let mut counts = Counts::new();
        for a in at.values().flatten() {
            for key in self.accounts[*a].count_keys() {
                *counts.entry(key.clone()).or_default() += 1;
            }
        }
        counts
    }

    fn ratio(&self, budgets: &BTreeMap<String, u64>, a: usize) -> f64 {
        let account = &self.accounts[a];
        budgets[&account.capacity_domain] as f64 / account.total as f64
    }

    /// Validate a simultaneous transition: before - outgoing + incoming.
    /// An unchanged key at/over its cap is not a new violation. No transition
    /// may introduce or worsen a violation. Swaps use their FINAL counts.
    /// Logical arithmetic is checked; overflow is an infeasible candidate.
    fn transition(
        &self, manifest: &Manifest, at: &Locations, budgets: &BTreeMap<String, u64>,
        limits: &Counts, step: &[(usize, usize)],
    ) -> Option<(Locations, BTreeMap<String, u64>)> {
        let before = self.counts(at);
        let mut after = at.clone();
        let mut logical = budgets.clone();
        let mut seen = BTreeSet::new();
        for &(i, to) in step {
            if !seen.insert(i) { return None; }
            let shard = &manifest.shards[i];
            let dst = &self.accounts[to];
            // Same quota domain is not a capacity rebalance, even via aliases.
            if self.accounts.iter().any(|a| a.remote == shard.remote
                && a.capacity_domain == dst.capacity_domain) { return None; }
            if let Some(src) = self.accounts.iter().find(|a| a.remote == shard.remote) {
                let free = logical.get_mut(&src.capacity_domain)?;
                *free = free.checked_add(shard.size)?;
            }
            after.insert(i, Some(to));
        }
        for &(i, to) in step {
            let free = logical.get_mut(&self.accounts[to].capacity_domain)?;
            *free = free.checked_sub(manifest.shards[i].size)?;
        }
        let counts = self.counts(&after);
        if limits.iter().any(|(k, cap)| {
            counts.get(k).copied().unwrap_or(0) > (*cap).max(before.get(k).copied().unwrap_or(0))
        }) { return None; }
        Some((after, logical))
    }

    fn apply_logical(
        &self, manifest: &Manifest, at: &mut Locations, budgets: &mut BTreeMap<String, u64>,
        moves: &mut Moves, limits: &Counts, step: &[(usize, usize)],
    ) {
        // Callers select only transitions accepted against this exact state.
        if let Some((after, logical)) = self.transition(manifest, at, budgets, limits, step) {
            *at = after;
            *budgets = logical;
            for &(i, to) in step {
                moves.insert(manifest.shards[i].index, self.accounts[to].remote.clone());
            }
        }
    }

    fn lock_budgets(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, u64>> {
        self.budgets.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn groups(manifest: &Manifest) -> BTreeMap<u32, Vec<usize>> {
        let mut groups = BTreeMap::<u32, Vec<usize>>::new();
        for (i, shard) in manifest.shards.iter().enumerate() {
            groups.entry(shard.group).or_default().push(i);
        }
        groups
    }

    fn parity(manifest: &Manifest) -> usize {
        manifest.coding.as_ref().map_or(0, |c| c.parity_shards)
    }

    /// Current account of each member, with already planned moves applied.
    fn locate(&self, manifest: &Manifest, members: &[usize], moves: &Moves) -> Locations {
        members.iter().map(|&i| {
            let shard = &manifest.shards[i];
            let remote = moves.get(&shard.index).unwrap_or(&shard.remote);
            (i, self.accounts.iter().position(|a| &a.remote == remote))
        }).collect()
    }

    /// Freest account accepting shard `i` (for `repair`: only if it lowers a
    /// genuinely over-limit key without introducing another violation).
    fn best(
        &self, manifest: &Manifest, at: &Locations, budgets: &BTreeMap<String, u64>,
        limits: &Counts, i: usize, repair: bool,
    ) -> Option<usize> {
        let before = self.counts(at);
        (0..self.accounts.len()).filter(|&to| {
            let step = [(i, to)];
            let Some((next, _)) = self.transition(manifest, at, budgets, limits, &step)
                else { return false };
            if !repair { return true; }
            let after = self.counts(&next);
            limits.iter().any(|(k, cap)| before.get(k).copied().unwrap_or(0) > *cap
                && after.get(k).copied().unwrap_or(0) < before[k])
        }).max_by(|&a, &b| self.ratio(budgets, a)
            .total_cmp(&self.ratio(budgets, b)).then(b.cmp(&a)))
    }

    /// Stage 1: mandatory departures only, charged to `budgets`.
    fn depart_on(
        &self, manifest: &Manifest, forced: &BTreeSet<u32>, budgets: &mut BTreeMap<String, u64>,
    ) -> Moves {
        let parity = Self::parity(manifest);
        let mut moves = Moves::new();
        for members in Self::groups(manifest).values() {
            let limits = self.limits(members.len(), parity);
            // Forced shards still count at their source until a move succeeds.
            let mut at = self.locate(manifest, members, &Moves::new());
            for &i in members {
                if at[&i].is_some() && !forced.contains(&manifest.shards[i].index) { continue; }
                if let Some(to) = self.best(manifest, &at, budgets, &limits, i, false) {
                    self.apply_logical(manifest, &mut at, budgets, &mut moves, &limits, &[(i, to)]);
                }
            }
        }
        moves
    }

    /// Stages 2-4 on top of the unit's own departures (kept as pinned moves).
    fn settle_on(
        &self, manifest: &Manifest, departed: &Moves, budgets: &mut BTreeMap<String, u64>,
    ) -> Settled {
        let parity = Self::parity(manifest);
        let mut out = Settled { moves: departed.clone(), ..Settled::default() };
        for members in Self::groups(manifest).values() {
            let limits = self.limits(members.len(), parity);
            let mut at = self.locate(manifest, members, &out.moves);
            // 2. Repair a genuinely over-limit axis, without weakening others.
            for &i in members {
                if out.moves.contains_key(&manifest.shards[i].index) || at[&i].is_none() { continue; }
                if let Some(to) = self.best(manifest, &at, budgets, &limits, i, true) {
                    self.apply_logical(manifest, &mut at, budgets, &mut out.moves, &limits, &[(i, to)]);
                    out.capped += 1;
                }
            }
            // 3. Read spread (simultaneous data/parity swaps preserve limits).
            if self.placement.spreads_data() {
                out.spread += self.spread_data(manifest, members, &limits, budgets, &mut at, &mut out.moves);
            }
            // 4. Whole-shard capacity balance, preserving data spread.
            if self.placement.method() != PlacementMethod::RoundRobin {
                loop {
                    let data = self.data_by_key(manifest, members, &at);
                    let view: &BTreeMap<String, u64> = budgets;
                    let planned = &out.moves;
                    let choice = members.iter().copied()
                        .filter(|&i| !planned.contains_key(&manifest.shards[i].index))
                        .filter_map(|i| {
                            let from = at[&i]?;
                            let src = &self.accounts[from];
                            let is_data = self.placement.spreads_data() && manifest.shards[i].kind == ShardKind::Data;
                            let to = (0..self.accounts.len()).filter(|&to| {
                                let dst = &self.accounts[to];
                                if is_data && src.spread_key != dst.spread_key
                                    && data[&dst.spread_key] + 1 >= data[&src.spread_key] { return false; }
                                if self.ratio(view, to) - self.ratio(view, from) <= MIN_GAP { return false; }
                                let Some((_, next)) = self.transition(manifest, &at, view, &limits, &[(i, to)])
                                    else { return false };
                                self.ratio(&next, to) >= self.ratio(&next, from)
                            }).max_by(|&a, &b| self.ratio(view, a)
                                .total_cmp(&self.ratio(view, b)).then(b.cmp(&a)))?;
                            Some((i, from, to))
                        }).min_by(|x, y| self.ratio(view, x.1)
                            .total_cmp(&self.ratio(view, y.1)).then(x.0.cmp(&y.0)));
                    let Some((i, _, to)) = choice else { break };
                    self.apply_logical(manifest, &mut at, budgets, &mut out.moves, &limits, &[(i, to)]);
                    out.balanced += 1;
                }
            }
            let counts = self.counts(&at);
            out.remaining_limits += limits.iter().filter(|(k, cap)| counts.get(*k).copied().unwrap_or(0) > **cap).count();
        }
        out
    }

    /// Group/domain limits still above their cap with `moves` applied.
    fn remaining_limits(&self, manifest: &Manifest, moves: &Moves) -> usize {
        let parity = Self::parity(manifest);
        Self::groups(manifest).values().map(|members| {
            let limits = self.limits(members.len(), parity);
            let counts = self.counts(&self.locate(manifest, members, moves));
            limits.iter().filter(|(k, cap)| counts.get(*k).copied().unwrap_or(0) > **cap).count()
        }).sum()
    }

    /// Physical bytes a written unit creates per capacity domain, mirroring
    /// `exact::freeze_loaded` and `storage_preview::specs`: every shard in a
    /// full copy (kept shards are rewritten on their own account), only moved
    /// shards in minimal transfer, each at its crypto bound, plus one metadata
    /// object per pool account. Shards without a pool account (unresolved
    /// departures) are skipped: such an entry is blocked anyway.
    fn written_bytes(&self, manifest: &Manifest, moves: &Moves, full_copy: bool) -> BTreeMap<String, u128> {
        let mut out = BTreeMap::<String, u128>::new();
        let mut add = |domain: &str, bytes: u128| {
            let n = out.entry(domain.to_owned()).or_default();
            *n = n.saturating_add(bytes);
        };
        for shard in &manifest.shards {
            let moved = moves.get(&shard.index);
            if moved.is_none() && !full_copy { continue; }
            let remote = moved.unwrap_or(&shard.remote);
            if let Some(a) = self.accounts.iter().find(|a| &a.remote == remote) {
                add(&a.capacity_domain, super::exact::stored_bound(shard.size).map_or(u128::MAX, u128::from));
            }
        }
        let json = serde_json::to_vec(manifest).map_or(0, |v| v.len() as u128);
        let meta = json.saturating_mul(8)
            .saturating_add((manifest.shards.len() as u128).saturating_mul(4096))
            .saturating_add(1024 * 1024);
        for a in &self.accounts { add(&a.capacity_domain, meta); }
        out
    }

    /// `settle_on` behind the physical peak gate (module docs). `written`:
    /// the unit is written even without optional moves (its departures or
    /// its own relocation). Without the gate this is exactly `settle_on`.
    fn settle_gated(
        &self, manifest: &Manifest, departed: &Moves, written: bool, full_copy: bool,
        budgets: &mut BTreeMap<String, u64>,
        mandatory_left: &mut BTreeMap<String, u128>,
    ) -> Settled {
        let Some(peak) = &self.peak else { return self.settle_on(manifest, departed, budgets) };
        let mut scratch = budgets.clone();
        let settled = self.settle_on(manifest, departed, &mut scratch);
        let optional = settled.moves.len().saturating_sub(departed.len());
        let base = if written { self.written_bytes(manifest, departed, full_copy) } else { BTreeMap::new() };
        // Reserve the rest of the batch's mandatory copies before evaluating
        // even the first optional move. Never turn a saturated estimate into
        // apparently available space by subtracting from it.
        for (domain, bytes) in &base {
            if let Some(remaining) = mandatory_left.get_mut(domain) {
                if *remaining != u128::MAX {
                    *remaining = remaining.saturating_sub(*bytes);
                }
            }
        }
        let cost = if optional == 0 { base.clone() } else { self.written_bytes(manifest, &settled.moves, full_copy) };
        let mut ledger = peak.lock().unwrap_or_else(|e| e.into_inner());
        // Only domains the optional moves add bytes to must still fit; a
        // domain already short from mandatory work never takes more.
        let short: BTreeMap<String, u128> = cost.iter().filter_map(|(d, &bytes)| {
            if bytes <= base.get(d).copied().unwrap_or(0) { return None; }
            let free = ledger.free.get(d).copied().unwrap_or(0);
            let needed = bytes.saturating_add(mandatory_left.get(d).copied().unwrap_or_default());
            let after = free.saturating_sub(i128::try_from(needed).unwrap_or(i128::MAX));
            (after < 0).then(|| (d.clone(), after.unsigned_abs()))
        }).collect();
        if short.is_empty() {
            charge(&mut ledger.free, &cost);
            *budgets = scratch;
            return settled;
        }
        charge(&mut ledger.free, &base);
        ledger.units += 1;
        ledger.moves += optional;
        ledger.full_copy |= full_copy;
        ledger.short.extend(short.keys().cloned());
        Settled {
            moves: departed.clone(),
            remaining_limits: self.remaining_limits(manifest, departed),
            peak_deferred: optional,
            peak_short: short.into_iter().map(|(d, n)| format!("{d} (short by {})",
                crate::presentation::format_bytes(u64::try_from(n).unwrap_or(u64::MAX)))).collect(),
            ..Settled::default()
        }
    }

    fn reasons(&self, manifest: &Manifest, forced: &BTreeSet<u32>, placed: usize, s: &Settled) -> Vec<String> {
        let mut reasons = Vec::new();
        for (n, text) in [(placed, "moving shard(s) placed by free ratio"),
            (s.capped, "shard(s) over a per-account shard limit"),
            (s.spread, "shard move(s) spreading data shards evenly for read speed"),
            (s.balanced, "shard(s) moved to accounts with more free space")] {
            if n > 0 { reasons.push(format!("rebalance: {n} {text}")); }
        }
        let unresolved = manifest.shards.iter().filter(|shard| {
            (forced.contains(&shard.index) || !self.accounts.iter().any(|a| a.remote == shard.remote))
                && !s.moves.contains_key(&shard.index)
        }).count();
        if unresolved > 0 { reasons.push(format!("rebalance blocked: {unresolved} mandatory shard move(s) have no destination satisfying identity, logical capacity and shard limits")); }
        if s.remaining_limits > 0 { reasons.push(format!("rebalance blocked: {} group/domain limit(s) remain above their cap; no non-worsening whole-shard repair found", s.remaining_limits)); }
        if s.peak_deferred > 0 {
            reasons.push(format!("rebalance deferred: {} optional shard move(s) left out; writing this unit while the originals are kept would exceed the free space of {}", s.peak_deferred, s.peak_short.join(", ")));
        }
        reasons
    }

    /// One unit on its own: its departures (all groups) before its optional
    /// moves, atomically against the shared budgets.
    pub(crate) fn plan(&self, manifest: &Manifest, forced: &BTreeSet<u32>) -> (Moves, Vec<String>) {
        let mut budgets = self.lock_budgets();
        let departed = self.depart_on(manifest, forced, &mut budgets);
        // No relocation flag or transfer mode here: with the peak gate on, a
        // unit with forced shards counts as written and the cost as a full
        // copy (the conservative choice).
        let written = !forced.is_empty() || !departed.is_empty();
        let settled = self.settle_gated(manifest, &departed, written, true, &mut budgets, &mut BTreeMap::new());
        drop(budgets);
        let reasons = self.reasons(manifest, forced, departed.len(), &settled);
        self.record(manifest, &settled.moves);
        (settled.moves, reasons)
    }

    /// Staged batch over units sharing one budget, results in input order:
    /// 1. every unit's mandatory departures, in input order;
    /// 2. optional stages of units already written (relocating or departing);
    /// 3. optional stages of the other units: input order, or in full-copy
    ///    mode (where touching a unit rewrites all of its shards) units with
    ///    policy moves first, then by previewed moved/copied bytes, cheaper
    ///    first, then input order. Previews run on a scratch budget copy and
    ///    only choose the order; every committed move is re-validated.
    pub(crate) fn plan_batch(&self, units: &[BatchUnit<'_>], full_copy: bool) -> Vec<(Moves, Vec<String>)> {
        let mut budgets = self.lock_budgets();
        let departed: Vec<Moves> = units.iter()
            .map(|u| self.depart_on(u.manifest, u.forced, &mut budgets)).collect();
        let (first, mut rest): (Vec<usize>, Vec<usize>) = (0..units.len())
            .partition(|&k| units[k].relocating || !departed[k].is_empty());
        let mut mandatory_left = BTreeMap::<String, u128>::new();
        if self.peak.is_some() {
            for &k in &first {
                for (domain, bytes) in self.written_bytes(units[k].manifest, &departed[k], full_copy) {
                    let reserved = mandatory_left.entry(domain).or_default();
                    *reserved = reserved.saturating_add(bytes);
                }
            }
        }
        let mut settled: Vec<Option<Settled>> = units.iter().map(|_| None).collect();
        for &k in &first {
            settled[k] = Some(self.settle_gated(units[k].manifest, &departed[k], true, full_copy, &mut budgets, &mut mandatory_left));
        }
        if full_copy && rest.len() > 1 {
            let snapshot: BTreeMap<String, u64> = (*budgets).clone();
            let mut keyed: Vec<(bool, u128, u64, usize)> = rest.iter().map(|&k| {
                let mut scratch = snapshot.clone();
                let preview = self.settle_on(units[k].manifest, &departed[k], &mut scratch);
                let total = shard_bytes(units[k].manifest, |_| true);
                let moved = shard_bytes(units[k].manifest, |s| preview.moves.contains_key(&s.index));
                let gain = if total == 0 { 0 } else { u128::from(moved) * 1_000_000 / u128::from(total) };
                (preview.capped + preview.spread == 0, gain, total, k)
            }).collect();
            keyed.sort_by(|x, y| x.0.cmp(&y.0).then(y.1.cmp(&x.1))
                .then(x.2.cmp(&y.2)).then(x.3.cmp(&y.3)));
            rest = keyed.into_iter().map(|(_, _, _, k)| k).collect();
        }
        for &k in &rest {
            settled[k] = Some(self.settle_gated(units[k].manifest, &departed[k], false, full_copy, &mut budgets, &mut mandatory_left));
        }
        drop(budgets);
        let moved_more = |k: usize| settled[k].as_ref().is_some_and(|s| s.moves.len() > departed[k].len());
        let rides = first.iter().filter(|&&k| moved_more(k)).count();
        let optional = rest.iter().filter(|&&k| moved_more(k)).count();
        {
            let mut order = self.order.lock().unwrap_or_else(|e| e.into_inner());
            order.batches += 1;
            order.departures += departed.iter().map(Moves::len).sum::<usize>();
            order.rides += rides;
            order.optional += optional;
        }
        units.iter().zip(departed).zip(settled).map(|((u, d), s)| {
            let s = s.unwrap_or_default();
            let reasons = self.reasons(u.manifest, u.forced, d.len(), &s);
            self.record(u.manifest, &s.moves);
            (s.moves, reasons)
        }).collect()
    }

    fn data_by_key(&self, manifest: &Manifest, members: &[usize], at: &Locations) -> Counts {
        let mut data: Counts = self.accounts.iter().map(|a| (a.spread_key.clone(), 0)).collect();
        for &i in members {
            if manifest.shards[i].kind == ShardKind::Data {
                if let Some(a) = at[&i] { *data.entry(self.accounts[a].spread_key.clone()).or_default() += 1; }
            }
        }
        data
    }

    fn spread_data(
        &self, manifest: &Manifest, members: &[usize], limits: &Counts,
        budgets: &mut BTreeMap<String, u64>, at: &mut Locations, moves: &mut Moves,
    ) -> usize {
        let mut made = 0;
        loop {
            let data = self.data_by_key(manifest, members, at);
            let mut keys: Vec<_> = data.iter().collect();
            keys.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            let mut step = None;
            'pairs: for &(hi, hn) in &keys {
                for &(lo, ln) in keys.iter().rev() {
                    if *hn < *ln + 2 { continue; }
                    let mut sources: Vec<_> = members.iter().copied().filter(|&i| {
                        manifest.shards[i].kind == ShardKind::Data
                            && !moves.contains_key(&manifest.shards[i].index)
                            && at[&i].is_some_and(|a| &self.accounts[a].spread_key == hi)
                    }).collect();
                    sources.sort_by(|&x, &y| self.ratio(budgets, at[&x].unwrap_or(0))
                        .total_cmp(&self.ratio(budgets, at[&y].unwrap_or(0))).then(x.cmp(&y)));
                    for i in sources {
                        let direct = (0..self.accounts.len()).filter(|&to| {
                            &self.accounts[to].spread_key == lo
                                && self.transition(manifest, at, budgets, limits, &[(i, to)]).is_some()
                        }).max_by(|&a, &b| self.ratio(budgets, a)
                            .total_cmp(&self.ratio(budgets, b)).then(b.cmp(&a)));
                        if let Some(to) = direct { step = Some(vec![(i, to)]); break 'pairs; }
                        let Some(from) = at[&i] else { continue };
                        for &j in members {
                            if manifest.shards[j].kind != ShardKind::Parity
                                || moves.contains_key(&manifest.shards[j].index) { continue; }
                            let Some(other) = at[&j] else { continue };
                            if &self.accounts[other].spread_key != lo { continue; }
                            let swap = vec![(j, from), (i, other)];
                            if self.transition(manifest, at, budgets, limits, &swap).is_some() {
                                step = Some(swap); break 'pairs;
                            }
                        }
                    }
                }
            }
            let Some(step) = step else { break };
            self.apply_logical(manifest, at, budgets, moves, limits, &step);
            made += step.len();
        }
        made
    }

    fn record(&self, manifest: &Manifest, moves: &Moves) {
        let key_of = |remote: &str| self.accounts.iter().find(|a| a.remote == remote)
            .map(|a| a.capacity_domain.clone());
        let mut tally = self.tally.lock().unwrap_or_else(|e| e.into_inner());
        for shard in &manifest.shards {
            let data = shard.kind == ShardKind::Data;
            if let Some(key) = key_of(&shard.remote) {
                let t = tally.entry(key).or_default();
                if data { t.data_before += 1; } else { t.parity_before += 1; }
            }
            let now = moves.get(&shard.index).map_or(shard.remote.as_str(), String::as_str);
            if let Some(key) = key_of(now) {
                let t = tally.entry(key).or_default();
                if data { t.data_after += 1; } else { t.parity_after += 1; }
            }
        }
    }

    pub(crate) fn summary(&self) -> Vec<String> {
        let tally = self.tally.lock().unwrap_or_else(|e| e.into_inner());
        let budgets = self.budgets.lock().unwrap_or_else(|e| e.into_inner());
        let mut lines = vec!["Rebalance preview per capacity domain (logical free AFTER originals are retired; NOT peak write headroom):".to_owned()];
        let mut seen = BTreeSet::new();
        let (mut min, mut max) = (f64::INFINITY, f64::NEG_INFINITY);
        for a in &self.accounts {
            if !seen.insert(&a.capacity_domain) { continue; }
            let t = tally.get(&a.capacity_domain).copied().unwrap_or_default();
            let before = self.initial[&a.capacity_domain];
            let after = budgets[&a.capacity_domain];
            let ratio = 100.0 * after as f64 / a.total as f64;
            min = min.min(ratio); max = max.max(ratio);
            lines.push(format!("  {}: data shards {} -> {}, parity shards {} -> {}, free {:.1}% -> {:.1}%",
                a.capacity_domain, t.data_before, t.data_after, t.parity_before, t.parity_after,
                100.0 * before as f64 / a.total as f64, ratio));
        }
        let order = self.order.lock().unwrap_or_else(|e| e.into_inner());
        if order.batches > 0 {
            lines.push(format!("  move order: {} mandatory departure(s) were placed before any optional move; optional moves were added to {} unit(s) already being relocated and to {} otherwise unaffected unit(s)",
                order.departures, order.rides, order.optional));
        }
        drop(order);
        if let Some(peak) = &self.peak {
            let ledger = peak.lock().unwrap_or_else(|e| e.into_inner());
            if ledger.units > 0 {
                let minimal = if ledger.full_copy { " (--minimal-transfer writes only the moved shards, but needs every PC upgraded and stopped)" } else { "" };
                let names = ledger.short.iter().cloned().collect::<Vec<_>>().join(", ");
                lines.push(format!("  {PEAK_DEFERRED_NOTE} for {} unit(s) ({} shard move(s)); every mandatory move is still planned. Copies are written while the originals are kept, so these moves do not fit yet: run this plan, finish clean-up, then plan --rebalance again to continue{minimal}. {PEAK_DEFERRED_DOMAINS}{names}",
                    ledger.units, ledger.moves));
            }
        }
        lines.push(format!("  residual logical free-ratio gap: {:.1} percentage points (whole-shard threshold {:.1})", max - min, MIN_GAP * 100.0));
        if max - min > MIN_GAP * 100.0 {
            lines.push("  remaining gap: whole-shard size/no-overshoot, shard limits, read spread or policy order can block further moves; physical admission is checked separately".into());
        }
        lines
    }
}

/// Subtracts a unit's physical cost from the peak ledger (saturating).
fn charge(free: &mut BTreeMap<String, i128>, cost: &BTreeMap<String, u128>) {
    for (domain, bytes) in cost {
        let n = free.entry(domain.clone()).or_default();
        *n = n.saturating_sub(i128::try_from(*bytes).unwrap_or(i128::MAX));
    }
}

/// Sum of the selected shards' sizes (saturating; ordering heuristic only).
fn shard_bytes(manifest: &Manifest, pick: impl Fn(&Shard) -> bool) -> u64 {
    manifest.shards.iter().filter(|&s| pick(s)).fold(0u64, |a, s| a.saturating_add(s.size))
}

#[cfg(test)]
#[path = "rebalance_tests.rs"]
mod tests;

#[cfg(test)]
mod qualification;
