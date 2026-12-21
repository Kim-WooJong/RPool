//! Opt-in, operator-only content preview. It never creates a plan, consent,
//! label or move and is not reachable from the assistant interface.
//!
//! Only after an explicit `allow_text` flag, it reads a few small, published,
//! non-conflicting plain-text revisions into memory, verifies their exact
//! length and BLAKE3 digest and returns one fixed category per document.
//! It never uses the mount cache, export scratch, preview staging, whole-pack
//! downloads, parity recovery, retries, logs, persistence or a remote model.

/// Local lexical rules; only constant labels leave the module.
mod topics;
#[cfg(test)]
mod tests;

use super::{rules, By, Problem, Query};
use crate::collections::Target;
use crate::models::{Manifest, Shard};
use crate::mount::history_bridge::Content;
use crate::pool::{
    browse::PoolBrowse,
    browse_local::{self, MountedRead, MountedStamp},
};
use crate::storage::reader::StorageReader;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// Largest logical document whose body may be read; never an archive size.
const MAX_FILE: u64 = 64 * 1024;
/// Verified body bytes per request, summed over all documents.
const MAX_TOTAL: u64 = 512 * 1024;
/// Documents whose bodies may be fetched per request.
const MAX_PROBES: usize = 24;
/// Exact shard range requests per request.
const MAX_RANGES: usize = 48;
/// Exact shard range requests per document.
const MAX_FILE_RANGES: usize = 4;
/// Larger manifests (e.g. big packs) are held instead of validated.
const MAX_MANIFEST_SHARDS: usize = 1024;
/// Eligible in-scope entries examined; the remainder is reported as `more`.
const MAX_SCAN: usize = 4096;
/// Wall-clock budget for all body reads together.
const READ_BUDGET: Duration = Duration::from_secs(45);

/// One classified document. Contains no text, excerpt, digest or revision.
pub(crate) struct Finding {
    /// Exact published logical path, never a host path.
    pub path: String,
    /// One fixed Korean category from the local rule table.
    pub category: String,
    /// Verified logical size in bytes.
    pub size: u64,
}

/// Private, display-only result. Never a source of consent or write authority.
pub(crate) struct Report {
    /// Positively classified documents, sorted by path.
    pub rows: Vec<Finding>,
    /// Matching entries not classified: ineligible, unsafe, sensitive,
    /// unverifiable as a unique published revision, or ambiguous text.
    pub held: usize,
    /// Eligible entries not read because a request budget was exhausted.
    pub more: usize,
    /// Verified body bytes read for this report.
    pub bytes: u64,
}

/// One strictly published candidate from a single projection.
struct Candidate {
    /// Immutable event identity.
    revision: String,
    /// Logical path, never an OS path.
    path: String,
    /// Recorded content, including its own digest and size.
    content: Content,
}

/// One exact byte range inside one ordinary data shard of the selected archive.
struct Span<'a> {
    shard: &'a Shard,
    /// Offset inside the shard object.
    start: u64,
    /// Exact number of bytes requested.
    len: u64,
}

/// Request-wide limits, charged before any body read.
#[derive(Default)]
struct Budget {
    probes: usize,
    ranges: usize,
    bytes: u64,
}

impl Budget {
    fn exhausted(&self) -> bool {
        self.probes >= MAX_PROBES || self.ranges >= MAX_RANGES || self.bytes >= MAX_TOTAL
    }

    fn admit(&mut self, size: u64, ranges: usize) -> bool {
        if self.probes >= MAX_PROBES
            || self.ranges.saturating_add(ranges) > MAX_RANGES
            || self.bytes.saturating_add(size) > MAX_TOTAL
        {
            return false;
        }
        self.probes += 1;
        self.ranges += ranges;
        self.bytes += size;
        true
    }
}

/// Same component-wise scope and AND-ed name filters as the metadata planner.
fn in_scope(q: &Query, path: &str) -> bool {
    rules::scoped(q, path) && rules::matches(q, path.rsplit('/').next().unwrap_or_default())
}

/// Ordinary, non-root, small `.txt`/`.md` with no sensitive or reserved name.
fn admissible(path: &str, size: u64) -> bool {
    let leaf = path.rsplit('/').next().unwrap_or_default();
    (1..=MAX_FILE).contains(&size)
        && path.contains('/')
        && rules::safe_path(path)
        && leaf.rsplit_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty() && (ext.eq_ignore_ascii_case("txt") || ext.eq_ignore_ascii_case("md"))
        })
        && !topics::restricted_name(path)
}

/// A canonical lowercase 64-digit hex BLAKE3 digest.
fn digest_form(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn eligible(path: &str, content: &Content) -> bool {
    admissible(path, content.size) && digest_form(&content.hash)
}

/// Do not fall back to cloud-only on a registered but unreadable workspace.
/// Mirrors the planner's overlay rule without sharing its private helper.
fn local(pool: &str) -> Result<Option<(PoolBrowse, MountedStamp)>, Problem> {
    match browse_local::refresh_mounted(pool, None).map_err(|_| Problem::Workspace)? {
        MountedRead::Changed(view, stamp) => Ok(Some((view, stamp))),
        MountedRead::Absent
            if !crate::drive_history::app_session::owners(pool)
                .map_err(|_| Problem::Workspace)?
                .iter()
                .any(|m| m.pool == pool) =>
        {
            Ok(None)
        }
        _ => Err(Problem::Workspace),
    }
}

/// The local workspace must show exactly this committed, unmodified revision.
fn matches_local(view: &PoolBrowse, path: &str, revision: &str, content: &Content) -> bool {
    view.versions.get(path).is_some_and(|v| {
        v.visible.as_ref().is_some_and(|r| r.id == revision)
            && v.published_content(content.size)
                .is_some_and(|s| s.hash.to_hex().as_str() == content.hash)
    })
}

/// Only this archive's own ordinary data objects under a configured data root.
fn owned(roots: &[String], manifest: &Manifest, shard: &Shard) -> bool {
    let id = manifest.archive_id.as_str();
    let dir = if manifest.coding.is_some() {
        "data"
    } else {
        "shards"
    };
    let expected = format!("{id}/{dir}/{:08}.bin", shard.index);
    !id.is_empty()
        && id.len() <= 255
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        && roots.iter().any(|root| {
            crate::utils::relative_remote_object(root, &shard.object)
                .is_ok_and(|relative| relative == expected)
        })
}

/// Plan exact reads of only this document's bytes. A packed member reads its
/// own slice, never the pack. `None` holds the document; nothing is read.
fn spans<'a>(roots: &[String], content: &'a Content) -> Option<Vec<Span<'a>>> {
    let manifest = &content.manifest;
    let size = content.size;
    if !(1..=MAX_FILE).contains(&size)
        || manifest.shared.is_some()
        || manifest.shards.len() > MAX_MANIFEST_SHARDS
    {
        return None;
    }
    let begin = content.offset();
    let end = begin.checked_add(size)?;
    if (content.pack.is_none() && (begin != 0 || manifest.original_size != size))
        || end > manifest.original_size
    {
        return None;
    }
    crate::manifest::validate_manifest(manifest).ok()?;
    let mut covered = 0u64;
    let mut out = Vec::new();
    for shard in crate::manifest::data_shards(manifest) {
        if shard.offset != covered {
            return None;
        }
        let stop = shard.offset.checked_add(shard.size)?;
        covered = stop;
        let (from, to) = (begin.max(shard.offset), end.min(stop));
        if from >= to {
            continue;
        }
        if out.len() >= MAX_FILE_RANGES || !owned(roots, manifest, shard) {
            return None;
        }
        out.push(Span {
            shard,
            start: from - shard.offset,
            len: to - from,
        });
    }
    let planned: u64 = out.iter().map(|s| s.len).sum();
    (covered == manifest.original_size && planned == size).then_some(out)
}

/// Assemble exactly `size` bytes into a fixed-capacity, zeroized buffer.
/// Any transport failure or short read rejects the whole request.
fn fetch(
    spans: &[Span<'_>],
    size: u64,
    mut read: impl FnMut(&Shard, u64, u64) -> anyhow::Result<Vec<u8>>,
) -> Result<Zeroizing<Vec<u8>>, Problem> {
    let capacity = usize::try_from(size).map_err(|_| Problem::Unavailable)?;
    let mut body = Zeroizing::new(Vec::with_capacity(capacity));
    for span in spans {
        let part = Zeroizing::new(
            read(span.shard, span.start, span.len).map_err(|_| Problem::Unavailable)?,
        );
        if part.len() as u64 != span.len || body.len() + part.len() > capacity {
            return Err(Problem::Unavailable);
        }
        body.extend_from_slice(&part);
    }
    if body.len() != capacity {
        return Err(Problem::Unavailable);
    }
    Ok(body)
}

/// The recorded file digest, not a shard or pack digest, authorizes the bytes.
fn verified(body: &[u8], hash: &str) -> bool {
    blake3::Hash::from_hex(hash).is_ok_and(|expected| blake3::hash(body) == expected)
}

/// Explicit, bounded, local classification of published text bodies.
/// `allow_text == false` returns before any pool or workspace access.
/// Only the type strategy with optional name filters is accepted.
pub(crate) fn inspect(rclone: &str, query: &Query, allow_text: bool) -> Result<Report, Problem> {
    if !allow_text || query.by != By::Type || query.label.is_some() || query.move_to.is_some() {
        return Err(Problem::Input);
    }
    let q = rules::checked(query)?;
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Blocked)?;
    let target = Target::open(rclone, &q.pool).map_err(|_| Problem::Unavailable)?;
    let mut held = 0usize;
    let sources = target
        .sources_observed(rclone, |p| {
            if in_scope(&q, p) {
                held += 1;
            }
        })
        .map_err(|_| Problem::Unavailable)?;
    let overlay = local(&q.pool)?;
    let mut queue = Vec::new();
    for (revision, (path, content)) in sources {
        if !in_scope(&q, &path) {
            continue;
        }
        if !eligible(&path, &content)
            || overlay
                .as_ref()
                .is_some_and(|(view, _)| !matches_local(view, &path, &revision, &content))
        {
            held += 1;
            continue;
        }
        queue.push(Candidate {
            revision,
            path,
            content,
        });
    }
    queue.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.revision.cmp(&b.revision)));

    let deadline = Instant::now() + READ_BUDGET;
    let reader = StorageReader::rclone(rclone).with_deadline(deadline);
    let mut budget = Budget::default();
    let mut more = 0usize;
    let mut found: Vec<(&Candidate, &'static str)> = Vec::new();
    for (index, c) in queue.iter().enumerate() {
        if index >= MAX_SCAN || budget.exhausted() || Instant::now() >= deadline {
            more += 1;
            continue;
        }
        let Some(plan) = spans(&target.data_roots, &c.content) else {
            held += 1;
            continue;
        };
        if !budget.admit(c.content.size, plan.len()) {
            more += 1;
            continue;
        }
        let mut body = fetch(&plan, c.content.size, |shard, start, len| {
            reader.read_range(shard, start, len, 1)
        })?;
        if !verified(&body, &c.content.hash) {
            return Err(Problem::Unavailable);
        }
        match topics::classify(&mut body) {
            Some(category) => found.push((c, category)),
            None => held += 1,
        }
    }

    // Reject a concurrent generation, path, revision or workspace change even
    // when the bytes happened to verify. Nothing stale becomes a finding.
    let fresh = Target::open(rclone, &q.pool).map_err(|_| Problem::Stale)?;
    if fresh.token != target.token {
        return Err(Problem::Stale);
    }
    if !found.is_empty() {
        let now = fresh.sources(rclone).map_err(|_| Problem::Stale)?;
        let unchanged = found.iter().all(|(c, _)| {
            now.get(&c.revision).is_some_and(|(path, n)| {
                *path == c.path
                    && n.size == c.content.size
                    && n.hash == c.content.hash
                    && n.offset() == c.content.offset()
            })
        });
        if !unchanged {
            return Err(Problem::Stale);
        }
    }
    match (&overlay, local(&q.pool).map_err(|_| Problem::Stale)?) {
        (None, None) => {}
        (Some((_, before)), Some((view, after))) if *before == after => {
            if !found
                .iter()
                .all(|(c, _)| matches_local(&view, &c.path, &c.revision, &c.content))
            {
                return Err(Problem::Stale);
            }
        }
        _ => return Err(Problem::Stale),
    }

    Ok(Report {
        rows: found
            .into_iter()
            .map(|(c, category)| Finding {
                path: c.path.clone(),
                category: category.to_owned(),
                size: c.content.size,
            })
            .collect(),
        held,
        more,
        bytes: budget.bytes,
    })
}
