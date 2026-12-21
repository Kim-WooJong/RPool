//! Pure, bounded link event model: stable link identity, immutable original,
//! observed-head path assignment and an unlink tombstone that always wins.
//!
//! No filesystem, transport or clock. Every set is verified as a whole:
//! content IDs, one scope, no dangling or cross-link references, no cycles and
//! the record/byte bounds. Nothing here resolves a link to a source; the caller
//! must check the actual published revision before opening anything.
use crate::collections::model::Scope;
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Records = BTreeMap<String, Record>;

const VERSION: u32 = 1;
const DOMAIN: &str = "rpool.links.v1";
const RECORD_LIMIT: usize = 64 * 1024;
const RECORDS_LIMIT: usize = 4096;
const TOTAL_LIMIT: usize = 16 * 1024 * 1024;
// 67 encoded bytes per observed ID: 512 stays far below the record limit. A link
// with more concurrent heads can still be unlinked, which needs no observed set.
const OBSERVED_LIMIT: usize = 512;

struct Limits {
    path: usize,
    component: usize,
    depth: usize,
    portable: bool,
}

/// User-chosen link path: portable on Windows, macOS and Linux.
const ALIAS: Limits = Limits { path: 1024, component: 255, depth: 32, portable: true };
/// Historical pool path of the original. Structural checks only; never used to
/// write a file.
const ORIGINAL: Limits = Limits { path: 4096, component: 1024, depth: 256, portable: false };

fn is_false(value: &bool) -> bool {
    !*value
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_scope(scope: &Scope) -> Result<()> {
    ensure!(lower_hex(&scope.pool, 64), "invalid link pool hash");
    if let Some(epoch) = &scope.epoch {
        ensure!(lower_hex(epoch, 64), "invalid link epoch hash");
    }
    ensure!(lower_hex(&scope.binding, 64), "invalid link binding hash");
    Ok(())
}

// ---------------------------------------------------------------- paths

/// Format/bidi/invisible characters that make visually identical names.
fn invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{17B4}' | '\u{17B5}' | '\u{180B}'..='\u{180E}'
        | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}'
        | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}' | '\u{FFF9}'..='\u{FFFC}' | '\u{E0000}'..='\u{E007F}')
}

/// Combining diacritics and conjoining Hangul jamo: the common decomposed (NFD)
/// spellings. Refused so that the NFC and NFD spellings of a name cannot both
/// exist as distinct aliases. This is not full Unicode normalization.
fn decomposed(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036F}' | '\u{1100}'..='\u{11FF}' | '\u{A960}'..='\u{A97F}' | '\u{D7B0}'..='\u{D7FF}')
}

fn reserved_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    let mut chars = upper.chars();
    let (a, b, c, d, e) = (chars.next(), chars.next(), chars.next(), chars.next(), chars.next());
    let prefix = [a, b, c];
    let device = prefix == [Some('C'), Some('O'), Some('M')] || prefix == [Some('L'), Some('P'), Some('T')];
    device && e.is_none() && matches!(d, Some('0'..='9' | '¹' | '²' | '³'))
}

fn check_portable(component: &str, what: &str) -> Result<()> {
    ensure!(
        component.trim() == component && !component.ends_with('.'),
        "{what} components must not start or end with whitespace or end with a dot"
    );
    for c in component.chars() {
        ensure!(
            !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')
                && !(c.is_whitespace() && c != ' ')
                && !invisible(c),
            "{what} contains a character that is not portable"
        );
        ensure!(
            !decomposed(c),
            "{what} must use precomposed (NFC) characters"
        );
    }
    ensure!(!reserved_name(component), "{what} uses a reserved device name");
    Ok(())
}

fn check_path(path: &str, limits: &Limits, what: &str) -> Result<()> {
    ensure!(
        !path.is_empty() && path.len() <= limits.path,
        "{what} must be 1–{} bytes",
        limits.path
    );
    let mut depth = 0usize;
    for component in path.split('/') {
        depth += 1;
        ensure!(depth <= limits.depth, "{what} is nested deeper than {} components", limits.depth);
        ensure!(
            !component.is_empty(),
            "{what} must be relative with no empty components"
        );
        ensure!(
            component.len() <= limits.component,
            "{what} component exceeds {} bytes",
            limits.component
        );
        ensure!(component != "." && component != "..", "{what} must not contain . or .. components");
        ensure!(
            !component.chars().any(|c| c.is_control() || c == '\\'),
            "{what} must not contain control characters or backslashes"
        );
        if limits.portable {
            check_portable(component, what)?;
        }
    }
    Ok(())
}

/// Conservative collision key: case-insensitive (full upper→lower fold, so
/// `ß`/`ss` and `ſ`/`s` also collide). Components never contain `/`, so the
/// joined key keeps the component structure.
fn fold_key(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if c == '/' {
            out.push('/');
        } else {
            for upper in c.to_uppercase() {
                out.extend(upper.to_lowercase());
            }
        }
    }
    out
}

/// `shorter` is a strict component-wise ancestor of `longer`.
fn ancestor(shorter: &str, longer: &str) -> bool {
    longer.len() > shorter.len()
        && longer.starts_with(shorter)
        && longer.as_bytes()[shorter.len()] == b'/'
}

// -------------------------------------------------------------- records

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Op {
    /// The record's own content ID becomes the stable link identity.
    /// `original`/`revision` are the exact file the link was made from. With
    /// `follow` they are only the starting anchor; a fixed link (no `follow`
    /// field at all, byte-identical to earlier records) names exactly them.
    /// A following record carries `"follow":true`, which readers that do not
    /// know the field reject (unknown field, and the re-encoding differs), so
    /// an old reader fails closed instead of treating it as a fixed link.
    Create {
        alias: String,
        original: String,
        revision: String,
        #[serde(default, skip_serializing_if = "is_false")]
        follow: bool,
    },
    /// Supersedes exactly the observed path events of this link.
    Assign { link: String, path: String, observed: BTreeSet<String> },
    /// Permanent tombstone; wins over any concurrent or later Assign.
    Unlink { link: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    domain: String,
    version: u32,
    scope: Scope,
    nonce: String,
    op: Op,
}

impl Record {
    fn new(scope: &Scope, op: Op) -> Result<Self> {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|e| anyhow!("link record nonce: {e}"))?;
        let record = Self {
            domain: DOMAIN.into(),
            version: VERSION,
            scope: scope.clone(),
            nonce: data_encoding::HEXLOWER.encode(&nonce),
            op,
        };
        record.validate()?;
        Ok(record)
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.domain == DOMAIN, "not a link record");
        ensure!(self.version == VERSION, "unsupported link record version");
        validate_scope(&self.scope)?;
        ensure!(lower_hex(&self.nonce, 32), "invalid link record nonce");
        match &self.op {
            Op::Create { alias, original, revision, .. } => {
                check_path(alias, &ALIAS, "link alias")?;
                check_path(original, &ORIGINAL, "original path")?;
                ensure!(lower_hex(revision, 64), "invalid original revision");
            }
            Op::Assign { link, path, observed } => {
                ensure!(lower_hex(link, 64), "invalid link ID");
                check_path(path, &ALIAS, "link alias")?;
                ensure!(
                    !observed.is_empty() && observed.len() <= OBSERVED_LIMIT,
                    "link move must observe 1–{OBSERVED_LIMIT} events"
                );
                ensure!(observed.iter().all(|id| lower_hex(id, 64)), "invalid observed link event ID");
            }
            Op::Unlink { link } => ensure!(lower_hex(link, 64), "invalid link ID"),
        }
        Ok(())
    }

    /// Canonical bytes: fixed field order, sorted observed set, compact JSON.
    fn bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= RECORD_LIMIT, "link record exceeds size limit");
        Ok(bytes)
    }

    fn encode(&self) -> Result<(String, Vec<u8>)> {
        let bytes = self.bytes()?;
        Ok((blake3::hash(&bytes).to_hex().to_string(), bytes))
    }

    #[allow(dead_code)]
    pub(super) fn decode(scope: &Scope, id: &str, bytes: &[u8]) -> Result<Self> {
        decode(scope, id, bytes)
    }
}

/// Verify the content ID, scope, domain and the exact canonical encoding.
pub(super) fn decode(scope: &Scope, id: &str, bytes: &[u8]) -> Result<Record> {
    ensure!(bytes.len() <= RECORD_LIMIT, "link record exceeds size limit");
    ensure!(
        lower_hex(id, 64) && blake3::hash(bytes).to_hex().as_str() == id,
        "link record ID mismatch"
    );
    validate_scope(scope)?;
    let record: Record = serde_json::from_slice(bytes).context("invalid link record JSON")?;
    ensure!(&record.scope == scope, "link record scope mismatch");
    ensure!(record.bytes()? == bytes, "noncanonical link record encoding");
    Ok(record)
}

// ----------------------------------------------------------------- view

struct LinkView<'a> {
    original: &'a str,
    revision: &'a str,
    follow: bool,
    removed: bool,
    /// Unsuperseded path events: (event ID, path).
    heads: Vec<(&'a str, &'a str)>,
}

struct View<'a> {
    scope: Option<&'a Scope>,
    total: usize,
    links: BTreeMap<&'a str, LinkView<'a>>,
}

/// Verify the whole set and derive each link's heads. Fails closed on any
/// malformed, cross-scope, dangling, cross-link or cyclic evidence.
fn build(records: &Records) -> Result<View<'_>> {
    ensure!(records.len() <= RECORDS_LIMIT, "too many link records");
    let mut total = 0usize;
    let mut scope: Option<&Scope> = None;
    for (id, record) in records {
        let bytes = record.bytes()?;
        total += bytes.len();
        ensure!(total <= TOTAL_LIMIT, "link records exceed total size limit");
        ensure!(
            lower_hex(id, 64) && blake3::hash(&bytes).to_hex().as_str() == id,
            "link record ID mismatch"
        );
        match scope {
            Some(first) => ensure!(&record.scope == first, "link records from different roots"),
            None => scope = Some(&record.scope),
        }
    }

    let mut links: BTreeMap<&str, LinkView> = BTreeMap::new();
    // Every Create/Assign event: ID -> (link, path).
    let mut events: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    for (id, record) in records {
        if let Op::Create { alias, original, revision, follow } = &record.op {
            links.insert(
                id.as_str(),
                LinkView {
                    original: original.as_str(),
                    revision: revision.as_str(),
                    follow: *follow,
                    removed: false,
                    heads: Vec::new(),
                },
            );
            events.insert(id.as_str(), (id.as_str(), alias.as_str()));
        }
    }
    for (id, record) in records {
        match &record.op {
            Op::Create { .. } => {}
            Op::Assign { link, path, .. } => {
                ensure!(links.contains_key(link.as_str()), "link move references an unknown link");
                events.insert(id.as_str(), (link.as_str(), path.as_str()));
            }
            Op::Unlink { link } => {
                links
                    .get_mut(link.as_str())
                    .context("link tombstone references an unknown link")?
                    .removed = true;
            }
        }
    }

    let mut observed_all: BTreeSet<&str> = BTreeSet::new();
    let mut waiting: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (id, record) in records {
        match &record.op {
            Op::Create { .. } => {
                waiting.insert(id.as_str(), 0);
            }
            Op::Assign { link, observed, .. } => {
                for seen in observed {
                    let (seen_link, _) = events
                        .get(seen.as_str())
                        .context("link move observes an unknown or non-path event")?;
                    ensure!(*seen_link == link.as_str(), "link move observes another link's event");
                    observed_all.insert(seen.as_str());
                    dependents.entry(seen.as_str()).or_default().push(id.as_str());
                }
                waiting.insert(id.as_str(), observed.len());
            }
            Op::Unlink { .. } => {}
        }
    }

    // Iterative topological pass: a cyclic observation graph never drains.
    let mut ready: Vec<&str> = waiting.iter().filter(|(_, n)| **n == 0).map(|(id, _)| *id).collect();
    let mut drained = 0usize;
    while let Some(id) = ready.pop() {
        drained += 1;
        for next in dependents.get(id).map(Vec::as_slice).unwrap_or(&[]) {
            let count = waiting.get_mut(next).context("link event graph is inconsistent")?;
            *count = count.checked_sub(1).context("link event graph is inconsistent")?;
            if *count == 0 {
                ready.push(*next);
            }
        }
    }
    ensure!(drained == waiting.len(), "link event graph is cyclic");

    for (id, (link, path)) in &events {
        if !observed_all.contains(id) {
            links
                .get_mut(link)
                .context("link event graph is inconsistent")?
                .heads
                .push((*id, *path));
        }
    }
    ensure!(links.values().all(|l| !l.heads.is_empty()), "link without a path head");
    Ok(View { scope, total, links })
}

/// Live links whose head paths collide with another live link: equal after the
/// conservative fold, or one is a folder prefix of the other.
fn colliding<'a>(view: &View<'a>) -> BTreeSet<&'a str> {
    let mut keys: BTreeMap<String, BTreeSet<&'a str>> = BTreeMap::new();
    for (id, link) in &view.links {
        if !link.removed {
            for (_, path) in &link.heads {
                keys.entry(fold_key(path)).or_default().insert(*id);
            }
        }
    }
    let mut bad = BTreeSet::new();
    for (key, owners) in &keys {
        if owners.len() > 1 {
            bad.extend(owners.iter().copied());
        }
        for (pos, _) in key.match_indices('/') {
            if let Some(parents) = keys.get(&key[..pos]) {
                for parent in parents {
                    if owners.len() > 1 || !owners.contains(parent) {
                        bad.insert(*parent);
                    }
                }
                for child in owners {
                    if parents.len() > 1 || !parents.contains(child) {
                        bad.insert(*child);
                    }
                }
            }
        }
    }
    bad
}

// ------------------------------------------------------------- projection

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Row {
    /// Stable link identity (content ID of its Create event).
    pub(super) id: String,
    /// Every current choice, sorted and unique. More than one means conflict.
    pub(super) paths: Vec<String>,
    /// Creation anchor. For a following link this is only where it started.
    pub(super) original: String,
    pub(super) revision: String,
    /// The link follows its file (see `Op::Create`); otherwise it is fixed.
    pub(super) follow: bool,
    /// Concurrent moves, or a duplicate/folder-prefix path shared with another
    /// link. A conflicted row must not be opened.
    pub(super) conflict: bool,
}

/// Verify a complete single-scope set and return live links ordered by ID.
/// Independent of record arrival order; unlinked links are omitted.
pub(super) fn project(records: &Records) -> Result<Vec<Row>> {
    let view = build(records)?;
    let bad = colliding(&view);
    let mut rows = Vec::new();
    for (id, link) in &view.links {
        if link.removed {
            continue;
        }
        let paths: BTreeSet<&str> = link.heads.iter().map(|(_, path)| *path).collect();
        rows.push(Row {
            id: (*id).to_string(),
            conflict: paths.len() > 1 || bad.contains(id),
            paths: paths.into_iter().map(str::to_string).collect(),
            original: link.original.to_string(),
            revision: link.revision.to_string(),
            follow: link.follow,
        });
    }
    Ok(rows)
}

// ----------------------------------------------------------------- events

/// Verify the set and that a new event still fits every bound.
fn prepare<'a>(scope: &Scope, records: &'a Records) -> Result<View<'a>> {
    validate_scope(scope)?;
    let view = build(records)?;
    if let Some(found) = view.scope {
        ensure!(found == scope, "link records belong to a different root");
    }
    ensure!(records.len() < RECORDS_LIMIT, "link record limit reached");
    Ok(view)
}

fn seal(scope: &Scope, view: &View, op: Op) -> Result<(String, Vec<u8>)> {
    let (id, bytes) = Record::new(scope, op)?.encode()?;
    ensure!(
        view.total + bytes.len() <= TOTAL_LIMIT,
        "link records exceed total size limit"
    );
    Ok((id, bytes))
}

/// Refuse a locally visible collision instead of creating one.
fn check_free(view: &View, target: &str, except: Option<&str>) -> Result<()> {
    let key = fold_key(target);
    for (id, link) in &view.links {
        if link.removed || Some(*id) == except {
            continue;
        }
        for (_, path) in &link.heads {
            let other = fold_key(path);
            if key == other || ancestor(&key, &other) || ancestor(&other, &key) {
                bail!("link path collides with existing link path {path}");
            }
        }
    }
    Ok(())
}

fn live<'v, 'a>(view: &'v View<'a>, id: &str) -> Result<&'v LinkView<'a>> {
    ensure!(lower_hex(id, 64), "invalid link ID");
    let link = view.links.get(id).context("unknown link")?;
    ensure!(!link.removed, "link is already unlinked");
    Ok(link)
}

/// New fixed link: new identity, immutable exact original (path + published
/// revision). Any number of aliases may name the same revision. The bytes and
/// ID are exactly those of earlier versions.
pub(super) fn create(
    scope: &Scope,
    records: &Records,
    alias: &str,
    original: &str,
    revision: &str,
) -> Result<(String, Vec<u8>)> {
    create_with(scope, records, alias, original, revision, false)
}

/// New following link: the same anchor, plus `follow`. Whether and where the
/// file moved is decided by the caller from verified evidence, never here.
pub(super) fn create_following(
    scope: &Scope,
    records: &Records,
    alias: &str,
    original: &str,
    revision: &str,
) -> Result<(String, Vec<u8>)> {
    create_with(scope, records, alias, original, revision, true)
}

fn create_with(
    scope: &Scope,
    records: &Records,
    alias: &str,
    original: &str,
    revision: &str,
    follow: bool,
) -> Result<(String, Vec<u8>)> {
    let view = prepare(scope, records)?;
    check_path(alias, &ALIAS, "link alias")?;
    check_path(original, &ORIGINAL, "original path")?;
    ensure!(lower_hex(revision, 64), "invalid original revision");
    check_free(&view, alias, None)?;
    seal(
        scope,
        &view,
        Op::Create {
            alias: alias.into(),
            original: original.into(),
            revision: revision.into(),
            follow,
        },
    )
}

/// One event moves/renames the link and supersedes every currently observed
/// head, so it also resolves competing paths.
pub(super) fn move_link(
    scope: &Scope,
    records: &Records,
    id: &str,
    alias: &str,
) -> Result<(String, Vec<u8>)> {
    let view = prepare(scope, records)?;
    let link = live(&view, id)?;
    check_path(alias, &ALIAS, "link alias")?;
    ensure!(
        !(link.heads.len() == 1 && link.heads[0].1 == alias),
        "link is already at that path"
    );
    ensure!(
        link.heads.len() <= OBSERVED_LIMIT,
        "too many concurrent link paths to move; unlink instead"
    );
    check_free(&view, alias, Some(id))?;
    let observed = link.heads.iter().map(|(event, _)| (*event).to_string()).collect();
    seal(scope, &view, Op::Assign { link: id.into(), path: alias.into(), observed })
}

/// Tombstone. Needs no observed set, so it is always possible and wins over
/// every concurrent or later move of the same link.
pub(super) fn unlink(scope: &Scope, records: &Records, id: &str) -> Result<(String, Vec<u8>)> {
    let view = prepare(scope, records)?;
    live(&view, id)?;
    seal(scope, &view, Op::Unlink { link: id.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        Scope { pool: "a".repeat(64), epoch: None, binding: "b".repeat(64) }
    }

    fn rev() -> String {
        "c".repeat(64)
    }

    fn put(records: &mut Records, op: Op, nonce: usize) -> String {
        let record = Record {
            domain: DOMAIN.into(),
            version: VERSION,
            scope: scope(),
            nonce: format!("{nonce:032x}"),
            op,
        };
        let (id, bytes) = record.encode().unwrap();
        records.insert(id.clone(), decode(&scope(), &id, &bytes).unwrap());
        id
    }

    fn create_op(alias: &str) -> Op {
        Op::Create {
            alias: alias.into(),
            original: "Docs/file.pdf".into(),
            revision: rev(),
            follow: false,
        }
    }

    fn follow_op(alias: &str) -> Op {
        Op::Create {
            alias: alias.into(),
            original: "Docs/file.pdf".into(),
            revision: rev(),
            follow: true,
        }
    }

    fn assign(link: &str, path: &str, seen: &[&String]) -> Op {
        Op::Assign {
            link: link.into(),
            path: path.into(),
            observed: seen.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn add(records: &mut Records, made: (String, Vec<u8>)) -> String {
        let record = decode(&scope(), &made.0, &made.1).unwrap();
        records.insert(made.0.clone(), record);
        made.0
    }

    #[test]
    fn alias_paths_are_bounded_and_portable() {
        for ok in ["Research/Reports/file.pdf", "a", "한글/보고서.pdf", "a b/c.d"] {
            check_path(ok, &ALIAS, "alias").unwrap();
        }
        for bad in [
            "", "/abs", "a//b", "a/", "./a", "a/./b", "../a", "a/..", "a\\b", "C:/x", "a\u{0}b",
            "a\tb", "con", "NUL.txt", "a/COM1.log", "x. ", " x", "x.", "a?b", "e\u{301}",
            "\u{1112}\u{1161}", "a\u{202E}b", "a\u{00A0}b",
        ] {
            assert!(check_path(bad, &ALIAS, "alias").is_err(), "{bad:?}");
        }
        assert!(check_path(&vec!["a"; 33].join("/"), &ALIAS, "alias").is_err());
        assert!(check_path(&vec!["a"; 32].join("/"), &ALIAS, "alias").is_ok());
        assert!(check_path(&"a".repeat(256), &ALIAS, "alias").is_err());
    }

    #[test]
    fn many_aliases_for_one_revision_coexist() {
        let mut records = Records::new();
        for (n, alias) in ["A/x.pdf", "B/x.pdf", "B/y.pdf"].into_iter().enumerate() {
            let made = create(&scope(), &records, alias, "Docs/file.pdf", &rev()).unwrap();
            add(&mut records, made);
            assert_eq!(project(&records).unwrap().len(), n + 1);
        }
        assert!(project(&records).unwrap().iter().all(|r| !r.conflict));
    }

    #[test]
    fn concurrent_moves_show_all_choices_and_a_move_resolves() {
        let mut records = Records::new();
        let link = put(&mut records, create_op("Old/a.pdf"), 1);
        let one = put(&mut records, assign(&link, "One/a.pdf", &[&link]), 2);
        let two = put(&mut records, assign(&link, "Two/a.pdf", &[&link]), 3);
        let row = &project(&records).unwrap()[0];
        assert!(row.conflict);
        assert_eq!(row.paths, ["One/a.pdf", "Two/a.pdf"]);
        let made = move_link(&scope(), &records, &link, "Final/a.pdf").unwrap();
        let record = decode(&scope(), &made.0, &made.1).unwrap();
        assert!(matches!(&record.op, Op::Assign { observed, .. }
            if observed == &BTreeSet::from([one, two])));
        add(&mut records, made);
        let row = &project(&records).unwrap()[0];
        assert!(!row.conflict);
        assert_eq!(row.paths, ["Final/a.pdf"]);
    }

    #[test]
    fn identical_concurrent_moves_converge_without_conflict() {
        let mut records = Records::new();
        let link = put(&mut records, create_op("Old/a.pdf"), 1);
        put(&mut records, assign(&link, "New/a.pdf", &[&link]), 2);
        put(&mut records, assign(&link, "New/a.pdf", &[&link]), 3);
        let row = &project(&records).unwrap()[0];
        assert!(!row.conflict);
        assert_eq!(row.paths, ["New/a.pdf"]);
    }

    #[test]
    fn unlink_wins_over_concurrent_and_later_moves_but_recreate_is_new() {
        let mut records = Records::new();
        let link = put(&mut records, create_op("A/a.pdf"), 1);
        put(&mut records, assign(&link, "B/a.pdf", &[&link]), 2);
        put(&mut records, Op::Unlink { link: link.clone() }, 3);
        put(&mut records, assign(&link, "C/a.pdf", &[&link]), 4);
        assert!(project(&records).unwrap().is_empty());
        assert!(move_link(&scope(), &records, &link, "D/a.pdf").is_err());
        assert!(unlink(&scope(), &records, &link).is_err());
        let made = create(&scope(), &records, "A/a.pdf", "Docs/file.pdf", &rev()).unwrap();
        assert_ne!(made.0, link);
        add(&mut records, made);
        assert_eq!(project(&records).unwrap().len(), 1);
    }

    #[test]
    fn duplicate_case_and_folder_prefix_paths_conflict() {
        let mut records = Records::new();
        let a = put(&mut records, create_op("Docs/Report"), 1);
        let b = put(&mut records, create_op("docs/report"), 2);
        let c = put(&mut records, create_op("Docs/Report/file.pdf"), 3);
        let d = put(&mut records, create_op("Other/file.pdf"), 4);
        for row in project(&records).unwrap() {
            assert_eq!(row.conflict, row.id != d, "{}", row.id);
        }
        // Resolution by unlinking the competing file/folder leaves the rest valid.
        put(&mut records, Op::Unlink { link: b.clone() }, 5);
        put(&mut records, Op::Unlink { link: c.clone() }, 6);
        assert!(project(&records).unwrap().iter().all(|r| !r.conflict));
        assert!(project(&records).unwrap().iter().any(|r| r.id == a));
    }

    #[test]
    fn local_events_refuse_visible_collisions() {
        let mut records = Records::new();
        let a = put(&mut records, create_op("Docs/a.pdf"), 1);
        assert!(create(&scope(), &records, "DOCS/A.PDF", "x", &rev()).is_err());
        assert!(create(&scope(), &records, "Docs/a.pdf/b", "x", &rev()).is_err());
        assert!(create(&scope(), &records, "Docs", "x", &rev()).is_err());
        let b = put(&mut records, create_op("Docs/b.pdf"), 2);
        assert!(move_link(&scope(), &records, &b, "docs/A.pdf").is_err());
        assert!(move_link(&scope(), &records, &a, "Docs/a.pdf").is_err());
        assert!(move_link(&scope(), &records, &a, "Docs/c.pdf").is_ok());
    }

    #[test]
    fn dangling_cross_link_cyclic_and_cross_root_sets_are_rejected() {
        let ghost = "d".repeat(64);
        let mut records = Records::new();
        put(&mut records, Op::Unlink { link: ghost.clone() }, 1);
        assert!(project(&records).is_err());

        let mut records = Records::new();
        let a = put(&mut records, create_op("A/a"), 1);
        let b = put(&mut records, create_op("B/b"), 2);
        put(&mut records, assign(&a, "C/c", &[&b]), 3);
        assert!(project(&records).is_err());

        let mut records = Records::new();
        let a = put(&mut records, create_op("A/a"), 1);
        put(&mut records, assign(&a, "C/c", &[&ghost]), 2);
        assert!(project(&records).is_err());

        let mut records = Records::new();
        let a = put(&mut records, create_op("A/a"), 1);
        let one = put(&mut records, assign(&a, "B/b", &[&a]), 2);
        assert!(project(&records).is_ok());
        records.get_mut(&one).unwrap().nonce = format!("{:032x}", 9);
        assert!(project(&records).is_err(), "mutated record must fail its ID");

        let mut records = Records::new();
        put(&mut records, create_op("A/a"), 1);
        let mut other = scope();
        other.binding = "e".repeat(64);
        let foreign = Record {
            domain: DOMAIN.into(),
            version: VERSION,
            scope: other.clone(),
            nonce: format!("{:032x}", 2),
            op: create_op("B/b"),
        };
        let (id, _) = foreign.encode().unwrap();
        records.insert(id, foreign);
        assert!(project(&records).is_err());
        assert!(create(&other, &records, "Z/z", "x", &rev()).is_err());
    }

    #[test]
    fn decode_requires_canonical_bytes_id_and_scope() {
        let records = Records::new();
        let (id, bytes) = create(&scope(), &records, "A/a.pdf", "Docs/file.pdf", &rev()).unwrap();
        assert!(decode(&scope(), &id, &bytes).is_ok());
        let mut other = scope();
        other.pool = "f".repeat(64);
        assert!(decode(&other, &id, &bytes).is_err());
        assert!(decode(&scope(), &"0".repeat(64), &bytes).is_err());
        let spaced = String::from_utf8(bytes.clone()).unwrap().replacen(":", ": ", 1);
        let spaced_id = blake3::hash(spaced.as_bytes()).to_hex().to_string();
        assert!(decode(&scope(), &spaced_id, spaced.as_bytes()).is_err());
        let extra = String::from_utf8(bytes).unwrap().replacen("{\"domain", "{\"x\":1,\"domain", 1);
        let extra_id = blake3::hash(extra.as_bytes()).to_hex().to_string();
        assert!(decode(&scope(), &extra_id, extra.as_bytes()).is_err());
    }

    #[test]
    fn record_count_limit_holds() {
        let mut many = Records::new();
        for n in 0..RECORDS_LIMIT {
            put(&mut many, create_op(&format!("L{n}/a")), n + 1);
        }
        assert_eq!(project(&many).unwrap().len(), RECORDS_LIMIT);
        assert!(create(&scope(), &many, "Z/z", "x", &rev()).is_err());
    }

    /// The previous wire format, copied verbatim: no `follow` field.
    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "snake_case")]
    enum OldOp {
        Create { alias: String, original: String, revision: String },
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OldRecord {
        domain: String,
        version: u32,
        scope: Scope,
        nonce: String,
        op: OldOp,
    }

    #[test]
    fn fixed_create_bytes_and_ids_are_unchanged() {
        let new = Record {
            domain: DOMAIN.into(),
            version: VERSION,
            scope: scope(),
            nonce: format!("{:032x}", 7),
            op: create_op("A/a.pdf"),
        };
        let old = OldRecord {
            domain: DOMAIN.into(),
            version: VERSION,
            scope: scope(),
            nonce: format!("{:032x}", 7),
            op: OldOp::Create {
                alias: "A/a.pdf".into(),
                original: "Docs/file.pdf".into(),
                revision: rev(),
            },
        };
        let (id, bytes) = new.encode().unwrap();
        let old_bytes = serde_json::to_vec(&old).unwrap();
        assert_eq!(bytes, old_bytes);
        assert_eq!(id, blake3::hash(&old_bytes).to_hex().to_string());
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("follow"));
        assert!(text.ends_with(&format!(
            "\"op\":{{\"create\":{{\"alias\":\"A/a.pdf\",\"original\":\"Docs/file.pdf\",\"revision\":\"{}\"}}}}}}",
            rev()
        )));
        // The public fixed constructor yields a record the old reader accepts.
        let (_, made) = create(&scope(), &Records::new(), "A/a.pdf", "Docs/file.pdf", &rev()).unwrap();
        let parsed: OldRecord = serde_json::from_slice(&made).unwrap();
        assert_eq!(serde_json::to_vec(&parsed).unwrap(), made);
        assert!(!project_one(&made).follow);
    }

    fn project_one(bytes: &[u8]) -> Row {
        let id = blake3::hash(bytes).to_hex().to_string();
        let mut records = Records::new();
        records.insert(id.clone(), decode(&scope(), &id, bytes).unwrap());
        project(&records).unwrap().remove(0)
    }

    #[test]
    fn following_records_are_distinct_and_fail_closed_for_old_readers() {
        let records = Records::new();
        let (fixed_id, fixed) = create(&scope(), &records, "A/a.pdf", "Docs/file.pdf", &rev()).unwrap();
        let (id, bytes) = create_following(&scope(), &records, "A/a.pdf", "Docs/file.pdf", &rev()).unwrap();
        assert_ne!(id, fixed_id);
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.ends_with(&format!(
            "\"revision\":\"{}\",\"follow\":true}}}}}}",
            rev()
        )));
        // A reader without the field never accepts it as a fixed link: the old
        // decoder fails on the unknown field or, failing that, on the canonical
        // re-encoding check (the bytes would differ).
        let refused = match serde_json::from_slice::<OldRecord>(&bytes) {
            Err(_) => true,
            Ok(old) => serde_json::to_vec(&old).unwrap() != bytes,
        };
        assert!(refused);
        assert!(serde_json::from_slice::<OldRecord>(&fixed).is_ok());
        let row = project_one(&bytes);
        assert!(row.follow && row.original == "Docs/file.pdf" && row.revision == rev());
        // Only the canonical encoding is accepted: no explicit false, no other spelling.
        let explicit = text.replacen("\"follow\":true", "\"follow\":false", 1);
        let explicit_id = blake3::hash(explicit.as_bytes()).to_hex().to_string();
        assert!(decode(&scope(), &explicit_id, explicit.as_bytes()).is_err());
        let plain = text.replacen(",\"follow\":true", "", 1);
        let plain_id = blake3::hash(plain.as_bytes()).to_hex().to_string();
        assert_ne!(plain_id, id);
        assert!(!project_one(plain.as_bytes()).follow);
        let loose = text.replacen("\"follow\":true", "\"follow\": true", 1);
        let loose_id = blake3::hash(loose.as_bytes()).to_hex().to_string();
        assert!(decode(&scope(), &loose_id, loose.as_bytes()).is_err());
    }

    #[test]
    fn following_links_keep_path_collision_move_and_unlink_semantics() {
        let mut records = Records::new();
        let fixed = create(&scope(), &records, "Docs/a.pdf", "Docs/file.pdf", &rev()).unwrap();
        add(&mut records, fixed);
        // Both modes share one path namespace.
        assert!(create_following(&scope(), &records, "DOCS/A.PDF", "Docs/file.pdf", &rev()).is_err());
        assert!(create_following(&scope(), &records, "Docs/a.pdf/b", "Docs/file.pdf", &rev()).is_err());
        assert!(create_following(&scope(), &records, "A/../b", "Docs/file.pdf", &rev()).is_err());
        assert!(create_following(&scope(), &records, "Docs/b.pdf", "Docs/file.pdf", "short").is_err());
        let made = create_following(&scope(), &records, "Docs/b.pdf", "Docs/file.pdf", &rev()).unwrap();
        let link = add(&mut records, made);
        let rows = project(&records).unwrap();
        assert_eq!(rows.iter().filter(|r| r.follow).count(), 1);
        assert!(rows.iter().all(|r| !r.conflict));
        assert!(move_link(&scope(), &records, &link, "docs/A.pdf").is_err());
        let moved = move_link(&scope(), &records, &link, "Moved/b.pdf").unwrap();
        add(&mut records, moved);
        let row = project(&records).unwrap().into_iter().find(|r| r.id == link).unwrap();
        assert!(row.follow && row.paths == ["Moved/b.pdf"]);
        // Concurrent moves and the tombstone behave as for fixed links.
        let one = put(&mut records, assign(&link, "One/b.pdf", &[&link]), 20);
        assert!(one != link);
        put(&mut records, Op::Unlink { link: link.clone() }, 21);
        assert!(project(&records).unwrap().iter().all(|r| r.id != link));
        assert!(unlink(&scope(), &records, &link).is_err());
    }

    #[test]
    fn follow_records_of_either_mode_round_trip_in_one_set() {
        let mut records = Records::new();
        put(&mut records, create_op("A/a"), 1);
        put(&mut records, follow_op("B/b"), 2);
        let rows = project(&records).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.iter().filter(|r| r.follow).count(), 1);
    }
}
