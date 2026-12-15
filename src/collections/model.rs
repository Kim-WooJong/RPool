//! Content-addressed collection membership records and their remove-wins view.
use anyhow::{anyhow, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const RECORD_LIMIT: usize = 64 * 1024;
const VERSION: u32 = 1;
const COLLECTION_LIMIT: usize = 80;
// Each encoded Remove ID uses 67 bytes including quotes and a delimiter.
// Leave room for the rest of the record even with a maximum-length label.
const OBSERVED_LIMIT: usize = 960;

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    pub pool: String,
    pub epoch: Option<String>,
    pub binding: String,
}

impl Scope {
    fn validate(&self) -> Result<()> {
        ensure!(lower_hex(&self.pool, 64), "invalid collection pool hash");
        if let Some(epoch) = &self.epoch {
            ensure!(lower_hex(epoch, 64), "invalid collection epoch hash");
        }
        ensure!(
            lower_hex(&self.binding, 64),
            "invalid collection binding hash"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    pub collection: String,
    pub revision: String,
}

impl Member {
    pub(crate) fn validate(&self) -> Result<()> {
        let label = &self.collection;
        ensure!(
            !label.is_empty()
                && label.len() <= COLLECTION_LIMIT
                && label.trim() == label
                && !label
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '/' | '\\')),
            "collection name must be trimmed, 1–{COLLECTION_LIMIT} bytes, and contain no control characters or path separators"
        );
        ensure!(lower_hex(&self.revision, 64), "invalid full revision ID");
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Op {
    Add(Member, BTreeSet<String>),
    Remove(Member),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    version: u32,
    scope: Scope,
    nonce: String,
    op: Op,
}

impl Record {
    /// Observe every known Remove of this exact member. If the dependency list
    /// exceeds the bound, refuse the Add rather than forgetting tombstones.
    pub(crate) fn add(
        scope: Scope,
        member: Member,
        records: &BTreeMap<String, Record>,
    ) -> Result<Self> {
        scope.validate()?;
        member.validate()?;
        let mut observed = BTreeSet::new();
        for (id, record) in records {
            ensure!(record.scope == scope, "collection record scope mismatch");
            if matches!(&record.op, Op::Remove(removed) if removed == &member) {
                ensure!(
                    observed.len() < OBSERVED_LIMIT,
                    "too many observed collection removes"
                );
                record.check_id(id)?;
                observed.insert(id.clone());
            }
        }
        Self::new(scope, Op::Add(member, observed))
    }

    pub(crate) fn remove(scope: Scope, member: Member) -> Result<Self> {
        Self::new(scope, Op::Remove(member))
    }

    fn new(scope: Scope, op: Op) -> Result<Self> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|e| anyhow!("collection record nonce: {e}"))?;
        let record = Self {
            version: VERSION,
            scope,
            nonce: data_encoding::HEXLOWER.encode(&nonce),
            op,
        };
        record.validate()?;
        Ok(record)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == VERSION,
            "unsupported collection record version"
        );
        self.scope.validate()?;
        ensure!(
            lower_hex(&self.nonce, 32),
            "invalid collection record nonce"
        );
        match &self.op {
            Op::Add(member, observed) => {
                member.validate()?;
                ensure!(
                    observed.len() <= OBSERVED_LIMIT,
                    "too many observed collection removes"
                );
                ensure!(
                    observed.iter().all(|id| lower_hex(id, 64)),
                    "invalid observed collection remove ID"
                );
            }
            Op::Remove(member) => member.validate()?,
        }
        Ok(())
    }

    fn bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)?;
        ensure!(
            bytes.len() <= RECORD_LIMIT,
            "collection record exceeds size limit"
        );
        Ok(bytes)
    }

    fn check_id(&self, id: &str) -> Result<()> {
        ensure!(
            lower_hex(id, 64) && blake3::hash(&self.bytes()?).to_hex().as_str() == id,
            "collection record ID mismatch"
        );
        Ok(())
    }

    pub(crate) fn encode(&self) -> Result<(String, Vec<u8>)> {
        let bytes = self.bytes()?;
        Ok((blake3::hash(&bytes).to_hex().to_string(), bytes))
    }

    pub(crate) fn decode(scope: &Scope, id: &str, bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= RECORD_LIMIT,
            "collection record exceeds size limit"
        );
        ensure!(
            lower_hex(id, 64) && blake3::hash(bytes).to_hex().as_str() == id,
            "collection record ID mismatch"
        );
        let record: Self =
            serde_json::from_slice(bytes).context("invalid collection record JSON")?;
        ensure!(&record.scope == scope, "collection record scope mismatch");
        // Require the v1 canonical encoding. In particular this rejects repeated
        // or unsorted observed IDs rather than silently normalizing them into a set.
        ensure!(
            record.bytes()? == bytes,
            "noncanonical collection record encoding"
        );
        Ok(record)
    }
}

/// Project a complete single-scope set, independent of record arrival order.
/// No Remove is discarded, even when a later Add observes it.
pub(crate) fn members(records: &BTreeMap<String, Record>) -> Result<Vec<Member>> {
    let mut remove_counts: BTreeMap<&Member, usize> = BTreeMap::new();
    let Some(first) = records.values().next() else {
        return Ok(Vec::new());
    };
    for (id, record) in records {
        ensure!(
            record.scope == first.scope,
            "collection record scope mismatch"
        );
        record.check_id(id)?;
        if let Op::Remove(member) = &record.op {
            *remove_counts.entry(member).or_default() += 1;
        }
    }

    let mut visible = BTreeSet::new();
    for record in records.values() {
        if let Op::Add(member, observed) = &record.op {
            for id in observed {
                let removed = records
                    .get(id)
                    .with_context(|| format!("unknown collection remove {id}"))?;
                ensure!(
                    matches!(&removed.op, Op::Remove(removed_member) if removed_member == member),
                    "observed collection remove {id} does not remove the same member"
                );
            }
            // Every observed ID was verified to be a distinct Remove of this
            // member. Equal counts now imply it observed all such Removes.
            if observed.len() == remove_counts.get(member).copied().unwrap_or(0) {
                visible.insert(member.clone());
            }
        }
    }
    Ok(visible.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        Scope {
            pool: "a".repeat(64),
            epoch: None,
            binding: "b".repeat(64),
        }
    }

    fn member(label: &str) -> Member {
        Member {
            collection: label.into(),
            revision: "c".repeat(64),
        }
    }

    fn fixed(op: Op, nonce: usize) -> Record {
        Record {
            version: VERSION,
            scope: scope(),
            nonce: format!("{nonce:032x}"),
            op,
        }
    }

    fn insert(records: &mut BTreeMap<String, Record>, record: Record) -> String {
        let (id, bytes) = record.encode().unwrap();
        records.insert(
            id.clone(),
            Record::decode(&record.scope, &id, &bytes).unwrap(),
        );
        id
    }

    #[test]
    fn concurrent_remove_wins_in_both_delivery_orders() {
        let key = member("Plans");
        let add = fixed(Op::Add(key.clone(), BTreeSet::new()), 1);
        let remove = fixed(Op::Remove(key.clone()), 2);
        let mut add_first = BTreeMap::new();
        let mut remove_first = BTreeMap::new();

        insert(&mut add_first, add.clone());
        assert_eq!(members(&add_first).unwrap(), vec![key]);
        insert(&mut remove_first, remove.clone());
        assert!(members(&remove_first).unwrap().is_empty());
        insert(&mut add_first, remove);
        insert(&mut remove_first, add);

        assert_eq!(add_first, remove_first);
        assert!(members(&add_first).unwrap().is_empty());
        assert!(members(&remove_first).unwrap().is_empty());
    }

    #[test]
    fn offline_add_misses_a_same_key_remove_but_other_members_survive() {
        let key = member("Plans");
        let other_label = member("plans");
        let other_revision = Member {
            revision: "d".repeat(64),
            ..key.clone()
        };
        let mut records = BTreeMap::new();
        let seen = insert(&mut records, fixed(Op::Remove(key.clone()), 1));
        insert(
            &mut records,
            fixed(Op::Add(key.clone(), BTreeSet::from([seen])), 2),
        );
        assert_eq!(members(&records).unwrap(), vec![key.clone()]);

        insert(&mut records, fixed(Op::Remove(key), 3));
        insert(
            &mut records,
            fixed(Op::Add(other_label.clone(), BTreeSet::new()), 4),
        );
        insert(
            &mut records,
            fixed(Op::Add(other_revision.clone(), BTreeSet::new()), 5),
        );
        assert_eq!(
            members(&records).unwrap(),
            vec![other_revision, other_label]
        );
    }

    #[test]
    fn explicit_add_after_delete_observes_all_same_key_removes() {
        let key = member("Plans");
        let mut records = BTreeMap::new();
        insert(
            &mut records,
            fixed(Op::Add(key.clone(), BTreeSet::new()), 1),
        );
        let first = insert(&mut records, fixed(Op::Remove(key.clone()), 2));
        let mut remove = Record::remove(scope(), key.clone()).unwrap();
        assert!(lower_hex(&remove.nonce, 32));
        remove.nonce = format!("{:032x}", 3);
        let second = insert(&mut records, remove);
        insert(&mut records, fixed(Op::Remove(member("plans")), 4));
        assert!(members(&records).unwrap().is_empty());

        let mut add = Record::add(scope(), key.clone(), &records).unwrap();
        assert!(lower_hex(&add.nonce, 32));
        assert_eq!(
            add.op,
            Op::Add(key.clone(), BTreeSet::from([first, second]))
        );
        add.nonce = format!("{:032x}", 5);
        insert(&mut records, add.clone());
        add.nonce = format!("{:032x}", 6);
        insert(&mut records, add);
        assert_eq!(members(&records).unwrap(), vec![key]);
    }

    #[test]
    fn any_invalid_reference_refuses_the_entire_view() {
        let key = member("Plans");
        let mut records = BTreeMap::new();
        let wrong_key = insert(&mut records, fixed(Op::Remove(member("plans")), 1));
        let not_remove = insert(
            &mut records,
            fixed(Op::Add(key.clone(), BTreeSet::new()), 2),
        );
        // Each malformed Add is also shadowed by a real same-member Remove.
        insert(&mut records, fixed(Op::Remove(key.clone()), 3));
        for dependency in ["d".repeat(64), wrong_key, not_remove] {
            let mut corrupt = records.clone();
            insert(
                &mut corrupt,
                fixed(Op::Add(key.clone(), BTreeSet::from([dependency])), 4),
            );
            assert!(members(&corrupt).is_err());
        }
        records.insert("e".repeat(64), fixed(Op::Remove(key), 5));
        assert!(members(&records).is_err());
    }

    #[test]
    fn validation_preserves_case_and_limits_labels_by_utf8_bytes() {
        for label in [
            "", " ", " Plans", "Plans ", "foo/bar", "foo\\bar", "a\nb", "a\u{85}b",
        ] {
            assert!(member(label).validate().is_err(), "{label:?}");
        }
        assert!(member(&"é".repeat(40)).validate().is_ok());
        assert!(member(&"é".repeat(41)).validate().is_err());
        assert!(member("분류 1").validate().is_ok());
        assert_ne!(member("Plans"), member("plans"));
        for revision in ["c".repeat(63), "C".repeat(64), "g".repeat(64)] {
            assert!(Member {
                revision,
                ..member("Plans")
            }
            .validate()
            .is_err());
        }
    }

    #[test]
    fn decoding_checks_identity_scope_size_and_wire_format() {
        let record = fixed(Op::Remove(member("Plans")), 1);
        let (id, bytes) = record.encode().unwrap();
        assert_eq!(Record::decode(&scope(), &id, &bytes).unwrap(), record);
        assert!(Record::decode(&scope(), &id.to_uppercase(), &bytes).is_err());
        assert!(Record::decode(&scope(), &"0".repeat(64), &bytes).is_err());
        let different_scope = Scope {
            epoch: Some("d".repeat(64)),
            ..scope()
        };
        assert!(Record::decode(&different_scope, &id, &bytes).is_err());
        let mut records = BTreeMap::new();
        insert(&mut records, record.clone());
        let scoped = Record {
            scope: different_scope,
            ..record.clone()
        };
        insert(&mut records, scoped);
        assert!(members(&records).is_err());

        let mut padded = bytes.clone();
        padded.push(b' ');
        let invalid_record = |candidate: &[u8]| {
            let id = blake3::hash(candidate).to_hex().to_string();
            assert!(Record::decode(&scope(), &id, candidate).is_err());
        };
        invalid_record(&padded);
        invalid_record(&vec![b' '; RECORD_LIMIT + 1]);
        let future = Record {
            version: VERSION + 1,
            ..record
        };
        invalid_record(&serde_json::to_vec(&future).unwrap());

        let dependency = "e".repeat(64);
        let add = fixed(
            Op::Add(member("Plans"), BTreeSet::from([dependency.clone()])),
            2,
        );
        let mut duplicate = serde_json::to_string(&add).unwrap();
        duplicate = duplicate.replace(&dependency, &format!("{dependency}\",\"{dependency}"));
        invalid_record(duplicate.as_bytes());
    }

    #[test]
    fn a_full_dependency_list_fits_but_is_not_silently_truncated() {
        let key = member(&"\"".repeat(COLLECTION_LIMIT));
        let mut records = BTreeMap::new();
        for i in 0..OBSERVED_LIMIT {
            insert(&mut records, fixed(Op::Remove(key.clone()), i));
        }
        let mut add = Record::add(scope(), key.clone(), &records).unwrap();
        add.nonce = format!("{OBSERVED_LIMIT:032x}");
        let (id, bytes) = add.encode().unwrap();
        assert!(Record::decode(&scope(), &id, &bytes).is_ok());
        insert(&mut records, add);
        assert_eq!(members(&records).unwrap(), vec![key.clone()]);
        insert(
            &mut records,
            fixed(Op::Remove(key.clone()), OBSERVED_LIMIT + 1),
        );
        assert!(Record::add(scope(), key, &records).is_err());
        assert!(members(&records).unwrap().is_empty());
    }
}
