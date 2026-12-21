//! Read all required link replicas. The union is verified before it can be
//! repaired; a partial union is never used as a positive link resolution.
use super::model::{self, Records};
use super::super::{Target, MAX_BYTES, MAX_RECORDS};
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};

/// Record bytes are kept only for explicitly repairing missing replicas.
pub(super) struct Partial {
    pub(super) bytes: Vec<u8>,
    pub(super) present: BTreeSet<usize>,
}

pub(super) struct Snapshot {
    pub(super) records: Records,
    /// Already validated once for this exact set of immutable records.
    pub(super) rows: Vec<model::Row>,
    pub(super) missing: BTreeMap<String, Partial>,
    pub(super) bytes: u64,
    pub(super) stamp: String,
}

type Listing = BTreeMap<String, (u64, BTreeSet<usize>)>;

/// Content identities and the exact presence bitmap, not file timestamps.
fn listing(target: &Target) -> Result<(Listing, u64)> {
    let mut all = Listing::new();
    let mut total = 0u64;
    for (index, store) in target.stores.iter().enumerate() {
        let (mut count, mut bytes) = (0, 0);
        for (id, size) in store.entries(&BTreeSet::new(), Some((&mut count, &mut bytes)))? {
            ensure!((1..=65536).contains(&size), "invalid link record length");
            if !all.contains_key(&id) {
                total = total.checked_add(size).context("link history overflow")?;
            }
            let (first, copies) = all.entry(id).or_insert_with(|| (size, BTreeSet::new()));
            ensure!(*first == size && copies.insert(index), "inconsistent link listing");
            ensure!(all.len() <= MAX_RECORDS && total <= MAX_BYTES, "link history limit exceeded");
        }
    }
    Ok((all, total))
}

fn stamp(target: &Target, session: &str, items: &Listing) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(&(
        "rpool-file-link-review-v1", &target.token, target.policy.native_crypt,
        &target.data_roots, session, items,
    ))?).to_hex().to_string())
}

impl Snapshot {
    pub(super) fn read(target: &Target, session: &str) -> Result<Self> {
        let (items, total) = listing(target)?;
        let stamp = stamp(target, session, &items)?;
        let mut records = Records::new();
        let mut missing = BTreeMap::new();
        for (id, (size, present)) in items {
            let mut exact = None;
            for &index in &present {
                let bytes = target.stores[index].read_verified(&id, size)?;
                ensure!(exact.as_ref().is_none_or(|prior| prior == &bytes), "link replicas disagree");
                exact = Some(bytes);
            }
            let bytes = exact.context("missing link source")?;
            let record = model::decode(&target.scope, &id, &bytes)?;
            if present.len() != target.stores.len() {
                missing.insert(id.clone(), Partial { bytes, present });
            }
            records.insert(id, record);
        }
        // Validate the entire causal graph, including incomplete records. There
        // is no implicit delete or correction for invalid evidence.
        let rows = model::project(&records)?;
        Ok(Self { records, rows, missing, bytes: total, stamp })
    }

    pub(super) fn require(&self, expected: &str) -> Result<()> {
        ensure!(self.stamp == expected, "link review is stale");
        Ok(())
    }

    /// Recheck the cheap name/size/replica listing after any potentially long
    /// original lookup. It never grants authority without the earlier full read.
    pub(super) fn unchanged(&self, target: &Target, session: &str) -> Result<()> {
        self.require(&stamp(target, session, &listing(target)?.0)?)
    }
}
