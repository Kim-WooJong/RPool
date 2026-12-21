//! Pre-v3 qualification of the organizer undo (`organize::undo`) over the
//! same synthetic fixture as `collections::tests`: two local crypt replicas
//! and two independent profiles (PC-A, PC-B) in one process, no cloud, no OS
//! mount, no operating profile. Only fixed labels, counts and problem
//! categories are asserted or printed; references, preview IDs, replica
//! objects and receipt contents never appear in a failure message.
//! Run each alone: cargo test --bin rpool collections::qualification::undo -- --ignored --test-threads=1
use super::*;
use crate::collections::organize::undo as label_undo;
use crate::collections::organize::{self, By, Outcome, Problem, Query};
use crate::collections::Member;
use crate::mount::history_bridge::{Revision, VirtualDrive};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const UNDO_LABEL: &str = "검토 Review";
const UNDO_OTHER: &str = "보관 Archive";
const UNDO_FILES: [(&str, &[u8]); 3] = [
    ("Docs/alpha.txt", b"alpha synthetic bytes\n"),
    ("Docs/beta.txt", b"beta synthetic bytes\n"),
    ("Docs/gamma.txt", b"gamma synthetic bytes\n"),
];
/// In scope but outside the extension filter: never a row.
const UNDO_UNMATCHED: (&str, &[u8]) = ("Docs/outside.pdf", b"not matched by the filter\n");
const RECEIPTS: &str = "organize-undo-v1";
const CLAIMS: &str = "organize-claims-v1";

type UndoLabel = (String, String, Option<String>);

fn undo_query() -> Query {
    Query {
        pool: POOL.into(),
        folder: "Docs".into(),
        extension: Some("txt".into()),
        label: Some(UNDO_LABEL.into()),
        ..Query::default()
    }
}

/// PC-A publishes the three matching originals; returns their revisions.
fn undo_seed(drive: &VirtualDrive) -> Vec<String> {
    UNDO_FILES
        .iter()
        .map(|&(path, bytes)| write(drive, path, bytes))
        .collect()
}

fn undo_label(label: &str, revision: &str, path: Option<&str>) -> UndoLabel {
    (label.into(), revision.into(), path.map(Into::into))
}

/// Complete current collection view of the active profile.
fn undo_labels(tool: &str) -> BTreeSet<UndoLabel> {
    let view = crate::collections::load(tool, POOL)
        .unwrap_or_else(|_| panic!("collection view unavailable"));
    assert!(view.pending == 0, "collection view incomplete");
    view.entries
        .iter()
        .map(|e| {
            (
                e.member.collection.clone(),
                e.member.revision.clone(),
                e.path.clone(),
            )
        })
        .collect()
}

fn undo_scope(tool: &str) -> String {
    crate::collections::load(tool, POOL)
        .unwrap_or_else(|_| panic!("collection view unavailable"))
        .scope
}

/// An ordinary direct label from the active profile (not an organizer batch).
fn undo_direct_add(tool: &str, label: &str, path: &str, revision: &str) {
    crate::collections::add(tool, POOL, &undo_scope(tool), label, path, revision)
        .unwrap_or_else(|_| panic!("direct add refused"));
}

fn undo_direct_remove(tool: &str, label: &str, revision: &str) {
    let member = Member {
        collection: label.into(),
        revision: revision.into(),
    };
    crate::collections::remove(tool, POOL, &undo_scope(tool), member)
        .unwrap_or_else(|_| panic!("direct remove refused"));
}

/// Every stored (encrypted) object of both replicas, by path below temp.
fn undo_stored(temp: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for i in 1..=2 {
        let mut stack = vec![temp.join(format!("data{i}"))];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    stack.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    out.insert(path.strip_prefix(temp).unwrap().to_path_buf(), bytes);
                }
            }
        }
    }
    out
}

/// Every object present before is still present, byte for byte.
fn undo_kept(temp: &Path, before: &BTreeMap<PathBuf, Vec<u8>>, what: &str) {
    let now = undo_stored(temp);
    assert!(
        before.iter().all(|(path, bytes)| now.get(path) == Some(bytes)),
        "{what}: a pre-existing replica object changed or disappeared"
    );
}

/// Contents of every regular file below `dir`; empty when it does not exist.
fn undo_files(dir: &Path) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    if !dir.exists() {
        return out;
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            } else {
                out.push(std::fs::read(entry.path()).unwrap());
            }
        }
    }
    out
}

fn undo_has(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// Current published (revision, bytes) of one path through the PC-A drive.
fn undo_bytes(drive: &VirtualDrive, path: &str) -> (String, Vec<u8>) {
    drive.pull().unwrap_or_else(|_| panic!("drive pull failed"));
    let view = drive
        .view()
        .unwrap_or_else(|_| panic!("drive view unavailable"));
    let revision = view
        .get(path)
        .unwrap_or_else(|| panic!("seeded file missing from the drive"));
    assert!(
        matches!(revision, Revision::Cloud { .. }),
        "seeded file is not published"
    );
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < revision.size() {
        let chunk = drive
            .read(revision, bytes.len() as u64, 1 << 20)
            .unwrap_or_else(|_| panic!("drive read failed"));
        assert!(!chunk.is_empty(), "short drive read");
        bytes.extend(chunk);
    }
    (revision.id().to_owned(), bytes)
}

fn undo_confirmed(outcome: &Outcome, expected: &[usize], what: &str) {
    assert!(
        outcome.confirmed.as_slice() == expected
            && outcome.uncertain.is_none()
            && outcome.remaining.is_empty()
            && !outcome.moved,
        "{what}: unexpected outcome"
    );
}

fn undo_refused<T>(result: Result<T, Problem>, what: &str) -> Problem {
    match result {
        Ok(_) => panic!("{what}: unexpectedly accepted"),
        Err(problem) => problem,
    }
}

fn undo_numbers(shown: &label_undo::Preview) -> Vec<usize> {
    shown.rows.iter().map(|row| row.number).collect()
}

/// Every offered row names exactly the apply-time label, revision and path.
fn undo_rows_bound(shown: &label_undo::Preview, revisions: &[String], what: &str) {
    for row in &shown.rows {
        let n = row.number;
        assert!(
            (1..=UNDO_FILES.len()).contains(&n)
                && row.label.as_deref() == Some(UNDO_LABEL)
                && row.destination.is_none()
                && row.revision == revisions[n - 1]
                && row.path == UNDO_FILES[n - 1].0,
            "{what}: preview row is not the exact applied row"
        );
    }
}

/// Partial selection on apply and on undo, one-use previews, and no route to a
/// different pool, profile or reference. Undo appends removes only: every
/// original and every earlier replica object stays byte-identical.
#[test]
#[ignore = "requires private synthetic rclone fixtures; run alone"]
fn undo_reverts_only_the_selected_subset_once_and_keeps_sources() {
    let dir = root();
    let temp = dir.path();
    let tool = rclone();
    let (a, b) = setup(temp, &tool);
    a.activate();
    let drive = open(&tool, &temp.join("pc-a/workspace"), "PC-A");
    let revs = undo_seed(&drive);
    write(&drive, UNDO_UNMATCHED.0, UNDO_UNMATCHED.1);
    let q = undo_query();
    let reviewed = organize::plan(&tool, &q).unwrap();
    assert_eq!(
        (reviewed.rows.len(), reviewed.already, reviewed.more),
        (3, 0, 0)
    );
    for (row, rev) in reviewed.rows.iter().zip(&revs) {
        assert!(
            row.revision == *rev && row.label.as_deref() == Some(UNDO_LABEL),
            "plan row binding"
        );
    }
    assert!(undo_labels(&tool).is_empty(), "labels before apply");
    let before = undo_stored(temp);

    // Unordered explicit subset {3, 1}; row 2 is never sent.
    let (outcome, reference) = label_undo::apply(&tool, &q, &reviewed.id, &[3, 1]).unwrap();
    undo_confirmed(&outcome, &[1, 3], "apply");
    let reference = reference.expect("verified adds must return an undo reference");
    assert_eq!(
        undo_refused(label_undo::apply(&tool, &q, &reviewed.id, &[2]), "apply replay"),
        Problem::Stale
    );
    undo_kept(temp, &before, "apply");
    assert_eq!(undo_stored(temp).len(), before.len() + 4, "two adds on two replicas");
    let labeled = BTreeSet::from([
        undo_label(UNDO_LABEL, &revs[0], Some(UNDO_FILES[0].0)),
        undo_label(UNDO_LABEL, &revs[2], Some(UNDO_FILES[2].0)),
    ]);
    assert!(undo_labels(&tool) == labeled, "apply labels");

    // The receipt keeps digests only: head + add/own for rows 1 and 3.
    let a_config = temp.join("pc-a/config");
    let receipt = undo_files(&a_config.join(RECEIPTS));
    assert_eq!(receipt.len(), 5, "receipt entries after apply");
    for bytes in &receipt {
        let forbidden: [&[u8]; 5] = [
            UNDO_LABEL.as_bytes(),
            POOL.as_bytes(),
            b"Docs",
            reference.as_bytes(),
            reviewed.id.as_bytes(),
        ];
        assert!(
            forbidden.iter().all(|f| !undo_has(bytes, f))
                && UNDO_FILES.iter().all(|(_, body)| !undo_has(bytes, body)),
            "receipt holds plaintext"
        );
    }

    // Wrong pool, forged or malformed reference: same fixed category, no read of another receipt.
    let forged = format!("undo1_{}", "0".repeat(64));
    for (pool, candidate, what) in [
        ("other-pool", reference.as_str(), "wrong pool"),
        (POOL, forged.as_str(), "forged reference"),
        (POOL, "not-a-reference", "malformed reference"),
    ] {
        assert_eq!(
            undo_refused(label_undo::preview(&tool, pool, candidate), what),
            Problem::Stale,
            "{what}"
        );
    }

    // PC-B sees the shared labels but cannot open PC-A's receipt.
    b.activate();
    assert!(undo_labels(&tool) == labeled, "PC-B labels after apply");
    assert_eq!(
        undo_refused(label_undo::preview(&tool, POOL, &reference), "PC-B preview"),
        Problem::Stale
    );
    a.activate();

    let shown = label_undo::preview(&tool, POOL, &reference).unwrap();
    assert_eq!(undo_numbers(&shown), [1, 3]);
    undo_rows_bound(&shown, &revs, "first preview");
    let unchanged = undo_stored(temp);
    b.activate();
    assert_eq!(
        undo_refused(
            label_undo::revert(&tool, POOL, &reference, &shown.id, &[1]),
            "PC-B revert"
        ),
        Problem::Stale
    );
    a.activate();
    assert_eq!(
        undo_refused(
            label_undo::revert(&tool, "other-pool", &reference, &shown.id, &[1]),
            "wrong pool revert"
        ),
        Problem::Stale
    );
    for (selected, what) in [
        (&[][..], "empty selection"),
        (&[0][..], "zero row"),
        (&[2][..], "row never applied"),
        (&[3, 3][..], "duplicate row"),
    ] {
        assert_eq!(
            undo_refused(
                label_undo::revert(&tool, POOL, &reference, &shown.id, selected),
                what
            ),
            Problem::Selection,
            "{what}"
        );
    }
    assert!(undo_stored(temp) == unchanged, "refused reverts wrote to a replica");
    assert_eq!(undo_files(&a_config.join(CLAIMS)).len(), 1, "only the apply claim");

    // Partial undo of row 3 only; the consumed preview cannot be replayed.
    let outcome = label_undo::revert(&tool, POOL, &reference, &shown.id, &[3]).unwrap();
    undo_confirmed(&outcome, &[3], "partial revert");
    let first_only = BTreeSet::from([undo_label(UNDO_LABEL, &revs[0], Some(UNDO_FILES[0].0))]);
    assert!(undo_labels(&tool) == first_only, "partial revert labels");
    for selected in [[1], [3]] {
        assert_eq!(
            undo_refused(
                label_undo::revert(&tool, POOL, &reference, &shown.id, &selected),
                "preview replay"
            ),
            Problem::Stale
        );
    }

    let fresh = label_undo::preview(&tool, POOL, &reference).unwrap();
    assert_eq!(undo_numbers(&fresh), [1]);
    undo_rows_bound(&fresh, &revs, "second preview");
    assert_eq!(
        undo_refused(
            label_undo::revert(&tool, POOL, &reference, &fresh.id, &[3]),
            "already reverted row"
        ),
        Problem::Selection
    );
    let outcome = label_undo::revert(&tool, POOL, &reference, &fresh.id, &[1]).unwrap();
    undo_confirmed(&outcome, &[1], "second revert");
    assert_eq!(
        undo_refused(label_undo::preview(&tool, POOL, &reference), "spent receipt"),
        Problem::Consumed
    );
    assert_eq!(
        undo_refused(
            label_undo::revert(&tool, POOL, &reference, &fresh.id, &[1]),
            "spent receipt revert"
        ),
        Problem::Consumed
    );
    assert!(undo_labels(&tool).is_empty(), "labels after full undo");

    // Appended removes only; head + 4 markers per applied row; three claims.
    undo_kept(temp, &before, "undo");
    assert_eq!(
        undo_stored(temp).len(),
        before.len() + 8,
        "two adds and two removes on two replicas"
    );
    assert_eq!(undo_files(&a_config.join(RECEIPTS)).len(), 9, "receipt entries after undo");
    assert_eq!(undo_files(&a_config.join(CLAIMS)).len(), 3, "apply + two revert claims");
    for (&(path, body), rev) in UNDO_FILES.iter().zip(&revs) {
        let (id, bytes) = undo_bytes(&drive, path);
        assert!(id == *rev && bytes == body, "original changed by undo");
    }
    assert!(
        undo_bytes(&drive, UNDO_UNMATCHED.0).1 == UNDO_UNMATCHED.1,
        "unmatched file changed"
    );
    let files = drive
        .view()
        .unwrap_or_else(|_| panic!("drive view unavailable"))
        .len();
    assert_eq!(files, 4, "drive file count");
    // Undo never deletes originals: the same three rows can be reviewed again.
    let again = organize::plan(&tool, &q).unwrap();
    assert_eq!((again.rows.len(), again.already), (3, 0));
    b.activate();
    assert!(undo_labels(&tool).is_empty(), "PC-B labels after undo");
    a.activate();
    drop(drive);
}

/// Realistic two-PC use: PC-B removes, re-adds and labels the same originals
/// with its own batch while PC-A undoes its batch. Neither profile retracts a
/// membership that the other made visible, and a preview raced by the other PC
/// is refused before any claim or write.
#[test]
#[ignore = "requires private synthetic rclone fixtures; run alone"]
fn undo_across_two_pcs_never_retracts_the_other_pcs_labels() {
    let dir = root();
    let temp = dir.path();
    let tool = rclone();
    let (a, b) = setup(temp, &tool);
    a.activate();
    let drive = open(&tool, &temp.join("pc-a/workspace"), "PC-A");
    let revs = undo_seed(&drive);
    let q = undo_query();
    let reviewed = organize::plan(&tool, &q).unwrap();
    assert_eq!(reviewed.rows.len(), 3);
    let (outcome, reference_a) = label_undo::apply(&tool, &q, &reviewed.id, &[1, 2, 3]).unwrap();
    undo_confirmed(&outcome, &[1, 2, 3], "PC-A apply");
    let reference_a = reference_a.expect("PC-A undo reference");
    let before = undo_stored(temp);
    let all = BTreeSet::from_iter(
        UNDO_FILES
            .iter()
            .zip(&revs)
            .map(|(&(path, _), rev)| undo_label(UNDO_LABEL, rev, Some(path))),
    );

    // PC-B: re-adds row 1 itself and removes row 2.
    b.activate();
    assert!(undo_labels(&tool) == all, "PC-B sees PC-A's batch");
    undo_direct_remove(&tool, UNDO_LABEL, &revs[0]);
    undo_direct_add(&tool, UNDO_LABEL, UNDO_FILES[0].0, &revs[0]);
    undo_direct_remove(&tool, UNDO_LABEL, &revs[1]);

    // PC-A: only row 3 is still solely its own add.
    a.activate();
    let shown = label_undo::preview(&tool, POOL, &reference_a).unwrap();
    assert_eq!(undo_numbers(&shown), [3]);
    undo_rows_bound(&shown, &revs, "PC-A preview");
    for (selected, what) in [([1], "re-added by PC-B"), ([2], "removed by PC-B")] {
        assert_eq!(
            undo_refused(
                label_undo::revert(&tool, POOL, &reference_a, &shown.id, &selected),
                what
            ),
            Problem::Selection,
            "{what}"
        );
    }
    let outcome = label_undo::revert(&tool, POOL, &reference_a, &shown.id, &[3]).unwrap();
    undo_confirmed(&outcome, &[3], "PC-A revert");
    let row1_only = BTreeSet::from([undo_label(UNDO_LABEL, &revs[0], Some(UNDO_FILES[0].0))]);
    assert!(undo_labels(&tool) == row1_only, "PC-B's re-add survives PC-A's undo");

    // PC-B re-adds row 3 after the undo and applies its own batch for row 2.
    b.activate();
    assert!(undo_labels(&tool) == row1_only, "PC-B view after PC-A undo");
    assert_eq!(
        undo_refused(label_undo::preview(&tool, POOL, &reference_a), "PC-A receipt on PC-B"),
        Problem::Stale
    );
    undo_direct_add(&tool, UNDO_LABEL, UNDO_FILES[2].0, &revs[2]);
    let review_b = organize::plan(&tool, &q).unwrap();
    assert_eq!((review_b.rows.len(), review_b.already), (1, 2));
    assert!(review_b.rows[0].revision == revs[1], "PC-B plan row");
    let (outcome, reference_b) = label_undo::apply(&tool, &q, &review_b.id, &[1]).unwrap();
    undo_confirmed(&outcome, &[1], "PC-B apply");
    let reference_b = reference_b.expect("PC-B undo reference");
    let shown_b = label_undo::preview(&tool, POOL, &reference_b).unwrap();
    assert_eq!(undo_numbers(&shown_b), [1]);
    assert!(
        shown_b.rows[0].revision == revs[1]
            && shown_b.rows[0].path == UNDO_FILES[1].0
            && shown_b.rows[0].label.as_deref() == Some(UNDO_LABEL),
        "PC-B preview row"
    );
    assert!(undo_labels(&tool) == all, "all three visible again");

    // PC-A races PC-B's open preview: removes and re-adds row 2 directly.
    a.activate();
    assert_eq!(
        undo_refused(label_undo::preview(&tool, POOL, &reference_b), "PC-B receipt on PC-A"),
        Problem::Stale
    );
    undo_direct_remove(&tool, UNDO_LABEL, &revs[1]);
    undo_direct_add(&tool, UNDO_LABEL, UNDO_FILES[1].0, &revs[1]);
    // Nothing in PC-A's receipt is solely PC-A's any more; its later direct add is not offered.
    assert_eq!(
        undo_refused(label_undo::preview(&tool, POOL, &reference_a), "PC-A receipt drained"),
        Problem::Stale
    );

    b.activate();
    let raced = undo_stored(temp);
    assert_eq!(
        undo_refused(
            label_undo::revert(&tool, POOL, &reference_b, &shown_b.id, &[1]),
            "raced preview"
        ),
        Problem::Stale
    );
    assert!(undo_stored(temp) == raced, "raced revert wrote to a replica");
    assert_eq!(
        undo_refused(label_undo::preview(&tool, POOL, &reference_b), "PC-B re-preview"),
        Problem::Stale
    );
    let b_config = temp.join("pc-b/config");
    assert_eq!(undo_files(&b_config.join(RECEIPTS)).len(), 3, "PC-B receipt has no revert marker");
    assert_eq!(undo_files(&b_config.join(CLAIMS)).len(), 1, "PC-B raced revert not claimed");
    assert!(undo_labels(&tool) == all, "PC-B final labels");

    a.activate();
    assert!(undo_labels(&tool) == all, "PC-A final labels");
    let a_config = temp.join("pc-a/config");
    assert_eq!(undo_files(&a_config.join(RECEIPTS)).len(), 9, "PC-A receipt entries");
    assert_eq!(undo_files(&a_config.join(CLAIMS)).len(), 2, "PC-A apply + revert claims");
    undo_kept(temp, &before, "two-PC undo");
    // B: rm r1, add r1, rm r2, add r3, batch add r2; A: revert r3, rm r2, add r2.
    assert_eq!(undo_stored(temp).len(), before.len() + 16, "eight records on two replicas");
    for (&(path, body), rev) in UNDO_FILES.iter().zip(&revs) {
        let (id, bytes) = undo_bytes(&drive, path);
        assert!(id == *rev && bytes == body, "original changed across PCs");
    }
    drop(drive);
}

/// Stale reviews never create a receipt or claim, restricted modes never reach
/// the cloud, and a row whose original was rewritten (before or after the
/// preview) is never retracted or retargeted to the new revision.
#[test]
#[ignore = "requires private synthetic rclone fixtures; run alone"]
fn undo_refuses_stale_plans_and_rows_whose_original_changed() {
    let dir = root();
    let temp = dir.path();
    let tool = rclone();
    let (a, b) = setup(temp, &tool);
    a.activate();
    let drive = open(&tool, &temp.join("pc-a/workspace"), "PC-A");
    let revs = undo_seed(&drive);
    let q = undo_query();
    let stale = organize::plan(&tool, &q).unwrap();
    assert_eq!(stale.rows.len(), 3);
    let start = undo_stored(temp);
    let moving = Query {
        label: None,
        move_to: Some("Archive".into()),
        ..q.clone()
    };
    let content = Query {
        label: None,
        extension: None,
        by: By::Content,
        ..q.clone()
    };
    for (query, what) in [(&moving, "move query"), (&content, "content query")] {
        assert_eq!(
            undo_refused(label_undo::apply(&tool, query, &stale.id, &[1]), what),
            Problem::Input,
            "{what}"
        );
    }
    for (selected, what) in [(&[][..], "empty"), (&[4][..], "out of range"), (&[1, 1][..], "duplicate")] {
        assert_eq!(
            undo_refused(label_undo::apply(&tool, &q, &stale.id, selected), what),
            Problem::Selection,
            "{what}"
        );
    }

    // PC-B changes the shared state after the review: the plan is stale.
    b.activate();
    undo_direct_add(&tool, UNDO_OTHER, UNDO_FILES[0].0, &revs[0]);
    a.activate();
    let before = undo_stored(temp);
    assert_eq!(
        undo_refused(label_undo::apply(&tool, &q, &stale.id, &[1, 2]), "stale plan"),
        Problem::Stale
    );
    assert!(undo_stored(temp) == before, "stale apply wrote to a replica");
    let a_config = temp.join("pc-a/config");
    assert_eq!(undo_files(&a_config.join(RECEIPTS)).len(), 0, "stale apply left a receipt");
    assert_eq!(undo_files(&a_config.join(CLAIMS)).len(), 0, "stale apply claimed");
    undo_kept(temp, &start, "refused applies");

    let reviewed = organize::plan(&tool, &q).unwrap();
    assert_eq!((reviewed.rows.len(), reviewed.already), (3, 0));
    let (outcome, reference) = label_undo::apply(&tool, &q, &reviewed.id, &[1, 2, 3]).unwrap();
    undo_confirmed(&outcome, &[1, 2, 3], "apply");
    let reference = reference.expect("undo reference");

    // Row 2's original is rewritten before the preview.
    let beta = b"beta rewritten bytes\n";
    let beta_new = write(&drive, UNDO_FILES[1].0, beta);
    assert!(beta_new != revs[1], "rewrite must create a new revision");
    let shown = label_undo::preview(&tool, POOL, &reference).unwrap();
    assert_eq!(undo_numbers(&shown), [1, 3]);
    undo_rows_bound(&shown, &revs, "preview after rewrite");
    assert_eq!(
        undo_refused(
            label_undo::revert(&tool, POOL, &reference, &shown.id, &[2]),
            "rewritten row"
        ),
        Problem::Selection
    );

    // Row 3's original is rewritten after the preview: the preview is stale.
    let gamma = b"gamma rewritten bytes\n";
    let gamma_new = write(&drive, UNDO_FILES[2].0, gamma);
    let raced = undo_stored(temp);
    assert_eq!(
        undo_refused(
            label_undo::revert(&tool, POOL, &reference, &shown.id, &[3]),
            "rewritten after preview"
        ),
        Problem::Stale
    );
    assert!(undo_stored(temp) == raced, "stale revert wrote to a replica");

    let fresh = label_undo::preview(&tool, POOL, &reference).unwrap();
    assert_eq!(undo_numbers(&fresh), [1]);
    let outcome = label_undo::revert(&tool, POOL, &reference, &fresh.id, &[1]).unwrap();
    undo_confirmed(&outcome, &[1], "revert");
    assert_eq!(
        undo_refused(label_undo::preview(&tool, POOL, &reference), "after revert"),
        Problem::Stale
    );

    // Only the exact (label, revision) of row 1 was retracted; PC-B's other
    // label on the same original and the detached old-revision labels remain,
    // and nothing was retargeted to a rewritten revision.
    let expected = BTreeSet::from([
        undo_label(UNDO_OTHER, &revs[0], Some(UNDO_FILES[0].0)),
        undo_label(UNDO_LABEL, &revs[1], None),
        undo_label(UNDO_LABEL, &revs[2], None),
    ]);
    assert!(undo_labels(&tool) == expected, "PC-A labels after undo");
    b.activate();
    assert!(undo_labels(&tool) == expected, "PC-B labels after undo");
    assert_eq!(
        undo_refused(label_undo::preview(&tool, POOL, &reference), "PC-B"),
        Problem::Stale
    );
    a.activate();
    // Drive rewrites may update drive metadata; the baseline is taken after them.
    undo_kept(temp, &raced, "undo after rewrites");
    assert_eq!(undo_stored(temp).len(), raced.len() + 2, "one remove on two replicas");
    assert_eq!(undo_files(&a_config.join(RECEIPTS)).len(), 9, "head + 6 apply + 2 revert markers");
    let current = [
        (UNDO_FILES[0].0, revs[0].clone(), UNDO_FILES[0].1),
        (UNDO_FILES[1].0, beta_new, &beta[..]),
        (UNDO_FILES[2].0, gamma_new, &gamma[..]),
    ];
    for (path, rev, body) in current {
        let (id, bytes) = undo_bytes(&drive, path);
        assert!(id == rev && bytes == body, "current source bytes");
    }
    drop(drive);
}
