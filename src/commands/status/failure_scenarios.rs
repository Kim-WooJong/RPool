//! Read-only, size-probe-based outage estimates. No catalog lookups: the
//! manifest names are not necessarily the backing connections in DomainStore.
use crate::prelude::*;
use crate::storage::rclone::remote_name;
use std::ffi::OsStr;

/// Optional per-invocation JSON, never a path or a remote address.
const GROUPS_ENV: &str = "RPOOL_STATUS_FAILURE_GROUPS";

/// One hypothetical outage, not an assertion of physical identity.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    /// Short display label.
    id: String,
    /// Exact configured names, not paths or backing-provider guesses.
    aliases: Vec<String>,
}

/// Use only unambiguous configured names shared by the location and the
/// address actually probed. Do not expose connection-string parameters.
fn alias(shard: &Shard) -> Option<&str> {
    let name = remote_name(&shard.remote).ok()?;
    (name == remote_name(&shard.object).ok()?
        && name.trim() == name
        && !name.contains([',', '=']))
    .then_some(name)
}

/// Require a complete partition. A typo, duplicate, or omitted alias must
/// never silently turn a shared NAS into multiple independent outages.
fn parse_groups(raw: &str, names: &BTreeSet<&str>) -> Option<BTreeMap<String, String>> {
    let declarations: Vec<Declaration> = serde_json::from_str(raw).ok()?;
    let mut ids = BTreeSet::new();
    let mut mapping = BTreeMap::new();
    for Declaration { id, aliases } in declarations {
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || !ids.insert(id.clone())
            || aliases.is_empty()
        {
            return None;
        }
        for name in aliases {
            if !names.contains(name.as_str()) || mapping.insert(name, id.clone()).is_some() {
                return None;
            }
        }
    }
    (!mapping.is_empty() && mapping.len() == names.len()).then_some(mapping)
}

/// Without reliable names even an alias-only simulation would be misleading.
/// Invalid user input, by contrast, does not invalidate alias-only estimates.
enum Grouping {
    /// At least one location is ambiguous or disagrees with the object.
    UnresolvedAlias,
    /// No opt-in supplied.
    NotDeclared,
    /// Reject the entire declaration; never use a partial mapping.
    InvalidDeclaration,
    /// Exact alias to hypothetical outage ID.
    UserSimulation(BTreeMap<String, String>),
}

impl Grouping {
    /// Resolve only this archive's aliases, without reading any config.
    fn resolve(probes: &[(Shard, Probe)], raw: Option<&OsStr>) -> Self {
        let names: Option<BTreeSet<_>> = probes.iter().map(|(s, _)| alias(s)).collect();
        let Some(names) = names else {
            return Self::UnresolvedAlias;
        };
        let Some(raw) = raw else {
            return Self::NotDeclared;
        };
        match raw.to_str().and_then(|s| parse_groups(s, &names)) {
            Some(map) => Self::UserSimulation(map),
            None => Self::InvalidDeclaration,
        }
    }

    /// Stable, non-sensitive explanation of which scenarios were computed.
    fn label(&self) -> &'static str {
        match self {
            Self::UnresolvedAlias => "unresolved_alias",
            Self::NotDeclared => "not_declared",
            Self::InvalidDeclaration => "invalid_declaration",
            Self::UserSimulation(_) => "user_simulation",
        }
    }
}

/// Disjoint namespaces even if a user uses an alias as a group ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Target<'a> {
    /// Loss of every path on a configured name.
    Alias(&'a str),
    /// Loss of all aliases in a user-defined set.
    Group(&'a str),
}

/// Physical shards lost relative to the size-probe snapshot.
#[derive(Default)]
struct Loss {
    /// Data and parity combined, the cost against this group's parity budget.
    shards: usize,
    /// Actual original-file bytes, excluding padding.
    data: u128,
    /// Actual encoded parity bytes, including final-group overhead.
    parity: u128,
}

/// Changes relative to the same baseline for every independent simulation.
#[derive(Default)]
struct Impact {
    /// Only previously OK shards disappear in this scenario.
    loss: Loss,
    /// Previously recoverable groups crossing the parity limit.
    new_failures: usize,
    /// Full logical size of those groups, including still-readable fragments.
    exposed: u128,
    /// Additional data bytes neither readable nor reconstructible.
    unavailable: u128,
}

/// Baseline and single-outage deltas computed from one snapshot.
#[derive(Default)]
struct Report<'a> {
    /// Number of coding groups (one unit per data shard without coding).
    groups: usize,
    /// Manifest parity storage cost, including currently offline shards.
    parity_bytes: u128,
    /// Already over budget under the conservative probe policy.
    failures: usize,
    /// Logical bytes in already failed groups.
    exposed: u128,
    /// Missing data bytes in already failed groups.
    unavailable: u128,
    /// Sorted for stable CLI output.
    scenarios: BTreeMap<Target<'a>, Impact>,
}

/// Validated v2/v3 manifests place all data first, then M parity shards per
/// group, in group order. Legacy uncoded shards have no meaningful group ID.
/// Count physical erasures, not K required physical shards: virtual zero slots
/// in the final short group can never be erased. Work only on targets present
/// in the current group rather than rescanning the archive for each target.
fn analyze<'a>(
    probes: &'a [(Shard, Probe)],
    coding: Option<&Coding>,
    grouping: &'a Grouping,
) -> Report<'a> {
    let (k, m) = coding.map_or((1, 0), |c| (c.data_shards, c.parity_shards));
    let data_end = probes.partition_point(|(s, _)| s.kind == ShardKind::Data);
    let mut parity = probes[data_end..].iter();
    let mut report = Report::default();
    for data in probes[..data_end].chunks(k) {
        let mut losses = BTreeMap::<Target<'_>, Loss>::new();
        report.groups += 1;
        let mut data_bytes = 0;
        let mut offline = 0;
        let mut offline_data = 0;
        for (shard, probe) in data.iter().chain(parity.by_ref().take(m)) {
            let size = u128::from(shard.size);
            let (real, encoded) = match shard.kind {
                ShardKind::Data => (size, 0),
                ShardKind::Parity => (0, size),
            };
            data_bytes += real;
            report.parity_bytes += encoded;
            if !probe.is_ok() {
                offline += 1;
                offline_data += real;
            }
            if matches!(grouping, Grouping::UnresolvedAlias) {
                continue;
            }
            let Some(name) = alias(shard) else {
                continue;
            };
            let group = match grouping {
                Grouping::UserSimulation(map) => map.get(name).map(|id| Target::Group(id)),
                _ => None,
            };
            for target in std::iter::once(Target::Alias(name)).chain(group) {
                // Even a fully offline target gets a row, with zero extra loss.
                let loss = losses.entry(target).or_default();
                if probe.is_ok() {
                    loss.shards += 1;
                    loss.data += real;
                    loss.parity += encoded;
                }
            }
        }
        if offline > m {
            report.failures += 1;
            report.exposed += data_bytes;
            report.unavailable += offline_data;
        }
        for (target, loss) in losses {
            let impact = report.scenarios.entry(target).or_default();
            impact.loss.shards += loss.shards;
            impact.loss.data += loss.data;
            impact.loss.parity += loss.parity;
            if offline > m {
                // The group was already lost, but more fragments can disappear.
                impact.unavailable += loss.data;
            } else if offline + loss.shards > m {
                impact.new_failures += 1;
                impact.exposed += data_bytes;
                impact.unavailable += offline_data + loss.data;
            }
        }
    }
    report
}

/// Append diagnostics without changing status, quota or safety decisions.
pub(super) fn print(manifest: &Manifest, probes: &[(Shard, Probe)]) {
    // v1 validates offsets and hashes only, not RS layout or shard kind.
    if manifest.version == 1
        && (manifest.coding.is_some() || probes.iter().any(|(s, _)| s.kind != ShardKind::Data))
    {
        println!("failure_model=unknown reason=unsupported_legacy_layout");
        return;
    }
    let grouping = Grouping::resolve(probes, std::env::var_os(GROUPS_ENV).as_deref());
    let coding = manifest.coding.as_ref();
    let report = analyze(probes, coding, &grouping);
    let unit = if coding.is_some() {
        "group"
    } else {
        "uncoded_shard"
    };
    let overhead = if manifest.original_size == 0 {
        "n/a".into()
    } else {
        format!("{:.1}%", 100.0 * report.parity_bytes as f64 / manifest.original_size as f64)
    };
    println!(
        "failure_model=size_only errors=unavailable physical_independence=unknown grouping={} {unit}s={} data_bytes={} parity_bytes={} parity_overhead={overhead}",
        grouping.label(), report.groups, manifest.original_size, report.parity_bytes
    );
    println!(
        "failure_baseline unrecoverable_{unit}s={} exposed_data_bytes={} unrecoverable_data_bytes={}",
        report.failures, report.exposed, report.unavailable
    );
    for (target, impact) in report.scenarios {
        let (kind, name) = match target {
            Target::Alias(name) => ("alias", name),
            Target::Group(id) => ("simulated_domain", id),
        };
        println!(
            "failure_scenario {kind}={name:?} lost_ok_shards={} lost_ok_data_bytes={} lost_ok_parity_bytes={} unrecoverable_{unit}s={} newly_unrecoverable_{unit}s={} exposed_data_bytes={} unrecoverable_data_bytes={}",
            impact.loss.shards, impact.loss.data, impact.loss.parity,
            report.failures + impact.new_failures, impact.new_failures,
            report.exposed + impact.exposed, report.unavailable + impact.unavailable
        );
    }
}

#[cfg(test)]
mod tests;
