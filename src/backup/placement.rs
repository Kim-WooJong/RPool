//! Frozen free-ratio placement for the strict SFTP backup candidate.
//!
//! The non-secret topology (capacity targets, backings, capacity/failure
//! domains, declared identities and this PC's account shard limits) is
//! captured once from the same configuration dump as the fixed routes, before
//! any connection. Each assignment then asks only the pinned backend of each
//! frozen alias for its filesystem space: no rclone process, configuration
//! callback, live settings reload or skipped destination.
use crate::models::{PhysicalSpec, Placement, QuotaReport};
use crate::storage::account::limits::LimitsStore;
use crate::storage::admin::{
    budget::{BudgetSnapshot, FrozenShardCaps},
    catalog::path_capacity_supported,
    domains::DomainStore,
    unavailable_quota, BackendAdmin, RemoteCatalog,
};
use crate::storage::reader::StorageReader;
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The only policy this placement implements (`assign_with_budget` semantics).
const POLICY: Placement = Placement::FreeRatioUnbounded;

/// Immutable, non-secret placement facts of one destination.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Destination {
    /// Logical fixed-route address, exactly `alias:`.
    remote: String,
    /// Exact catalog capacity target (`base:/root`) answered by that alias's backend.
    target: String,
    /// Configured backing section (`RemoteCatalog::placement_target`).
    backing: String,
    /// Capacity domain; destinations sharing it share one budget.
    capacity_domain: String,
    /// Declared outage domain, if any.
    failure_domain: Option<String>,
    /// The backing has a user-declared capacity identity.
    declared: bool,
    /// This PC's `max_group_shards` for the backing account at capture time.
    shard_cap: Option<usize>,
}

/// Quota placement whose topology cannot change during one backup run.
pub(crate) struct StrictPlacement {
    /// Catalog parsed from the same dump as the fixed routes, with captured domains.
    catalog: RemoteCatalog,
    /// Destinations in the caller's input order.
    destinations: Vec<Destination>,
    /// Exact capacity target -> `alias:`; one-to-one by construction.
    targets: BTreeMap<String, String>,
    /// Account shard limits frozen at capture.
    caps: FrozenShardCaps,
    /// Digest of the captured topology; never of live quota values.
    fingerprint: String,
}

impl StrictPlacement {
    /// Capture the topology from `config` (the rclone config dump also used for
    /// the fixed routes), `provider_domains.json` and `account_limits.json`.
    /// Fails before any connection when an alias does not map unambiguously to
    /// one canonical filesystem quota target.
    pub(crate) fn new(config: &Value, remotes: &[String]) -> Result<Self> {
        let domains = DomainStore::load().context("load declared provider domains")?;
        // Strict mode must not inherit the live settings cache's silent default.
        let limits = crate::storage::account::store::load_limits()
            .context("load account limits for strict backup placement")?;
        Self::from_parts(config, remotes, domains, &limits)
    }

    /// Digest of the frozen topology, stable across processes.
    pub(crate) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Shard -> index into `remotes` (input order) under free-ratio-unbounded
    /// placement, using the filesystem space of each frozen alias read through
    /// `reader`'s pinned backends. Any failing destination fails the plan.
    pub(crate) fn assign(
        &self,
        reader: &StorageReader,
        remotes: &[String],
        specs: &[PhysicalSpec],
    ) -> Result<Vec<usize>> {
        let quota = |remote: &str| reader.fixed_filesystem_quota(remote);
        let admin = FixedQuotaAdmin {
            catalog: &self.catalog,
            targets: &self.targets,
            quota: &quota,
        };
        self.assign_via(&admin, remotes, specs)
    }

    /// Capture with injected stores; pure apart from parsing.
    fn from_parts(
        config: &Value,
        remotes: &[String],
        domains: DomainStore,
        limits: &LimitsStore,
    ) -> Result<Self> {
        domains.validate()?;
        ensure!(
            !remotes.is_empty(),
            "strict backup placement needs at least one destination"
        );
        let mut catalog = RemoteCatalog::parse(config)?;
        catalog.set_domains(domains);
        let mut names = BTreeSet::new();
        let mut scopes = BTreeSet::new();
        let mut targets = BTreeMap::new();
        let mut caps = FrozenShardCaps::new();
        let mut destinations = Vec::with_capacity(remotes.len());
        for remote in remotes {
            ensure!(
                names.insert(remote.as_str()),
                "duplicate strict backup destination"
            );
            let destination = destination(&catalog, remote, limits)
                .with_context(|| format!("strict backup placement for {remote}"))?;
            ensure!(
                scopes.insert(catalog.quota_scope_key(&destination.target))
                    && targets
                        .insert(destination.target.clone(), remote.clone())
                        .is_none(),
                "two strict backup destinations map to one quota root; alias-to-quota mapping is ambiguous"
            );
            // Account lookup is by backing name, so one backing has one cap.
            caps.insert(destination.backing.clone(), destination.shard_cap);
            destinations.push(destination);
        }
        let declared = destinations.iter().filter(|d| d.declared).count();
        ensure!(
            declared == 0 || declared == destinations.len(),
            "strict backup destinations mix declared and undeclared capacity identities; declare every destination's quota group"
        );
        let fingerprint = fingerprint(&destinations);
        Ok(Self {
            catalog,
            destinations,
            targets,
            caps,
            fingerprint,
        })
    }

    /// [`Self::assign`] over any quota source (tests inject a fake).
    fn assign_via(
        &self,
        admin: &dyn BackendAdmin,
        remotes: &[String],
        specs: &[PhysicalSpec],
    ) -> Result<Vec<usize>> {
        ensure!(
            remotes
                .iter()
                .eq(self.destinations.iter().map(|d| &d.remote)),
            "strict backup destinations differ from the frozen placement"
        );
        let snapshot = BudgetSnapshot::query_with_caps(admin, &self.catalog, remotes, &self.caps);
        if !snapshot.rejected.is_empty() {
            let reasons: Vec<String> = snapshot
                .rejected
                .iter()
                .map(|(remote, reason, _)| format!("{remote} {reason}"))
                .collect();
            bail!(
                "strict backup quota planning unavailable; no destination skipped: {}",
                reasons.join("; ")
            );
        }
        // Accepted targets follow `remotes` order, so budget indexes are input indexes.
        ensure!(
            snapshot.targets.len() == self.destinations.len()
                && snapshot
                    .targets
                    .iter()
                    .zip(&self.destinations)
                    .all(|(t, d)| {
                        t.remote == d.remote
                            && t.backing == d.backing
                            && t.capacity_domain == d.capacity_domain
                            && t.failure_domain == d.failure_domain
                            && t.declared == d.declared
                            && t.shard_cap == d.shard_cap
                    }),
            "strict backup placement topology changed after capture"
        );
        let assigned = crate::placement::assign_with_budget(&snapshot, specs, POLICY, None)?;
        ensure!(
            assigned.len() == specs.len() && assigned.iter().all(|i| *i < remotes.len()),
            "strict backup placement returned an invalid assignment"
        );
        Ok(assigned)
    }
}

/// Resolve and qualify one `alias:` destination without any I/O.
fn destination(catalog: &RemoteCatalog, remote: &str, limits: &LimitsStore) -> Result<Destination> {
    remote
        .strip_suffix(':')
        .filter(|alias| !alias.is_empty() && !alias.contains([':', '/', '\\']))
        .context("destination must be a complete alias root (`alias:`)")?;
    let binding = catalog
        .capacity(remote)
        .context("missing capacity mapping")?;
    let domain = binding.domain.context("unresolved capacity domain")?;
    // The fixed backend measures the crypt's direct base root; the catalog
    // target must be exactly that root, not an account or a wrapper's guess.
    ensure!(
        catalog.crypt_location(remote) == Some(binding.target.as_str()),
        "capacity target is not the direct crypt backing root"
    );
    let (section, path) = binding
        .target
        .split_once(':')
        .context("capacity target has no configured section")?;
    ensure!(
        !path.is_empty()
            && path_capacity_supported(catalog.backend_kind(section).unwrap_or_default()),
        "capacity target is not a filesystem root"
    );
    ensure!(
        catalog.filesystem_quota_scope(remote).as_deref()
            == Some(catalog.quota_scope_key(&binding.target).as_str()),
        "ambiguous filesystem quota scope"
    );
    let backing = catalog.placement_target(remote)?;
    ensure!(
        backing == section,
        "placement backing differs from the quota target"
    );
    let shard_cap = limits
        .account(&backing)
        .and_then(|own| own.max_group_shards)
        .map(|n| n as usize);
    Ok(Destination {
        remote: remote.to_owned(),
        target: binding.target,
        backing,
        capacity_domain: domain.as_str().to_owned(),
        failure_domain: binding.failure_domain.map(|d| d.as_str().to_owned()),
        declared: catalog.identity_declared(remote),
        shard_cap,
    })
}

/// Length-prefixed digest field.
fn field(digest: &mut blake3::Hasher, value: &[u8]) {
    digest.update(&(value.len() as u64).to_le_bytes());
    digest.update(value);
}

/// Topology digest: policy, input order/set and every captured fact.
fn fingerprint(destinations: &[Destination]) -> String {
    let mut digest = blake3::Hasher::new_derive_key("rpool strict backup placement topology v1");
    field(&mut digest, POLICY.cli_value().as_bytes());
    // Reserve and admission rules are code; bind their revision explicitly.
    field(&mut digest, b"metadata-reserve-v1;group-cap-account-v1");
    digest.update(&(destinations.len() as u64).to_le_bytes());
    for d in destinations {
        field(&mut digest, d.remote.as_bytes());
        field(&mut digest, d.target.as_bytes());
        field(&mut digest, d.backing.as_bytes());
        field(&mut digest, d.capacity_domain.as_bytes());
        match &d.failure_domain {
            Some(id) => {
                digest.update(&[1]);
                field(&mut digest, id.as_bytes());
            }
            None => {
                digest.update(&[0]);
            }
        }
        digest.update(&[u8::from(d.declared)]);
        match d.shard_cap {
            Some(cap) => {
                digest.update(&[1]);
                digest.update(&(cap as u64).to_le_bytes());
            }
            None => {
                digest.update(&[0]);
            }
        }
    }
    digest.finalize().to_hex().to_string()
}

/// Quota source answering only the frozen alias of each exact capacity target.
struct FixedQuotaAdmin<'a> {
    /// Frozen catalog, returned as is.
    catalog: &'a RemoteCatalog,
    /// Exact capacity target -> `alias:`.
    targets: &'a BTreeMap<String, String>,
    /// `(total, free)` of one `alias:` root.
    quota: &'a (dyn Fn(&str) -> Result<(u64, u64)> + Sync),
}

impl BackendAdmin for FixedQuotaAdmin<'_> {
    fn discover(&self) -> Result<Vec<String>> {
        bail!("remote discovery is unavailable during strict backup placement")
    }
    fn catalog(&self) -> Result<RemoteCatalog> {
        Ok(self.catalog.clone())
    }
    fn probe(&self, _: &str) -> Result<()> {
        bail!("probing is unavailable during strict backup placement")
    }
    fn quota(&self, target: &str) -> QuotaReport {
        let Some(remote) = self.targets.get(target) else {
            return unavailable_quota(
                target,
                "quota target is not a frozen backup destination".into(),
            );
        };
        match (self.quota)(remote) {
            Ok((total, free)) => QuotaReport {
                remote: target.into(),
                total: Some(total),
                used: None,
                free: Some(free),
                trashed: None,
                other: None,
                used_percent: None,
                error: None,
            },
            Err(error) => unavailable_quota(target, format!("{error:#}")),
        }
    }
    fn ensure_encrypted(&self, _: &str) -> Result<()> {
        bail!("encryption checks are unavailable during strict backup placement")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::account::limits::AccountLimits;
    use crate::storage::admin::domains::DomainIdentity;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const GIB: u64 = 1 << 30;

    fn config() -> Value {
        json!({
            "s1": {"type": "sftp", "host": "h1"}, "s2": {"type": "sftp", "host": "h2"},
            "a": {"type": "crypt", "remote": "s1:/srv/a"},
            "b": {"type": "crypt", "remote": "s2:/srv/b"},
            "dup": {"type": "crypt", "remote": "s1:/srv/a"},
            "wrapped": {"type": "alias", "remote": "a:"},
            "cloud": {"type": "drive"}, "c": {"type": "crypt", "remote": "cloud:x"}
        })
    }

    fn remotes(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| format!("{n}:")).collect()
    }

    fn domains(entries: &[(&str, &str, &str)]) -> DomainStore {
        DomainStore {
            version: 1,
            remotes: entries
                .iter()
                .map(|(name, capacity, failure)| {
                    (
                        (*name).into(),
                        DomainIdentity {
                            capacity: (*capacity).into(),
                            failure: (*failure).into(),
                        },
                    )
                })
                .collect(),
        }
    }

    fn independent() -> DomainStore {
        domains(&[("s1", "disk-1", "host-1"), ("s2", "disk-2", "host-2")])
    }

    fn capped(account: &str, cap: u32) -> LimitsStore {
        let mut limits = LimitsStore::default();
        limits.accounts.insert(
            account.into(),
            AccountLimits {
                max_group_shards: Some(cap),
                ..Default::default()
            },
        );
        limits
    }

    /// Runs the real budget/assignment path with an injected per-alias quota.
    fn assign_with(
        placement: &StrictPlacement,
        remotes: &[String],
        specs: &[PhysicalSpec],
        answer: &(dyn Fn(&str) -> Result<(u64, u64)> + Sync),
    ) -> Result<Vec<usize>> {
        let admin = FixedQuotaAdmin {
            catalog: &placement.catalog,
            targets: &placement.targets,
            quota: answer,
        };
        placement.assign_via(&admin, remotes, specs)
    }

    #[test]
    fn missing_wrapped_duplicate_and_account_targets_fail_before_connections() {
        let limits = LimitsStore::default();
        for names in [
            &["a", "missing"][..],
            &["a", "wrapped"],
            &["a", "dup"],
            &["a", "a"],
            &["c"],
        ] {
            assert!(
                StrictPlacement::from_parts(&config(), &remotes(names), independent(), &limits)
                    .is_err(),
                "{names:?}"
            );
        }
        // Mixed declared/undeclared identities cannot be summed safely.
        let partial = domains(&[("s1", "disk-1", "host-1")]);
        assert!(
            StrictPlacement::from_parts(&config(), &remotes(&["a", "b"]), partial, &limits)
                .is_err()
        );
        assert!(StrictPlacement::from_parts(
            &config(),
            &remotes(&["a", "b"]),
            independent(),
            &limits
        )
        .is_ok());
    }

    #[test]
    fn fingerprint_binds_topology_order_and_caps_but_not_live_quota() {
        let none = LimitsStore::default();
        let print = |order: &[&str], limits: &LimitsStore, d: DomainStore| {
            StrictPlacement::from_parts(&config(), &remotes(order), d, limits)
                .unwrap()
                .fingerprint()
                .to_owned()
        };
        let reference = print(&["a", "b"], &none, independent());
        assert_eq!(reference, print(&["a", "b"], &none, independent()));
        assert_ne!(reference, print(&["b", "a"], &none, independent()));
        assert_ne!(reference, print(&["a"], &none, independent()));
        assert_ne!(
            reference,
            print(&["a", "b"], &capped("s1", 1), independent())
        );
        let moved = domains(&[("s1", "disk-1", "host-x"), ("s2", "disk-2", "host-2")]);
        assert_ne!(reference, print(&["a", "b"], &none, moved));
        assert_ne!(reference, print(&["a", "b"], &none, DomainStore::default()));
        // Quota rounds with different free space leave the fingerprint unchanged.
        let placement =
            StrictPlacement::from_parts(&config(), &remotes(&["a", "b"]), independent(), &none)
                .unwrap();
        let specs = [PhysicalSpec { group: 0, size: 1 }];
        for free in [10 * GIB, 20 * GIB] {
            let answer = move |_: &str| -> Result<(u64, u64)> { Ok((100 * GIB, free)) };
            assign_with(&placement, &remotes(&["a", "b"]), &specs, &answer).unwrap();
            assert_eq!(placement.fingerprint(), reference);
        }
    }

    #[test]
    fn failing_destination_fails_the_plan_and_indices_follow_input_order() {
        let order = remotes(&["b", "a"]);
        let placement =
            StrictPlacement::from_parts(&config(), &order, independent(), &LimitsStore::default())
                .unwrap();
        let specs = [PhysicalSpec {
            group: 0,
            size: GIB,
        }];
        let calls = AtomicUsize::new(0);
        let failing = |remote: &str| -> Result<(u64, u64)> {
            calls.fetch_add(1, Ordering::SeqCst);
            ensure!(remote != "b:", "statvfs unavailable");
            Ok((100 * GIB, 90 * GIB))
        };
        assert!(assign_with(&placement, &order, &specs, &failing).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 2, "every destination queried");
        // Only "a:" (input index 1) has room; the index is into the caller's list.
        let answer = |remote: &str| -> Result<(u64, u64)> {
            Ok(if remote == "a:" {
                (100 * GIB, 90 * GIB)
            } else {
                (100 * GIB, 0)
            })
        };
        assert_eq!(
            assign_with(&placement, &order, &specs, &answer).unwrap(),
            vec![1]
        );
        // A different or reordered destination list is refused.
        assert!(assign_with(&placement, &remotes(&["a", "b"]), &specs, &answer).is_err());
    }

    #[test]
    fn frozen_account_cap_limits_shards_of_one_group() {
        let order = remotes(&["a", "b"]);
        let placement =
            StrictPlacement::from_parts(&config(), &order, independent(), &capped("s1", 1))
                .unwrap();
        let specs: Vec<_> = (0..3).map(|_| PhysicalSpec { group: 0, size: 1 }).collect();
        // "a:" is far emptier, but its account takes one shard of the group.
        let answer = |remote: &str| -> Result<(u64, u64)> {
            Ok(if remote == "a:" {
                (100 * GIB, 99 * GIB)
            } else {
                (100 * GIB, 10 * GIB)
            })
        };
        let assigned = assign_with(&placement, &order, &specs, &answer).unwrap();
        assert_eq!(assigned.iter().filter(|i| **i == 0).count(), 1);
        assert_eq!(assigned.len(), 3);
    }
}
