//! App-only collection memberships and file links; neither is a retention root.
pub(crate) mod links;
mod model;
/// One-shot, revision-bound organization of published drive files.
pub(crate) mod organize;
#[cfg(test)]
mod tests;

use crate::migration::drive_generations::{self, Fence};
use crate::models::PoolDefinition;
use crate::mount::shared_transport::SharedTransport;
use crate::mount::{history_bridge::Content, metadata_browse, peer_projection, pool_sync};
use crate::utils::{relative_remote_object, remote_join};
use anyhow::{bail, ensure, Context, Result};
use model::{Record, Scope, RECORD_LIMIT};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) use model::Member;
const MAX_RECORDS: usize = 4096;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
// Leave read headroom for concurrent writes and separate room for tombstones.
const ADD_LIMIT: (usize, u64) = (2048, 8 * 1024 * 1024);
const REMOVE_LIMIT: (usize, u64) = (3072, 12 * 1024 * 1024);
const MAX_ROOTS: usize = 32;
const PREVIEW_BYTES: u64 = 256 * 1024;
const PREVIEW_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct Entry {
    pub member: Member,
    pub path: Option<String>,
}

#[derive(Debug)]
pub(crate) struct View {
    pub scope: String,
    pub entries: Vec<Entry>,
    /// Records observed on only a subset of reachable replicas.
    pub pending: usize,
}

#[derive(Debug)]
pub(crate) struct Preview {
    pub path: String,
    pub text: Option<String>,
    pub size: u64,
}

struct Target {
    policy: PoolDefinition,
    data_roots: Vec<String>,
    drive_roots: Vec<String>,
    scope: Scope,
    token: String,
    stores: Vec<SharedTransport>,
}

/// Keep link events unreadable to legacy label readers by using a sibling
/// namespace, not a new kind of label or a subdirectory of a legacy epoch.
#[derive(Clone, Copy)]
enum Family {
    Collections,
    FileLinks,
}

impl Target {
    fn open(rclone: &str, pool: &str) -> Result<Self> {
        Self::open_family(rclone, pool, Family::Collections)
    }

    fn open_family(rclone: &str, pool: &str, family: Family) -> Result<Self> {
        let policy = crate::pool::load_pool_store()?
            .pools
            .get(pool)
            .cloned()
            .context("collection pool is not configured")?;
        crate::pool::validate_pool(&policy)?;
        let mut data_roots = crate::remote_root::apply_remote_roots(policy.remotes.clone())?;
        data_roots.sort();
        data_roots.dedup();
        ensure!(
            !data_roots.is_empty() && data_roots.len() <= MAX_ROOTS,
            "invalid collection replica count"
        );
        let known = crate::migration::drive_journal::known_strict(rclone, pool)?;
        let generations =
            crate::pool::browse_generations::discover_strict(rclone, pool, &policy.remotes)?;
        let effective = drive_generations::effective(generations, &known);
        let [generation] = effective.as_slice() else {
            bail!("cannot identify a unique published drive generation for collections")
        };
        let fence =
            drive_generations::fence(&drive_generations::generation_ref(generation), &known);
        ensure!(
            matches!(fence, Fence::Proceed),
            "drive generation is frozen or superseded; collections unavailable"
        );
        let epoch = generation.epoch.clone();
        ensure!(
            epoch.as_deref().is_none_or(|e| e.len() == 64
                && e.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))),
            "invalid drive generation identity"
        );
        let pool_scope = pool_sync::scope(pool)?;
        let drive_roots = metadata_browse::generation_roots(pool, &policy, epoch.as_deref())?;
        let binding = blake3::hash(&serde_json::to_vec(&(
            "rpool-collections-root-set-v1",
            &drive_roots,
        ))?)
        .to_hex()
        .to_string();
        let scope = Scope {
            pool: pool_scope,
            epoch,
            binding,
        };
        let token = blake3::hash(&serde_json::to_vec(&scope)?)
            .to_hex()
            .to_string();
        let stores = data_roots
            .iter()
            .map(|root| {
                let path = match family {
                    Family::Collections => {
                        check_collection_binding(rclone, root, &scope)?;
                        collection_root(root, &scope)
                    }
                    Family::FileLinks => {
                        let epoch = scope.epoch.as_deref().unwrap_or("original");
                        let base = remote_join(root, &format!(".rpool-sync/links-v1/{}/{epoch}", scope.pool));
                        check_layout(rclone, root, &scope, &base)?;
                        remote_join(&base, &scope.binding)
                    }
                };
                SharedTransport::new(rclone, &path).map(|transport| {
                    transport.with_native_crypt(policy.native_crypt).in_dir("records")
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            policy,
            data_roots,
            drive_roots,
            scope,
            token,
            stores,
        })
    }

    fn require_token(&self, expected: &str) -> Result<()> {
        ensure!(self.token == expected, "collection selection no longer belongs to the current pool generation; refresh and reselect");
        Ok(())
    }

    fn check(&self, rclone: &str, pool: &str) -> Result<()> {
        ensure!(
            Self::open(rclone, pool)?.scope == self.scope,
            "collection pool or drive generation changed; refresh and verify before retrying"
        );
        Ok(())
    }

    fn snapshot(&self) -> Result<Snapshot> {
        let mut all = BTreeMap::<String, (u64, BTreeSet<usize>)>::new();
        let mut total = 0u64;
        for (index, store) in self.stores.iter().enumerate() {
            let mut n = 0;
            let mut bytes = 0;
            for (id, size) in store.entries(&BTreeSet::new(), Some((&mut n, &mut bytes)))? {
                ensure!(
                    size > 0 && size <= RECORD_LIMIT as u64,
                    "invalid collection record size"
                );
                if !all.contains_key(&id) {
                    total = total
                        .checked_add(size)
                        .context("collection replica byte overflow")?;
                }
                let (first, reps) = all.entry(id).or_insert_with(|| (size, BTreeSet::new()));
                ensure!(
                    *first == size && reps.insert(index),
                    "inconsistent collection replica listing"
                );
                ensure!(
                    all.len() <= MAX_RECORDS && total <= MAX_BYTES,
                    "collection history limit reached; no records removed"
                );
            }
        }
        let mut records = BTreeMap::new();
        let mut partial = BTreeMap::new();
        for (id, (size, replicas)) in all {
            let mut exact = None;
            for &index in &replicas {
                let got = self.stores[index].read_verified(&id, size)?;
                ensure!(
                    exact.as_ref().is_none_or(|seen| seen == &got),
                    "collection replicas disagree"
                );
                exact = Some(got);
            }
            let bytes = exact.context("collection record lacks a source replica")?;
            let record = Record::decode(&self.scope, &id, &bytes)?;
            if replicas.len() == self.stores.len() {
                records.insert(id, record);
            } else {
                partial.insert(
                    id,
                    Partial {
                        bytes,
                        replicas,
                        record,
                    },
                );
            }
        }
        // Even partial records must be well-formed together. Repair cannot
        // silently apply a record with missing or unrelated causal input.
        let mut union = records.clone();
        union.extend(partial.iter().map(|(id, p)| (id.clone(), p.record.clone())));
        model::members(&union)?;
        Ok(Snapshot {
            records,
            partial,
            total,
        })
    }

    fn sources(&self, rclone: &str) -> Result<BTreeMap<String, (String, Content)>> {
        self.sources_observed(rclone, |_| {})
    }

    /// Let a scoped planner count ineligible paths without revealing them or
    /// inventing a second eligibility policy. No file contents are downloaded.
    fn sources_observed(&self, rclone: &str, held: impl FnMut(&str)) -> Result<BTreeMap<String, (String, Content)>> {
        self.source_projection(&self.source_events(rclone)?, held)
    }

    /// The file identity graph and eligible heads must be derived from the
    /// same complete event set, including metadata covered by checkpoints.
    fn source_events(&self, rclone: &str) -> Result<BTreeMap<String, crate::mount::history_bridge::Event>> {
        let source =
            metadata_browse::Source::at(rclone, &self.drive_roots, self.policy.native_crypt)?;
        let listed = source.list()?;
        Ok(source
            .refresh_strict(listed, metadata_browse::Snapshot::default())?
            .snapshot
            .events)
    }

    fn source_projection(
        &self,
        events: &BTreeMap<String, crate::mount::history_bridge::Event>,
        mut held: impl FnMut(&str),
    ) -> Result<BTreeMap<String, (String, Content)>> {
        let projected = peer_projection::project(events)?;
        let versions = crate::pool::browse::file_versions(&projected.files, &projected.conflicts);
        Ok(projected
            .files
            .into_iter()
            .filter_map(|(path, resolved)| {
                if path != resolved.event.path || versions.get(&path).is_none_or(|v| v.conflict.is_some() || v.pending.is_some()) {
                    held(&path);
                    return None;
                }
                let Some(content) = resolved.event.content.filter(|c| self.eligible(c)) else {
                    held(&path);
                    return None;
                };
                Some((resolved.event_id, (path, content)))
            })
            .collect())
    }

    fn eligible(&self, content: &Content) -> bool {
        content.manifest.shared.is_none()
            && content.manifest.shards.iter().all(|shard| {
                self.data_roots.iter().any(|root| {
                    relative_remote_object(root, &shard.object).is_ok_and(|relative| {
                        !relative.contains(':')
                            && !relative.contains(char::from(92))
                            && relative.split('/').all(|p| !matches!(p, "" | "." | ".."))
                    })
                })
            })
    }

    fn publish(&self, id: &str, bytes: &[u8]) -> Result<()> {
        // Content-addressed same-byte publication, not an atomic mutable write.
        // An uncertain result is surfaced; never automatically replay a mutation.
        for replica in &self.stores {
            replica
                .publish(id, bytes)
                .context("collection publication unconfirmed; refresh before finishing sync")?;
        }
        Ok(())
    }

    fn view(&self, rclone: &str, snapshot: &Snapshot) -> Result<View> {
        if !snapshot.partial.is_empty() {
            return Ok(View {
                scope: self.token.clone(),
                entries: Vec::new(),
                pending: snapshot.partial.len(),
            });
        }
        let members = model::members(&snapshot.records)?;
        if members.is_empty() {
            return Ok(View {
                scope: self.token.clone(),
                entries: Vec::new(),
                pending: 0,
            });
        }
        let current = self.sources(rclone)?;
        Ok(View {
            scope: self.token.clone(),
            entries: members
                .into_iter()
                .map(|member| {
                    let path = current.get(&member.revision).map(|(path, _)| path.clone());
                    Entry { member, path }
                })
                .collect(),
            pending: 0,
        })
    }
}

fn collection_epoch(root: &str, scope: &Scope) -> String {
    let epoch = scope.epoch.as_deref().unwrap_or("original");
    remote_join(
        root,
        &format!(".rpool-sync/collections-v1/{}/{epoch}", scope.pool),
    )
}

fn collection_root(root: &str, scope: &Scope) -> String {
    remote_join(&collection_epoch(root, scope), &scope.binding)
}

/// Never read another layout's records or treat it as an empty collection.
fn check_collection_binding(rclone: &str, root: &str, scope: &Scope) -> Result<()> {
    check_layout(rclone, root, scope, &collection_epoch(root, scope))
}

fn check_layout(rclone: &str, root: &str, scope: &Scope, base: &str) -> Result<()> {
    use crate::storage::{
        error::StorageErrorKind, rclone::RcloneContext, traits::OperationContext,
    };
    let context = RcloneContext::inherited(rclone);
    let deadline = OperationContext::with_deadline(
        std::time::Instant::now() + std::time::Duration::from_secs(30),
    );
    context.ensure_crypt(&deadline, root)?;
    let bytes = match context.capture(&deadline, &["lsf", "--dirs-only", "--", base]) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == StorageErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for path in std::str::from_utf8(&bytes)?.lines() {
        ensure!(path.strip_suffix('/') == Some(scope.binding.as_str()),
            "shared collections belong to a different pool layout; no automatic rebinding or migration");
    }
    Ok(())
}

struct Partial {
    bytes: Vec<u8>,
    replicas: BTreeSet<usize>,
    record: Record,
}

struct Snapshot {
    records: BTreeMap<String, Record>,
    partial: BTreeMap<String, Partial>,
    total: u64,
}

fn ready(snapshot: &Snapshot) -> Result<()> {
    ensure!(
        snapshot.partial.is_empty(),
        "collection synchronization is incomplete; refresh or finish sync first"
    );
    Ok(())
}

pub(crate) fn load(rclone: &str, pool: &str) -> Result<View> {
    let target = Target::open(rclone, pool)?;
    let snapshot = target.snapshot()?;
    let view = target.view(rclone, &snapshot)?;
    target.check(rclone, pool)?;
    Ok(view)
}

pub(crate) fn add(
    rclone: &str,
    pool: &str,
    scope: &str,
    collection: &str,
    path: &str,
    revision: &str,
) -> Result<View> {
    let target = Target::open(rclone, pool)?;
    target.require_token(scope)?;
    let snapshot = target.snapshot()?;
    ready(&snapshot)?;
    let sources = target.sources(rclone)?;
    let (observed, _) = sources
        .get(revision)
        .context("the published source cannot be verified; select it again")?;
    ensure!(
        observed == path,
        "the published source path changed; select it again"
    );
    let member = Member {
        collection: collection.trim().into(),
        revision: revision.into(),
    };
    if model::members(&snapshot.records)?.contains(&member) {
        return target.view(rclone, &snapshot);
    }
    commit(
        rclone,
        pool,
        target,
        snapshot,
        ADD_LIMIT,
        |scope, records| Record::add(scope, member, records),
    )
}

pub(crate) fn remove(rclone: &str, pool: &str, scope: &str, member: Member) -> Result<View> {
    let target = Target::open(rclone, pool)?;
    target.require_token(scope)?;
    let snapshot = target.snapshot()?;
    ready(&snapshot)?;
    ensure!(
        model::members(&snapshot.records)?.contains(&member),
        "membership changed; refresh before removing"
    );
    commit(rclone, pool, target, snapshot, REMOVE_LIMIT, |scope, _| {
        Record::remove(scope, member)
    })
}

fn commit(
    rclone: &str,
    pool: &str,
    target: Target,
    snapshot: Snapshot,
    limit: (usize, u64),
    record: impl FnOnce(Scope, &BTreeMap<String, Record>) -> Result<Record>,
) -> Result<View> {
    ensure!(
        snapshot.records.len() < limit.0,
        "collection write count limit reached; existing records are retained"
    );
    let (id, bytes) = record(target.scope.clone(), &snapshot.records)?.encode()?;
    ensure!(
        snapshot
            .total
            .checked_add(bytes.len() as u64)
            .is_some_and(|n| n <= limit.1),
        "collection write byte limit reached; existing records are retained"
    );
    target.check(rclone, pool)?;
    target.publish(&id, &bytes)?;
    target.check(rclone, pool)?;
    let observed = target.snapshot()?;
    ensure!(
        observed.records.contains_key(&id),
        "collection publication is not visible on every replica"
    );
    target.view(rclone, &observed)
}

pub(crate) fn repair(rclone: &str, pool: &str, scope: &str) -> Result<View> {
    let target = Target::open(rclone, pool)?;
    target.require_token(scope)?;
    let snapshot = target.snapshot()?;
    for (id, partial) in &snapshot.partial {
        target.check(rclone, pool)?;
        for (index, replica) in target.stores.iter().enumerate() {
            if !partial.replicas.contains(&index) {
                replica
                    .publish(id, &partial.bytes)
                    .context("collection synchronization unconfirmed; refresh before retrying")?;
            }
        }
    }
    target.check(rclone, pool)?;
    target.view(rclone, &target.snapshot()?)
}

pub(crate) fn preview(rclone: &str, pool: &str, scope: &str, member: Member) -> Result<Preview> {
    let target = Target::open(rclone, pool)?;
    target.require_token(scope)?;
    let snapshot = target.snapshot()?;
    ready(&snapshot)?;
    ensure!(
        model::members(&snapshot.records)?.contains(&member),
        "membership changed; refresh and reselect"
    );
    let sources = target.sources(rclone)?;
    let (path, content) = sources
        .get(&member.revision)
        .context("the exact original cannot be verified; select it again")?;
    let text = if content.size <= PREVIEW_BYTES
        && content.manifest.original_size <= PREVIEW_ARCHIVE_BYTES
    {
        let verified =
            crate::drive_history::export::read_collection_preview(rclone, &target.policy, content)?;
        String::from_utf8(verified).ok().filter(|s| {
            !s.chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        })
    } else {
        None
    };
    target.check(rclone, pool)?;
    let newest = target.snapshot()?;
    ready(&newest)?;
    ensure!(
        model::members(&newest.records)?.contains(&member)
            && target
                .sources(rclone)?
                .get(&member.revision)
                .is_some_and(|(p, _)| p == path),
        "collection membership or original changed while opening; refresh and reselect"
    );
    Ok(Preview {
        path: path.clone(),
        text,
        size: content.size,
    })
}

#[cfg(test)]
mod qualification;
