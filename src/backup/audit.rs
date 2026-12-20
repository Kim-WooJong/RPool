//! Non-destructive snapshot review. Do not open a run journal, repair or publish here.
use super::*;

fn summary(snapshot: &Snapshot) -> Result<(usize, u64)> {
    let mut bytes = 0u64;
    let mut files = 0;
    for entry in snapshot.entries.values() {
        if let Entry::File(file) = entry {
            files += 1;
            bytes = bytes
                .checked_add(file.size)
                .context("logical backup size overflow")?;
        }
    }
    Ok((files, bytes))
}

/// Totals of one fully read snapshot; contains no paths, names or provider data.
pub(super) struct Report {
    pub files: usize,
    pub directories: usize,
    pub bytes: u64,
    pub blobs: usize,
    /// Digest of the index tree (paths, kinds, lengths, BLAKE3), independent of archive IDs.
    pub digest: String,
}

/// Select the snapshot to check. A guard ID must match exactly; neither the guard nor
/// 'latest' ever falls back to an older snapshot.
pub(super) fn resolve(
    store: &Store<'_>,
    name: &str,
    requested: &str,
    expected: Option<&str>,
) -> Result<(Catalog, String)> {
    ensure!(
        requested == "latest" || model::snapshot_id(name, requested),
        "invalid snapshot ID"
    );
    if let Some(expected) = expected {
        ensure!(
            model::snapshot_id(name, expected),
            "invalid expected snapshot ID"
        );
        ensure!(
            requested == "latest" || requested == expected,
            "requested snapshot differs from the expected snapshot"
        );
    }
    let catalog = store.catalog(name, true)?;
    let id = if requested == "latest" {
        catalog
            .indices
            .keys()
            .next_back()
            .context("no visible backup snapshots")?
            .clone()
    } else {
        requested.to_owned()
    };
    if let Some(expected) = expected {
        ensure!(
            id == expected,
            "newest discoverable snapshot is {id}, not the expected {expected}; no older snapshot was checked"
        );
    }
    ensure!(
        catalog.indices.contains_key(&id),
        "snapshot unavailable in the catalog"
    );
    Ok((catalog, id))
}

/// Read every unique payload of one selected snapshot through the restore reader.
pub(super) fn check_payloads(
    store: &Store<'_>,
    name: &str,
    catalog: Catalog,
    id: &str,
) -> Result<Report> {
    let scratch = local::scratch()?;
    let snapshot = load_index(
        store,
        &scratch,
        name,
        id,
        catalog.indices.get(id).context("snapshot unavailable")?,
    )?;
    check_snapshot_payloads(store, &snapshot, &scratch, Some(catalog))
}

/// Verify the very index already checked by the caller, without a second lookup.
pub(super) fn check_snapshot_payloads(
    store: &Store<'_>,
    snapshot: &Snapshot,
    scratch: &PrivateDir,
    mut catalog: Option<Catalog>,
) -> Result<Report> {
    let (files, bytes) = summary(snapshot)?;
    let mut seen = BTreeSet::new();
    for entry in snapshot.entries.values() {
        transfer::checkpoint(store.cancel)?;
        let Entry::File(blob) = entry else { continue };
        let Some(archive) = &blob.archive else {
            continue;
        };
        // model::validate ensures one canonical (length,hash) per archive ID.
        if seen.insert(archive.as_str()) {
            let (_stage, _verified) =
                recovered_blob(store, &snapshot.job, &mut catalog, scratch, blob)?;
        }
    }
    Ok(Report {
        files,
        directories: snapshot.entries.len() - files,
        bytes,
        blobs: seen.len(),
        digest: super::check::inventory_digest(snapshot),
    })
}

/// Read the actual payloads through the restore path, not just manifest sizes.
/// A readable snapshot need not have every parity shard or metadata replica.
pub(super) fn verify(
    store: &Store<'_>,
    name: &str,
    requested: &str,
    expected: Option<&str>,
) -> Result<()> {
    let (catalog, id) = resolve(store, name, requested, expected)?;
    let report = check_payloads(store, name, catalog, &id)?;
    println!("snapshot={id} payloads_readable=true files={} logical_bytes={} unique_blobs={} parity_health=not_assessed", report.files, report.bytes, report.blobs);
    Ok(())
}

/// Timestamp carried by a validated immutable snapshot ID; not a completion or last-use time.
fn issued(job: &str, id: &str) -> Result<u64> {
    ensure!(model::snapshot_id(job, id), "invalid backup ID");
    let part = id
        .rsplit('-')
        .nth(1)
        .context("missing snapshot timestamp")?;
    Ok(u64::from_str_radix(part, 16)? / 1000)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Policy {
    keep: usize,
    max_age: u64,
    budget: Option<u64>,
}
impl Policy {
    fn new(keep: usize, days: u64, budget: Option<u64>) -> Result<Self> {
        ensure!(
            keep > 0 && days > 0 && budget != Some(0),
            "retention limits must be positive"
        );
        Ok(Self {
            keep,
            max_age: days.checked_mul(86400).context("retention age overflow")?,
            budget,
        })
    }
    fn flag(self, rank: usize, age: u64, logical_total: u64) -> bool {
        rank >= self.keep
            && (age > self.max_age || self.budget.is_some_and(|limit| logical_total > limit))
    }
}

/// No reachability or reclamation claims. Scope is the visible indexes only;
/// older snapshots can share every one of their physical blobs with newer ones.
pub(super) fn retention(
    store: &Store<'_>,
    job: &str,
    keep: usize,
    days: u64,
    budget: Option<u64>,
) -> Result<()> {
    let view = retention_view(store, job, keep, days, budget)?;
    println!("preview_only=true visible_indexes={} logical_bytes={} newest_protected_bytes={} protected_over_budget={} review_count={} deleted=0 payloads_verified=false",
        view.visible, view.bytes, view.protected, view.over_budget, view.flagged.len());
    for id in view.flagged {
        println!("review_snapshot={id}");
    }
    Ok(())
}

/// Shared, read-only policy result. It is never a deletion plan.
pub(super) struct RetentionView {
    pub visible: usize,
    pub bytes: u64,
    pub protected: u64,
    pub over_budget: bool,
    pub flagged: Vec<String>,
}

/// Both terminal and machine clients use this one catalog and ranking policy.
pub(super) fn retention_view(
    store: &Store<'_>,
    job: &str,
    keep: usize,
    days: u64,
    budget: Option<u64>,
) -> Result<RetentionView> {
    let policy = Policy::new(keep, days, budget)?;
    let catalog = store.catalog(job, true)?;
    let scratch = local::scratch()?;
    let now = crate::utils::now_unix();
    let mut total = 0u64;
    let mut protected = 0u64;
    let mut flagged = Vec::new();
    for (rank, (id, copies)) in catalog.indices.iter().rev().enumerate() {
        let age = now
            .checked_sub(issued(job, id)?)
            .context("future snapshot ID; check clocks")?;
        let (_, bytes) = summary(&load_index(store, &scratch, job, id, copies)?)?;
        total = total
            .checked_add(bytes)
            .context("logical retention size overflow")?;
        if rank < keep {
            protected = total;
        }
        if policy.flag(rank, age, total) {
            flagged.push(id.clone());
        }
    }
    Ok(RetentionView {
        visible: catalog.indices.len(),
        bytes: total,
        protected,
        over_budget: budget.is_some_and(|b| protected > b),
        flagged,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retention_protects_minimum_even_over_budget_and_rejects_zero() {
        let p = Policy::new(2, 1, Some(10)).unwrap();
        assert!(!p.flag(1, 1000000, 20));
        assert!(!p.flag(2, 86400, 10));
        assert!(p.flag(2, 86401, 10));
        assert!(p.flag(2, 7, 11));
        assert!(Policy::new(0, 1, None).is_err());
        assert!(Policy::new(1, 0, None).is_err());
        assert!(Policy::new(1, 1, Some(0)).is_err());
        assert!(Policy::new(1, u64::MAX, None).is_err());
    }
    #[test]
    fn timestamp_is_bound_to_exact_job_and_id() {
        let id = format!("bki-v1-test-job-00000000000007d0-{}", "1".repeat(32));
        assert_eq!(issued("test-job", &id).unwrap(), 2);
        assert!(issued("job", &id).is_err());
    }
}
