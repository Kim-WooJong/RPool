//! Version *candidates*: same-looking names whose stored contents differ.
//! Pure and bounded: it sees only displayed row numbers, logical paths and the
//! already-computed exact-duplicate group of each row. It never sees a digest,
//! a file body, a time or hidden rows, and it never proves a relationship.
use super::super::MAX_ROWS;
use serde::Serialize;
use std::collections::BTreeMap;

/// Evidence this review cannot supply. Treat each as unknown, not as "no".
pub(crate) const MISSING_EVIDENCE: [&str; 4] = [
    "stored-version-history",
    "modification-times",
    "file-bodies",
    "origin-and-order",
];

/// Which kind of trailing name marker a row carries. Never an order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Suffix {
    /// No recognized trailing marker.
    Plain,
    /// `(2)`, `copy`, `copy 2`, `사본`, `コピー`, `副本`.
    Copy,
    /// `v2`, `v1.2`, `ver 3`, `version 3`.
    Version,
    /// `rev 2`, `revision 2`.
    Revision,
}

impl Suffix {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Copy => "copy",
            Self::Version => "version",
            Self::Revision => "revision",
        }
    }
}

/// Fixed vocabulary for why a group was listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Reason {
    SameFolder,
    SameExtension,
    /// Equal after lower-casing and removing at most one trailing marker.
    SameBaseName,
    CopyMarker,
    VersionMarker,
    RevisionMarker,
}

impl Reason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::SameFolder => "same-folder",
            Self::SameExtension => "same-extension",
            Self::SameBaseName => "same-base-name",
            Self::CopyMarker => "copy-marker",
            Self::VersionMarker => "version-marker",
            Self::RevisionMarker => "revision-marker",
        }
    }
}

/// One displayed row inside a candidate group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct VersionMember {
    pub row: usize,
    pub name: Suffix,
    /// First displayed row with the same stored size and digest as this row;
    /// the row itself when no displayed row shares them. A label, not a hash.
    pub content: usize,
}

/// Non-actionable and valid only for this one page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct VersionGroup {
    /// First member row, in the same numbering as duplicate groups.
    pub number: usize,
    pub rows: Vec<VersionMember>,
    /// Distinct stored contents among the members; always at least two.
    pub contents: usize,
    pub reasons: Vec<Reason>,
}

/// Input for one displayed row.
pub(crate) struct Named<'a> {
    pub number: usize,
    pub path: &'a str,
    /// Exact-duplicate group number of this row among displayed rows, if any.
    pub exact: Option<usize>,
}

const SEP: [char; 3] = [' ', '_', '-'];
const COPY_WORDS: [&str; 5] = ["copy", "복사본", "사본", "コピー", "副本"];
const NUMBER_WORDS: [(&str, Suffix); 5] = [
    ("revision", Suffix::Revision),
    ("version", Suffix::Version),
    ("rev", Suffix::Revision),
    ("ver", Suffix::Version),
    ("v", Suffix::Version),
];

/// A short alphanumeric extension containing a letter, else none (so `v1.0`
/// is a version number, not the extension `0`).
fn split(leaf: &str) -> (&str, &str) {
    match leaf.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty()
                && (1..=12).contains(&ext.len())
                && ext.bytes().all(|b| b.is_ascii_alphanumeric())
                && ext.bytes().any(|b| b.is_ascii_alphabetic()) =>
        {
            (stem, ext)
        }
        _ => (leaf, ""),
    }
}

/// What remains in front of a marker, only if separated from it and meaningful.
fn base(before: &str) -> Option<&str> {
    let kept = before.trim_end_matches(SEP);
    (kept.len() < before.len() && kept.chars().any(char::is_alphanumeric)).then_some(kept)
}

/// The part before 1..=`max` trailing ASCII digits.
fn before_digits(s: &str, max: usize) -> Option<&str> {
    let head = s.trim_end_matches(|c: char| c.is_ascii_digit());
    (1..=max).contains(&(s.len() - head.len())).then_some(head)
}

/// `name (2)`: exactly one small number in parentheses.
fn parenthesized(stem: &str) -> Option<&str> {
    let inner = stem.strip_suffix(')')?;
    let open = inner.rfind('(')?;
    let number = &inner[open + 1..];
    if (1..=3).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit()) {
        base(&inner[..open])
    } else {
        None
    }
}

/// `name copy` or `name copy 2`; a bare trailing number is never a marker.
fn copy_word(stem: &str) -> Option<&str> {
    let core = match before_digits(stem, 3) {
        Some(head) if head.ends_with(SEP) => head.trim_end_matches(SEP),
        _ => stem,
    };
    COPY_WORDS
        .iter()
        .find_map(|w| core.strip_suffix(*w).and_then(base))
}

/// Up to three dot-separated numbers of at most four digits each.
fn dotted(number: &str) -> bool {
    let parts: Vec<&str> = number.split('.').collect();
    parts.len() <= 3
        && parts
            .iter()
            .all(|p| (1..=4).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

/// `name v2`, `name_ver3`, `name-rev 2`, `name version 1.2`; the word is required.
fn numbered(stem: &str) -> Option<(&str, Suffix)> {
    let head = stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if !dotted(&stem[head.len()..]) {
        return None;
    }
    let before = head.trim_end_matches(SEP);
    NUMBER_WORDS
        .iter()
        .find_map(|(w, kind)| before.strip_suffix(*w).and_then(base).map(|b| (b, *kind)))
}

/// Remove at most one trailing marker; everything else stays part of the name.
fn strip(stem: &str) -> (&str, Suffix) {
    if let Some(b) = parenthesized(stem).or_else(|| copy_word(stem)) {
        return (b, Suffix::Copy);
    }
    numbered(stem).unwrap_or((stem, Suffix::Plain))
}

struct Entry {
    row: usize,
    name: Suffix,
    content: usize,
}

/// Group only rows in the same folder, with the same extension and the same name
/// once case and one trailing marker are ignored, and at least two distinct
/// stored contents. Cross-folder, bare-number or unrelated names never merge.
pub(crate) fn derive<'a>(items: impl IntoIterator<Item = Named<'a>>) -> Vec<VersionGroup> {
    let mut keyed: BTreeMap<(&'a str, String, String), Vec<Entry>> = BTreeMap::new();
    for item in items.into_iter().take(MAX_ROWS) {
        let (dir, leaf) = item.path.rsplit_once('/').unwrap_or(("", item.path));
        let (stem, ext) = split(leaf);
        let lowered = stem.to_lowercase();
        let (name, suffix) = strip(&lowered);
        keyed
            .entry((dir, ext.to_lowercase(), name.to_owned()))
            .or_default()
            .push(Entry {
                row: item.number,
                name: suffix,
                content: item.exact.unwrap_or(item.number),
            });
    }
    let mut groups = Vec::new();
    for ((_, ext, _), mut members) in keyed {
        members.sort_by_key(|m| m.row);
        let mut contents: Vec<usize> = members.iter().map(|m| m.content).collect();
        contents.sort_unstable();
        contents.dedup();
        if members.len() < 2 || contents.len() < 2 {
            continue;
        }
        let mut reasons = vec![Reason::SameFolder];
        if !ext.is_empty() {
            reasons.push(Reason::SameExtension);
        }
        reasons.push(Reason::SameBaseName);
        for (suffix, reason) in [
            (Suffix::Copy, Reason::CopyMarker),
            (Suffix::Version, Reason::VersionMarker),
            (Suffix::Revision, Reason::RevisionMarker),
        ] {
            if members.iter().any(|m| m.name == suffix) {
                reasons.push(reason);
            }
        }
        groups.push(VersionGroup {
            number: members[0].row,
            contents: contents.len(),
            reasons,
            rows: members
                .iter()
                .map(|m| VersionMember {
                    row: m.row,
                    name: m.name,
                    content: m.content,
                })
                .collect(),
        });
    }
    groups.sort_by_key(|g| g.number);
    groups
}
