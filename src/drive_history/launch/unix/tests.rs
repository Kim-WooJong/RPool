//! Offline tests of the Linux/macOS snapshot gate. The test dispatcher only
//! records a path; the real system opener is compiled out.
//!
//! Calls are recorded in one process-wide list because the hand-off may
//! run on any thread; tests only look at entries below their own directory.
use crate::drive_history::launch::{launch_tracked, Kind};
use anyhow::Result;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static CALLS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The fake opener: records the absolute path that would have been opened.
pub(super) fn record(path: &Path) -> Result<()> {
    CALLS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(path.to_path_buf());
    Ok(())
}

struct Snapshot {
    _dir: tempfile::TempDir,
    approved: (u64, u64),
    root: PathBuf,
    name: String,
    hash: String,
    size: u64,
}

impl Snapshot {
    fn new(name: &str, bytes: &[u8]) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("rpool-launch-test-")
            .tempdir()
            .unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(root.join(name), bytes).unwrap();
        let file = std::fs::File::open(root.join(name)).unwrap();
        Self {
            _dir: dir,
            approved: crate::drive_history::export_local::identity(&file).unwrap(),
            root,
            name: name.into(),
            hash: blake3::hash(bytes).to_hex().to_string(),
            size: bytes.len() as u64,
        }
    }

    fn file(&self) -> PathBuf {
        self.root.join(&self.name)
    }

    /// The approved request, as the GUI hands it over.
    fn open(&self, kind: Kind) -> Result<()> {
        self.open_with(&self.hash, self.size, kind)
    }

    fn open_with(&self, hash: &str, size: u64, kind: Kind) -> Result<()> {
        let mut dispatched = false;
        let result = launch_tracked(
            &self.root,
            &self.name,
            hash,
            size,
            kind,
            self.approved,
            &mut dispatched,
        );
        // The fake opener always succeeds; any error here must be preflight.
        assert_eq!(dispatched, result.is_ok(), "{}", self.name);
        result
    }

    fn dispatched(&self) -> Vec<PathBuf> {
        CALLS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|path| path.starts_with(&self.root))
            .cloned()
            .collect()
    }

    fn assert_refused(&self, result: Result<()>, why: &str) {
        let error = result.expect_err("the snapshot must be refused");
        let text = format!("{error:#}");
        assert!(text.contains(why), "unexpected error: {text}");
        assert!(self.dispatched().is_empty(), "nothing may be dispatched");
    }
}

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01";
const SCRIPT: &[u8] = b"#!/bin/sh\n";

#[test]
fn valid_documents_reach_the_opener_once_unless_linux_root() {
    for (name, bytes) in [
        ("report.pdf", PDF),
        ("image.png", PNG),
        ("notes.txt", &b"plain text\n"[..]),
    ] {
        let snapshot = Snapshot::new(name, bytes);
        let result = snapshot.open(Kind::Document);
        #[cfg(target_os = "linux")]
        // SAFETY: geteuid takes no arguments and retains nothing.
        if unsafe { libc::geteuid() } == 0 {
            snapshot.assert_refused(result, "do not open snapshots as root");
            continue;
        }
        result.unwrap();
        assert_eq!(snapshot.dispatched(), vec![snapshot.file()], "{name}");
        // The private copy was sealed read-only before dispatch.
        let mode = std::fs::metadata(snapshot.file())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o400, "{name}");
    }
}

#[test]
fn a_wrong_hash_or_size_is_never_dispatched() {
    let snapshot = Snapshot::new("report.pdf", PDF);
    let other = blake3::hash(b"something else").to_hex().to_string();
    snapshot.assert_refused(
        snapshot.open_with(&other, snapshot.size, Kind::Document),
        "does not match its verified hash",
    );
    for size in [snapshot.size - 1, snapshot.size + 1] {
        snapshot.assert_refused(
            snapshot.open_with(&snapshot.hash, size, Kind::Document),
            "exact single regular file",
        );
    }
    snapshot.assert_refused(
        snapshot.open_with("not-a-hash", snapshot.size, Kind::Document),
        "invalid snapshot hash",
    );
    snapshot.assert_refused(
        snapshot.open_with(&snapshot.hash, 0, Kind::Document),
        "empty or too large",
    );
}

#[test]
fn same_bytes_at_a_new_identity_are_rejected_before_attribute_changes() {
    let snapshot = Snapshot::new("report.pdf", PDF);
    std::fs::rename(snapshot.file(), snapshot.root.join("approved.pdf")).unwrap();
    std::fs::write(snapshot.file(), PDF).unwrap();
    let mode = std::fs::metadata(snapshot.file())
        .unwrap()
        .permissions()
        .mode();
    snapshot.assert_refused(snapshot.open(Kind::Document), "approved file was replaced");
    assert_eq!(
        std::fs::metadata(snapshot.file())
            .unwrap()
            .permissions()
            .mode(),
        mode
    );
}

#[test]
fn content_changed_after_approval_is_never_dispatched() {
    let snapshot = Snapshot::new("report.pdf", PDF);
    // Same length, other bytes: the approved size still matches.
    let mut changed = PDF.to_vec();
    *changed.last_mut().unwrap() = b'X';
    std::fs::write(snapshot.file(), &changed).unwrap();
    snapshot.assert_refused(snapshot.open(Kind::Document), "verified hash");

    // Grown and truncated copies fail the size check.
    let mut grown = PDF.to_vec();
    grown.extend_from_slice(b"more");
    std::fs::write(snapshot.file(), grown).unwrap();
    snapshot.assert_refused(snapshot.open(Kind::Document), "exact single regular file");
    std::fs::write(snapshot.file(), &PDF[..PDF.len() - 1]).unwrap();
    snapshot.assert_refused(snapshot.open(Kind::Document), "exact single regular file");
}

#[test]
fn an_approved_hash_cannot_enable_an_unsupported_name() {
    for name in [
        "tool",
        "run.exe",
        "run.elf",
        "run.bin",
        "run.AppImage",
        "run.out",
        "run.sh",
        "run.command",
    ] {
        let snapshot = Snapshot::new(name, PDF);
        snapshot.assert_refused(snapshot.open(Kind::Document), "file type cannot be opened");
    }
}

#[test]
fn a_document_that_is_really_something_else_is_never_dispatched() {
    // The hash is right (the attacker controls both), the type is wrong.
    for (name, bytes) in [
        ("fake.txt", SCRIPT),
        ("fake.pdf", b"MZ\x90\0 not a pdf"),
        ("fake.mp4", b"\x7fELFftypisom"),
        ("fake.txt", b"\xCF\xFA\xED\xFE"),
        ("fake.md", b"\xEF\xBB\xBF#!/bin/sh\n"),
        ("fake.txt", b"binary\0inside"),
        ("fake.docx", b"PK\x03\x04 truncated"),
    ] {
        let snapshot = Snapshot::new(name, bytes);
        snapshot.assert_refused(
            snapshot.open(Kind::Document),
            "does not match its extension",
        );
    }
}

#[test]
fn links_and_extra_names_are_not_the_approved_file() {
    // A symlink with the approved name (O_NOFOLLOW).
    let snapshot = Snapshot::new("real.pdf", PDF);
    symlink(snapshot.file(), snapshot.root.join("doc.pdf")).unwrap();
    snapshot.assert_refused(
        launch_tracked(
            &snapshot.root,
            "doc.pdf",
            &snapshot.hash,
            snapshot.size,
            Kind::Document,
            snapshot.approved,
            &mut false,
        ),
        "not a link",
    );
    // A second hard link to the same inode (nlink != 1).
    std::fs::hard_link(snapshot.file(), snapshot.root.join("twin.pdf")).unwrap();
    snapshot.assert_refused(snapshot.open(Kind::Document), "exact single regular file");
}

#[test]
fn a_folder_that_other_users_can_enter_is_refused() {
    let snapshot = Snapshot::new("report.pdf", PDF);
    std::fs::set_permissions(&snapshot.root, std::fs::Permissions::from_mode(0o755)).unwrap();
    let result = snapshot.open(Kind::Document);
    std::fs::set_permissions(&snapshot.root, std::fs::Permissions::from_mode(0o700)).unwrap();
    snapshot.assert_refused(result, "not private");
}
