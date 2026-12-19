//! Protection evidence over the committed projection (not local pending data).
use super::{policy, Check};
use crate::manifest::{data_shards, manifest_fingerprint, validate_manifest};
use crate::migration::{drive_generations, drive_journal};
use crate::mount::{
    history_bridge::Event, metadata_browse::{self, Snapshot}, metadata_checkpoint as checkpoints,
    metadata_checkpoint_model::Family, metadata_pool, peer_projection,
};
use crate::prelude::*;
use crate::storage::{admin::{BackendAdmin, RcloneAdmin, RemoteCatalog}, reader::StorageReader};

/// The subset of the on-disk workspace binding needed for a read-only audit.
#[derive(Deserialize)]
struct Binding {
    version: u32,
    pool: String,
    policy: PoolDefinition,
    metadata_roots: Vec<String>,
    #[serde(default)]
    epoch: Option<String>,
}

/// Accept only the epoch syntax used by the mount's workspace binding.
fn valid_epoch(epoch: &str) -> bool {
    epoch.len() == 64 && epoch.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Result of selecting and projecting a confirmed public generation.
struct Published {
    epoch: Option<String>,
    projection: peer_projection::Projection,
    excluded_partial_tail_events: usize,
}

#[derive(Clone, Copy)]
enum Diagnostics { Legacy, Private }

/// Fetch published checkpoint/event metadata without opening a workspace or saving a cache.
fn published(rclone: &str, pool: &str, policy: &PoolDefinition, workspace: Option<&Path>, diagnostics: Diagnostics)
    -> Result<Published>
{
    let binding = workspace.map(|root| {
        let binding: Binding = crate::utils::read_json(&root.join("virtual.json"))
            .map_err(|_| anyhow!("unable to read the online workspace binding"))?;
        anyhow::ensure!(binding.version == 6 && binding.pool == pool
            && binding.epoch.as_deref().is_none_or(valid_epoch),
            "workspace is not bound to this pool's supported online format");
        Ok::<_, anyhow::Error>(binding)
    }).transpose()?;

    let generations = crate::pool::browse_generations::discover_strict(rclone, pool, &policy.remotes)
        .map_err(|_| anyhow!("unable to list all pool metadata replicas"))?;
    let known = match diagnostics {
        Diagnostics::Legacy => drive_journal::known_strict(rclone, pool),
        Diagnostics::Private => drive_journal::known_strict_quiet(rclone, pool, policy),
    }
        .map_err(|_| anyhow!("unable to verify published migrations on all journal replicas"))?;
    let mut generations = drive_generations::effective(generations, &known).into_iter();
    let selected = match &binding {
        Some(b) => generations.find(|g| g.epoch == b.epoch)
            .context("workspace generation is not confirmed public/current (check adoption)")?,
        None => generations.next().context("no confirmed published drive generation")?,
    };
    let epoch = selected.epoch;
    anyhow::ensure!(epoch.as_deref().is_none_or(valid_epoch), "invalid published metadata epoch");
    let roots = metadata_browse::generation_roots(pool, policy, epoch.as_deref())
        .map_err(|_| anyhow!("unable to resolve pool metadata roots"))?;
    if let Some(b) = binding {
        let actual: BTreeSet<&str> = b.metadata_roots.iter().map(String::as_str).collect();
        let current: BTreeSet<&str> = roots.iter().map(String::as_str).collect();
        anyhow::ensure!(actual == current && b.policy.native_crypt == policy.native_crypt,
            "workspace metadata binding and current pool layout disagree; reconcile before audit");
    }
    let (events, excluded_partial_tail_events) = confirmed_events(rclone, &roots, policy.native_crypt, diagnostics)?;
    let projection = peer_projection::project(&events)
        .map_err(|_| anyhow!("unable to project confirmed events; retry after publication or compaction settles"))?;
    Ok(Published { epoch, projection, excluded_partial_tail_events })
}

/// Do not confuse the normal browse union with completed publication. Confirm
/// tail objects by all-replica listing and accept only fully listed checkpoints.
/// Read/hash one valid copy of each content-addressed record (not a replica scrub).
fn confirmed_events(rclone: &str, roots: &[String], native_crypt: bool, diagnostics: Diagnostics)
    -> Result<(BTreeMap<String, Event>, usize)>
{
    anyhow::ensure!(!roots.is_empty(), "no configured metadata replicas");
    let family = Family::v6();
    let dirs = metadata_pool::replica_dirs(rclone, roots, native_crypt, &family)
        .map_err(|_| anyhow!("unable to open published metadata replicas"))?;
    let replicas: Vec<_> = dirs.iter().map(|d| d.replica()).collect();
    let records: Vec<_> = replicas.iter().map(|r| r.records[0]).collect();
    let listing = checkpoints::list_all(&records)
        .map_err(|_| anyhow!("unable to list all published event replicas consistently"))?;
    let gate = listing.contains_key(&family.gate_id());
    let mut cache = Snapshot::default().checkpoints;
    let mut checkpointed = BTreeMap::new();
    let mut sink = |kind: &str, id: &str, text: &str| {
        anyhow::ensure!(kind == "events", "unexpected v6 checkpoint record kind");
        let event = verified_event(id, text.as_bytes())?;
        checkpointed.insert(id.to_owned(), event);
        Ok(())
    };
    let survey = match diagnostics {
        Diagnostics::Legacy => checkpoints::survey(&family, &replicas, &mut cache, &mut sink),
        Diagnostics::Private => checkpoints::survey_quiet(&family, &replicas, &mut cache, &mut sink),
    }.map_err(|_| anyhow!("unable to survey published checkpoints"))?;
    let complete_heads: Vec<_> = survey.heads.iter()
        .filter(|(id, _)| survey.everywhere(id, replicas.len())).collect();
    anyhow::ensure!(!gate || (survey.broken == 0 && !complete_heads.is_empty()
        && survey.heads.len() == complete_heads.len()),
        "compacted namespace lacks fully replicated and validated checkpoint evidence");
    let mut covered = BTreeSet::new();
    for (_, head) in complete_heads {
        if let Some(ids) = checkpoints::covered_by(head, &cache).remove("events") {
            covered.extend(ids);
        }
    }
    checkpointed.retain(|id, _| covered.contains(id));
    anyhow::ensure!(checkpointed.len() == covered.len(), "checkpoint is missing confirmed events");
    let gate_id = family.gate_id();
    let mut excluded = 0;
    for (id, (_, holders)) in &listing {
        if id == &gate_id || checkpointed.contains_key(id) { continue; }
        if holders.len() != replicas.len() { excluded += 1; continue; }
        checkpoints::read_any(&records, &listing, id, |bytes| {
            checkpointed.insert(id.clone(), verified_event(id, bytes)?);
            Ok(())
        }).map_err(|_| anyhow!("unable to verify a fully listed published event"))?;
    }
    Ok((checkpointed, excluded))
}

/// Parse the on-wire event with the same validation and identity rule as pool browse.
fn verified_event(id: &str, bytes: &[u8]) -> Result<Event> {
    let event: Event = serde_json::from_slice(bytes)?;
    event.validate()?;
    anyhow::ensure!(event.id()? == id, "published event id mismatch");
    Ok(event)
}

/// Observed availability of one slot; size-only OK is interpreted at report scope.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Evidence { Good, Missing, BadSize, Corrupt, Unknown }

/// Slot and locally known physical grouping (neither label is emitted).
struct Observed {
    index: u32,
    evidence: Evidence,
    backing: Option<String>,
    domain: Option<String>,
    address: String,
}

/// Read each raw object/expected size/hash only once; retain no provider error text.
struct Audit {
    reader: StorageReader,
    catalog: Option<RemoteCatalog>,
    check: Check,
    probes: std::collections::HashMap<(String, u64, String), Evidence>,
}

impl Audit {
    /// Probe a manifest shard and resolve name-only crypt aliases and known outage scopes.
    fn observe(&mut self, shard: &Shard) -> Observed {
        let evidence = if matches!(self.check, Check::Metadata) {
            Evidence::Unknown
        } else {
            let key = (shard.object.clone(), shard.size, shard.blake3.clone());
            let reader = &self.reader;
            let full = matches!(self.check, Check::Full);
            *self.probes.entry(key).or_insert_with(|| match reader.probe(shard, full) {
                Probe::Ok => Evidence::Good,
                Probe::Missing => Evidence::Missing,
                Probe::BadSize { .. } => Evidence::BadSize,
                Probe::Corrupt { .. } => Evidence::Corrupt,
                Probe::Error(_) => Evidence::Unknown,
            })
        };
        let address = self.catalog.as_ref().and_then(|c| c.canonical_crypt_address(&shard.object).ok())
            .unwrap_or_else(|| shard.object.clone());
        let backing = self.catalog.as_ref().and_then(|c| c.placement_target(&shard.object).ok());
        let domain = self.catalog.as_ref().and_then(|c| c.capacity(&shard.object).ok())
            .and_then(|b| b.failure_domain).map(|d| d.as_str().to_owned());
        Observed { index: shard.index, evidence, backing, domain, address }
    }
}

/// A dependency unit: coded group, or single uncoded data shard.
struct Unit<'a> {
    shards: Vec<&'a Shard>,
    needed: usize,
    observations: Option<Vec<Observed>>,
}

/// Indexed data extents and shared observations for one archive or pack.
struct Archive<'a> {
    number: usize,
    data: Vec<&'a Shard>,
    coded: bool,
    units: BTreeMap<u32, Unit<'a>>,
}

impl<'a> Archive<'a> {
    /// Validate before indexing; for shortened RS groups only real data slots are required.
    fn new(number: usize, manifest: &'a Manifest) -> Result<Self> {
        validate_manifest(manifest).map_err(|_| anyhow!("invalid published shard layout"))?;
        let coded = manifest.coding.is_some();
        let mut units = BTreeMap::<u32, Unit<'_>>::new();
        for shard in &manifest.shards {
            let id = if coded { shard.group } else { shard.index };
            let u = units.entry(id).or_insert_with(|| Unit { shards: Vec::new(), needed: 0, observations: None });
            u.shards.push(shard);
            if !coded || shard.kind == ShardKind::Data { u.needed += 1; }
        }
        // Legacy v1 uses every shard as data, irrespective of absent role metadata.
        let data = if coded { data_shards(manifest) } else { manifest.shards.iter().collect() };
        Ok(Self { number, data, coded, units })
    }

    /// Required data slots for exactly the member's byte range; parity is group-wide.
    fn dependencies(&self, start: u64, end: u64) -> BTreeMap<u32, BTreeSet<u32>> {
        let mut deps = BTreeMap::<u32, BTreeSet<u32>>::new();
        if start < end {
            let first = self.data.partition_point(|s| s.offset + s.size <= start);
            for s in self.data[first..].iter().take_while(|s| s.offset < end) {
                if s.size > 0 {
                    deps.entry(if self.coded { s.group } else { s.index }).or_default().insert(s.index);
                }
            }
        }
        deps
    }
}

/// Can every needed slot be read directly, or can the group reconstruct them?
fn readable(slots: &[Observed], needed: usize, direct: &BTreeSet<u32>,
    possible: bool, lost: impl Fn(&Observed) -> bool) -> bool
{
    let good = |s: &&Observed| (s.evidence == Evidence::Good
        || (possible && s.evidence == Evidence::Unknown)) && !lost(s);
    let mut survivors = slots.iter().filter(good);
    let mut available = 0;
    let mut direct_available = 0;
    for s in &mut survivors {
        available += 1;
        direct_available += direct.contains(&s.index) as usize;
    }
    available >= needed || direct_available == direct.len()
}

/// Readability at the selected evidence level, including direct-only pack members.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Readability { Readable, Unconfirmed, Unrecoverable }

/// Effect of losing any one backing account or declared failure domain.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Outage { SurvivesOne, Unconfirmed, FailsOne, NotApplicable }

/// Only diagnostic IDs/counts, no remote name/address, domain label or provider text.
#[derive(Serialize)]
struct Gap {
    unit: u32,
    required_rs_slots: usize,
    required_file_slots: usize,
    available: usize,
    missing: usize,
    bad_size: usize,
    corrupt: usize,
    unchecked: usize,
    group_below_recovery_threshold: bool,
    barely: bool,
    duplicate_object_slots: bool,
    unknown_failure_identity: bool,
    readability: Readability,
    one_outage: Outage,
}

/// Compare known losses against optimistic survivors and unknown co-location
/// against guaranteed survivors. A quota identity is not a failure domain.
fn one_outage(slots: &[Observed], needed: usize, direct: &BTreeSet<u32>, base: Readability) -> Outage {
    if base == Readability::Unrecoverable { return Outage::NotApplicable; }
    let domains: BTreeSet<_> = slots.iter().filter_map(|s| s.domain.as_deref()).collect();
    let backings: BTreeSet<_> = slots.iter().filter_map(|s| s.backing.as_deref()).collect();
    for d in &domains {
        if !readable(slots, needed, direct, true, |s| s.domain.as_deref() == Some(*d)) {
            return Outage::FailsOne;
        }
    }
    if backings.iter().any(|&b| !readable(slots, needed, direct, true, |s| s.backing.as_deref() == Some(b))) {
        return Outage::FailsOne;
    }
    // Unresolved backing could alias any of the known backings.
    if backings.iter().any(|&b| !readable(slots, needed, direct, false, |s|
        s.backing.as_deref().is_none_or(|v| v == b))) {
        return Outage::Unconfirmed;
    }
    if !readable(slots, needed, direct, false, |s| s.domain.is_none() || s.backing.is_none())
        || domains.iter().any(|d| !readable(slots, needed, direct, false, |s|
            s.domain.as_deref().is_none_or(|v| v == *d)))
    { Outage::Unconfirmed } else { Outage::SurvivesOne }
}

/// Return a group row only when there is a protection or evidence gap.
fn gap(unit: u32, slots: &[Observed], needed: usize, direct: &BTreeSet<u32>) -> Option<Gap> {
    let count = |e| slots.iter().filter(|s| s.evidence == e).count();
    let readability = if readable(slots, needed, direct, false, |_| false) { Readability::Readable }
        else if readable(slots, needed, direct, true, |_| false) { Readability::Unconfirmed }
        else { Readability::Unrecoverable };
    let one_outage = one_outage(slots, needed, direct, readability);
    let available = count(Evidence::Good);
    let row = Gap {
        unit, required_rs_slots: needed, required_file_slots: direct.len(), available,
        missing: count(Evidence::Missing), bad_size: count(Evidence::BadSize),
        corrupt: count(Evidence::Corrupt), unchecked: count(Evidence::Unknown),
        group_below_recovery_threshold: available < needed,
        barely: readability == Readability::Readable && available <= needed,
        duplicate_object_slots: slots.iter().map(|s| s.address.as_str()).collect::<BTreeSet<_>>().len() < slots.len(),
        unknown_failure_identity: slots.iter().any(|s| s.domain.is_none() || s.backing.is_none()),
        readability, one_outage,
    };
    (row.available < slots.len() || row.barely || row.duplicate_object_slots || row.unknown_failure_identity
        || row.one_outage != Outage::SurvivesOne).then_some(row)
}

/// Visible revision and its groups with gaps; archive number is local to this report.
#[derive(Serialize)]
struct FileGap<'a> {
    path: &'a str,
    revision: &'a str,
    archive: usize,
    packed: bool,
    unit_kind: &'static str,
    readability: Readability,
    one_outage: Outage,
    gaps: Vec<Gap>,
}

/// Report scope and affected files; only request-relevant paths are printed.
#[derive(Serialize)]
struct Report<'a> {
    epoch: Option<String>,
    check: Check,
    hash_requested: bool,
    catalog_available: bool,
    checked_files: usize,
    excluded_partial_tail_events: usize,
    files_with_gaps: Vec<FileGap<'a>>,
}

/// Inspect the published view and project its typed result without copying its identifiers.
fn inspect<T>(rclone: &str, pool: &str, workspace: Option<&Path>, path: Option<&str>, check: Check,
    diagnostics: Diagnostics, project: impl FnOnce(Report<'_>) -> Result<T>) -> Result<T> {
    let policy = policy(pool)?;
    let Published { epoch, projection, excluded_partial_tail_events } = published(rclone, pool, &policy, workspace, diagnostics)?;
    let path = path.map(|p| p.trim_start_matches('/'));
    if let Some(p) = path {
        anyhow::ensure!(projection.files.contains_key(p), "requested path has no visible published file");
    }
    let mut audit = Audit { reader: StorageReader::rclone(rclone),
        catalog: RcloneAdmin::inherited(rclone).catalog().ok(), check, probes: Default::default() };
    let mut report = Report { epoch, check, hash_requested: matches!(check, Check::Full),
        catalog_available: audit.catalog.is_some(), checked_files: 0,
        excluded_partial_tail_events, files_with_gaps: Vec::new() };
    let mut archives = std::collections::HashMap::new();
    for (visible, resolved) in &projection.files {
        if path.is_some_and(|p| p != visible.as_str()) { continue; }
        let content = resolved.event.content.as_ref().context("visible revision has no payload")?;
        let manifest = &content.manifest;
        let key = manifest_fingerprint(manifest).map_err(|_| anyhow!("unable to identify published archive"))?;
        let number = archives.len() + 1;
        let archive = match archives.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => e.insert(Archive::new(number, manifest)?),
        };
        let start = content.offset();
        let end = start.checked_add(content.size).filter(|end| *end <= manifest.original_size)
            .context("invalid published member extent")?;
        let mut gaps = Vec::new();
        for (id, direct) in archive.dependencies(start, end) {
            let unit = archive.units.get_mut(&id).context("missing recovery unit in published layout")?;
            let needed = unit.needed;
            let slots = {
                let Unit { shards, observations, .. } = unit;
                observations.get_or_insert_with(|| shards.iter().map(|s| audit.observe(s)).collect())
            };
            gaps.extend(gap(id, slots, needed, &direct));
        }
        report.checked_files += 1;
        if !gaps.is_empty() {
            let readability = if gaps.iter().any(|g| g.readability == Readability::Unrecoverable) {
                Readability::Unrecoverable
            } else if gaps.iter().any(|g| g.readability == Readability::Unconfirmed) {
                Readability::Unconfirmed
            } else { Readability::Readable };
            let one_outage = if readability == Readability::Unrecoverable { Outage::NotApplicable }
                else if gaps.iter().any(|g| g.one_outage == Outage::FailsOne) { Outage::FailsOne }
                else if gaps.iter().any(|g| g.one_outage == Outage::Unconfirmed) { Outage::Unconfirmed }
                else { Outage::SurvivesOne };
            report.files_with_gaps.push(FileGap { path: visible, revision: &resolved.event_id,
                archive: archive.number, packed: content.pack.is_some(), readability, one_outage,
                unit_kind: if archive.coded { "coding-group" } else { "data-shard" }, gaps });
        }
    }
    project(report)
}

/// Legacy report. Neither file contents nor addresses are printed.
pub(super) fn run(rclone: &str, pool: &str, workspace: Option<&Path>, path: Option<&str>, check: Check) -> Result<()> {
    inspect(rclone, pool, workspace, path, check, Diagnostics::Legacy, |report| {
        println!("{}", serde_json::to_string_pretty(&report)?);
        Ok(())
    })
}

/// Count affected files by evidence, never archive IDs, epochs or revision IDs.
fn summary(report: Report<'_>) -> Result<serde_json::Value> {
    let count_readability = |status| report.files_with_gaps.iter().filter(|f| f.readability == status).count();
    let count_outage = |status| report.files_with_gaps.iter().filter(|f| f.one_outage == status).count();
    Ok(serde_json::json!({
        "check": report.check,
        "hash_requested": report.hash_requested,
        "catalog_available": report.catalog_available,
        "checked_files": report.checked_files,
        "excluded_partial_tail_events": report.excluded_partial_tail_events,
        "files_with_gaps": report.files_with_gaps.len(),
        "gap_file_readability": {
            "readable": count_readability(Readability::Readable),
            "unconfirmed": count_readability(Readability::Unconfirmed),
            "unrecoverable": count_readability(Readability::Unrecoverable),
        },
        "gap_file_one_outage": {
            "survives_one": count_outage(Outage::SurvivesOne),
            "unconfirmed": count_outage(Outage::Unconfirmed),
            "fails_one": count_outage(Outage::FailsOne),
            "not_applicable": count_outage(Outage::NotApplicable),
        },
    }))
}

pub(super) fn query(rclone: &str, pool: &str, workspace: Option<&Path>, path: Option<&str>, check: Check) -> Result<serde_json::Value> {
    inspect(rclone, pool, workspace, path, check, Diagnostics::Private, summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(index: u32, evidence: Evidence, backing: &str, domain: Option<&str>) -> Observed {
        Observed { index, evidence, backing: Some(backing.into()), domain: domain.map(str::to_owned), address: index.to_string() }
    }

    #[test]
    fn intact_pack_member_does_not_need_to_reconstruct_unrelated_slots() {
        let slots = [slot(0, Evidence::Good, "a", Some("a")), slot(1, Evidence::Missing, "b", Some("b"))];
        let row = gap(4, &slots, 2, &BTreeSet::from([0])).unwrap();
        assert!(row.readability == Readability::Readable && row.group_below_recovery_threshold);
        assert!(row.barely && row.one_outage == Outage::FailsOne);
    }

    #[test]
    fn same_backing_aliases_can_fail_even_without_failure_labels() {
        let slots = [slot(0, Evidence::Good, "a", None), slot(1, Evidence::Good, "a", None),
            slot(2, Evidence::Good, "b", Some("b"))];
        let row = gap(0, &slots, 2, &BTreeSet::from([0, 1])).unwrap();
        assert!(row.one_outage == Outage::FailsOne && row.unknown_failure_identity);
    }

    #[test]
    fn unknown_slots_are_not_confirmed_missing() {
        let slots = [slot(0, Evidence::Unknown, "a", Some("a")), slot(1, Evidence::Missing, "b", Some("b"))];
        let row = gap(0, &slots, 1, &BTreeSet::from([0])).unwrap();
        assert!(row.readability == Readability::Unconfirmed);
        assert_eq!((row.unchecked, row.missing, row.corrupt), (1, 1, 0));
    }

    #[test]
    fn assistant_counts_file_statuses_without_identifiers() {
        let data = summary(Report {
            epoch: Some("private-epoch".into()),
            check: Check::Size,
            hash_requested: false,
            catalog_available: true,
            checked_files: 2,
            excluded_partial_tail_events: 3,
            files_with_gaps: vec![FileGap {
                path: "private-path", revision: "private-revision", archive: 7, packed: false,
                unit_kind: "data-shard", readability: Readability::Unrecoverable,
                one_outage: Outage::NotApplicable, gaps: Vec::new(),
            }],
        }).unwrap();
        assert_eq!(data["checked_files"], 2);
        assert_eq!(data["files_with_gaps"], 1);
        assert_eq!(data["gap_file_readability"]["unrecoverable"], 1);
        assert_eq!(data["gap_file_one_outage"]["not_applicable"], 1);
        assert!(!data.to_string().contains("private-"));
    }
}
