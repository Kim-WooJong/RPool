//! Restore drill and periodic read-only verification. Neither command writes to
//! the pool, deletes anything, prunes, scrubs, repairs or falls back to another
//! snapshot. Local writes are limited to the private scratch folder, the new
//! restore target (restore-drill only) and the check receipts.
use super::{
    audit,
    check::{self, Checks, Kind, Receipt, Totals},
    load_snapshot, local,
    model::Entry,
    restore_entries, *,
};

/// Walk the restored tree and compare it, entry by entry, with the index. Every file
/// is read back from disk and compared by length and full BLAKE3; extra or missing
/// entries and type changes fail. Counts come from the comparison, not the index.
fn compare_restored(root: &LocalRoot, expected: &check::Tree) -> Result<(u64, u64, u64)> {
    let mut seen = BTreeSet::new();
    let (mut files, mut directories, mut bytes) = (0u64, 0u64, 0u64);
    local::walk(root, |relative, file| {
        let want = expected
            .get(relative)
            .with_context(|| format!("restored tree has an unexpected entry {relative:?}"))?;
        ensure!(
            seen.insert(relative.to_owned()),
            "restored tree lists an entry twice: {relative:?}"
        );
        match (want, file) {
            (None, None) => directories += 1,
            (Some((size, hash)), Some(file)) => {
                let (length, digest) = local::digest(file)
                    .with_context(|| format!("read back restored file {relative:?}"))?;
                ensure!(
                    length == *size && &digest == hash,
                    "restored file length or BLAKE3 differs from the index: {relative:?}"
                );
                files += 1;
                bytes = bytes
                    .checked_add(length)
                    .context("restored byte count overflow")?;
            }
            _ => bail!("restored entry type differs from the index: {relative:?}"),
        }
        Ok(())
    })?;
    ensure!(
        seen.len() == expected.len(),
        "restored tree is missing {} index entries",
        expected.len() - seen.len()
    );
    Ok((files, directories, bytes))
}

/// Best effort: a lost bookkeeping write must not hide the check's own result.
fn note_attempt(checks: &Checks, receipt: &Receipt) {
    if let Err(error) = checks.record_attempt(receipt) {
        eprintln!("[backup] could not record the last attempt: {error:#}");
    }
}

/// Restore one exact snapshot into a new folder, read every restored file back and
/// compare it with the index. On failure the target is kept (never deleted or reused).
pub(super) fn restore_drill(
    store: &Store<'_>,
    pool: &str,
    name: &str,
    id: &str,
    expect_snapshot: Option<&str>,
    expect_digest: Option<&str>,
    to: &Path,
) -> Result<()> {
    ensure!(
        model::snapshot_id(name, id),
        "restore-drill needs an exact snapshot ID for this backup NAME ('latest' is not accepted)"
    );
    if let Some(expected) = expect_snapshot {
        ensure!(
            expected == id,
            "the snapshot ID differs from --expect-snapshot; nothing was restored"
        );
    }
    if let Some(digest) = expect_digest {
        ensure!(
            check::is_hex64(digest),
            "--expect-inventory-digest must be 64 lowercase hex characters"
        );
    }
    let checks = Checks::locked(pool, name)?;
    let started = crate::utils::now_unix();
    let mut stage = "index";
    let result = (|| -> Result<(Totals, String)> {
        let scratch = local::scratch()?;
        let (snapshot, mut catalog) = load_snapshot(store, &scratch, name, id)?;
        let digest = check::inventory_digest(&snapshot);
        if let Some(want) = expect_digest {
            ensure!(
                want == digest,
                "the index inventory digest differs from --expect-inventory-digest; nothing was restored"
            );
        }
        let expected = check::expected_tree(&snapshot);
        let unique_blobs = snapshot
            .entries
            .values()
            .filter_map(|entry| match entry {
                Entry::File(blob) => blob.archive.as_deref(),
                Entry::Directory => None,
            })
            .collect::<BTreeSet<_>>()
            .len() as u64;
        stage = "target";
        let root = local::restore_root(to)?;
        let target = check::target_id(root.path());
        stage = "restore";
        restore_entries(store, &mut catalog, &scratch, &root, snapshot).with_context(|| {
            format!(
                "restore incomplete; only files verified so far may exist in {}",
                root.path().display()
            )
        })?;
        stage = "compare";
        let (files, directories, logical_bytes) = compare_restored(&root, &expected)?;
        Ok((
            Totals {
                files,
                directories,
                logical_bytes,
                unique_blobs,
                digest,
            },
            target,
        ))
    })();
    let begin = Receipt::begin(Kind::RestoreDrill, name, id, started);
    match result {
        Ok((totals, target)) => {
            let receipt = begin.passed(
                id,
                check::RESTORED,
                &totals,
                Some(target.clone()),
                crate::utils::now_unix(),
            );
            let file = checks
                .record_success(&receipt)
                .with_context(|| {
                    format!("restore drill of {id} passed, but its success receipt was not recorded")
                })?;
            note_attempt(&checks, &receipt);
            println!(
                "restore_drill=ok snapshot={id} integrity={} files={} directories={} logical_bytes={} unique_blobs={} inventory_digest={} target_id={target} verified_unix={} receipt={file}",
                check::RESTORED,
                totals.files,
                totals.directories,
                totals.logical_bytes,
                totals.unique_blobs,
                totals.digest,
                receipt.finished_unix,
            );
            Ok(())
        }
        Err(error) => {
            let receipt = begin.failed(Some(id), stage, crate::utils::now_unix());
            note_attempt(&checks, &receipt);
            Err(error.context(format!(
                "restore drill of {id} failed at stage {stage}; any partly restored target was left in place for inspection and must not be reused"
            )))
        }
    }
}

enum Done {
    Already(Receipt),
    Verified(audit::Report),
}

/// Read-only verification at most once per period. An existing success receipt for
/// the same snapshot at or after `since_unix` is accepted without reading payloads.
pub(super) fn verify_due(
    store: &Store<'_>,
    pool: &str,
    name: &str,
    requested: &str,
    expect_snapshot: Option<&str>,
    since_unix: u64,
) -> Result<()> {
    let now = crate::utils::now_unix();
    ensure!(
        since_unix > 0 && since_unix <= now,
        "--since-unix must be positive and not in the future"
    );
    let exact = requested != "latest";
    ensure!(
        !exact || model::snapshot_id(name, requested),
        "invalid snapshot ID"
    );
    if let Some(expected) = expect_snapshot {
        ensure!(
            model::snapshot_id(name, expected),
            "invalid expected snapshot ID"
        );
        ensure!(
            !exact || expected == requested,
            "the requested snapshot differs from --expect-snapshot"
        );
    }
    let checks = Checks::locked(pool, name)?;
    if exact {
        if let Some(prior) = checks.find_ok(Kind::Verify, requested, since_unix, now)? {
            report_already(requested, &prior);
            return Ok(());
        }
    }
    let mut stage = "catalog";
    let mut selected: Option<String> = None;
    let result = (|| -> Result<Done> {
        let (catalog, id) = audit::resolve(store, name, requested, expect_snapshot)?;
        selected = Some(id.clone());
        if !exact {
            if let Some(prior) = checks.find_ok(Kind::Verify, &id, since_unix, now)? {
                return Ok(Done::Already(prior));
            }
        }
        stage = "payloads";
        Ok(Done::Verified(audit::check_payloads(
            store, name, catalog, &id,
        )?))
    })();
    let begin = Receipt::begin(Kind::Verify, name, requested, now);
    match result {
        Ok(Done::Already(prior)) => {
            let id = selected.as_deref().unwrap_or(requested);
            report_already(id, &prior);
            Ok(())
        }
        Ok(Done::Verified(report)) => {
            let id = selected.context("selected snapshot is unknown")?;
            let totals = Totals {
                files: report.files as u64,
                directories: report.directories as u64,
                logical_bytes: report.bytes,
                unique_blobs: report.blobs as u64,
                digest: report.digest,
            };
            let receipt = begin.passed(
                &id,
                check::READABLE,
                &totals,
                None,
                crate::utils::now_unix(),
            );
            let file = checks.record_success(&receipt).with_context(|| {
                format!("verification of {id} passed, but its success receipt was not recorded")
            })?;
            note_attempt(&checks, &receipt);
            println!(
                "snapshot={id} verify_due=verified integrity={} payloads_readable=true files={} directories={} logical_bytes={} unique_blobs={} inventory_digest={} parity_health=not_assessed verified_unix={} receipt={file}",
                check::READABLE,
                totals.files,
                totals.directories,
                totals.logical_bytes,
                totals.unique_blobs,
                totals.digest,
                receipt.finished_unix,
            );
            Ok(())
        }
        Err(error) => {
            let receipt = begin.failed(selected.as_deref(), stage, crate::utils::now_unix());
            note_attempt(&checks, &receipt);
            Err(error.context(format!(
                "verify-due failed at stage {stage}; no success receipt was recorded"
            )))
        }
    }
}

fn report_already(id: &str, prior: &Receipt) {
    println!(
        "snapshot={id} verify_due=already_verified integrity={} verified_unix={} payloads_read=false",
        prior.integrity.as_deref().unwrap_or(check::READABLE),
        prior.finished_unix
    );
}
