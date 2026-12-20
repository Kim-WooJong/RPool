//! Synthetic files only: no restic, repository lock, network or real credentials.
use super::*;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const POOL: &str = "Lab-01";
const CONFIG: &[u8] = b"synthetic encrypted restic config";

struct Fixture {
    _base: tempfile::TempDir,
    root: PathBuf,
    evidence: PathBuf,
    key: PathBuf,
    repo: PathBuf,
    password: PathBuf,
    executable: PathBuf,
}

fn dir(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn put(path: &Path, bytes: &[u8], mode: u32) {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .unwrap();
    file.write_all(bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Overwrite in place, keeping the receipt read-only afterwards.
fn rewrite(path: &Path, bytes: &[u8]) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o400)).unwrap();
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn key_bytes(seed: u8) -> Vec<u8> {
    (0u8..32)
        .map(|i| i.wrapping_mul(37).wrapping_add(seed) ^ 0x80)
        .collect()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn snapshot(c: char) -> String {
    c.to_string().repeat(64)
}

fn archive() -> String {
    format!(
        "bki-v1-r3-{}-0000000000000001-{}",
        "1".repeat(32),
        "2".repeat(32)
    )
}

fn rehearsed(c: char, at: u64) -> Entry {
    Entry {
        snapshot: snapshot(c),
        at,
        kind: Kind::Rehearsed,
    }
}

fn remote(c: char, at: u64) -> Entry {
    Entry {
        snapshot: snapshot(c),
        at,
        kind: Kind::Remote { archive: archive() },
    }
}

fn fixture() -> Fixture {
    let base =
        tempfile::tempdir_in(crate::drive_history::export_local::user_temp_dir().unwrap())
            .unwrap();
    // The private temp directory may be reached through a system link.
    let root = base.path().canonicalize().unwrap();
    for name in ["evidence", "keys", "repo", "secrets", "bin"] {
        dir(&root.join(name));
    }
    put(&root.join("keys/evidence.key"), &key_bytes(3), 0o600);
    put(&root.join("repo/config"), CONFIG, 0o400);
    put(&root.join("secrets/password"), b"not-a-real-password\n", 0o600);
    put(&root.join("bin/restic"), b"\x7fELF-synthetic", 0o700);
    Fixture {
        evidence: root.join("evidence"),
        key: root.join("keys/evidence.key"),
        repo: root.join("repo"),
        password: root.join("secrets/password"),
        executable: root.join("bin/restic"),
        root,
        _base: base,
    }
}

impl Fixture {
    fn open(&self) -> Result<Book, Problem> {
        self.with(&self.evidence, &self.key, &self.repo, POOL)
    }

    fn with(&self, evidence: &Path, key: &Path, repo: &Path, pool: &str) -> Result<Book, Problem> {
        Book::open(evidence, key, repo, &self.password, &self.executable, pool)
    }

    fn receipts(&self) -> Vec<PathBuf> {
        let mut all: Vec<_> = fs::read_dir(&self.evidence)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        all.sort();
        all
    }

    /// The receipt holding chain position `seq`.
    fn position(&self, seq: u32) -> PathBuf {
        self.receipts()
            .into_iter()
            .find(|p| {
                fs::read_to_string(p)
                    .unwrap()
                    .contains(&format!("\"seq\":{seq},"))
            })
            .unwrap()
    }
}

#[test]
fn round_trip_without_side_effects_or_clear_identifiers() {
    let f = fixture();
    let book = f.open().unwrap();
    let t = now();
    assert_eq!(book.read(t).unwrap(), Vec::<Entry>::new());
    assert!(f.receipts().is_empty(), "open/read must not create files");
    let first = rehearsed('a', t - 100);
    let second = remote('b', t - 50);
    book.append(&first).unwrap();
    book.append(&second).unwrap();
    assert_eq!(book.read(t).unwrap(), vec![first.clone(), second.clone()]);
    assert_eq!(
        f.open().unwrap().read(t).unwrap(),
        vec![first.clone(), second]
    );
    let receipts = f.receipts();
    assert_eq!(receipts.len(), 2);
    let root = f.root.to_str().unwrap();
    for path in &receipts {
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("ev1-") && name.len() == 68);
        assert!(!name.contains(&snapshot('a')[..16]) && !name.contains(&snapshot('b')[..16]));
        let meta = fs::symlink_metadata(path).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o400);
        assert_eq!(meta.nlink(), 1);
        let text = fs::read_to_string(path).unwrap();
        assert!(!text.contains(POOL) && !text.contains(root) && !text.contains("synthetic"));
        assert!(!text.contains(&blake3::hash(CONFIG).to_hex().to_string()));
    }
    // An identical drill is a duplicate, not a second proof.
    assert_eq!(book.append(&first), Err(Problem::Changed));
    assert_eq!(f.receipts().len(), 2);
    let debug = format!("{book:?}");
    assert!(!debug.contains(POOL) && !debug.contains(root));
}

#[test]
fn byte_identical_repository_copy_shares_the_book_but_another_does_not() {
    let f = fixture();
    let t = now();
    let entry = rehearsed('a', t - 10);
    f.open().unwrap().append(&entry).unwrap();
    let copy = f.root.join("recovered");
    dir(&copy);
    put(&copy.join("config"), CONFIG, 0o400);
    let shared = f.with(&f.evidence, &f.key, &copy, POOL).unwrap();
    assert_eq!(shared.read(t).unwrap(), vec![entry]);
    let other = f.root.join("other");
    dir(&other);
    put(&other.join("config"), b"another repository config", 0o400);
    let foreign = f.with(&f.evidence, &f.key, &other, POOL).unwrap();
    assert_eq!(foreign.read(t), Err(Problem::Changed));
    assert_eq!(foreign.append(&rehearsed('c', t - 1)), Err(Problem::Changed));
    assert_eq!(f.receipts().len(), 1);
}

#[test]
fn another_key_or_pool_reads_as_foreign_not_clean() {
    let f = fixture();
    let t = now();
    f.open().unwrap().append(&rehearsed('a', t - 10)).unwrap();
    let other = f.root.join("keys/other.key");
    put(&other, &key_bytes(9), 0o600);
    let wrong_key = f.with(&f.evidence, &other, &f.repo, POOL).unwrap();
    assert_eq!(wrong_key.read(t), Err(Problem::Changed));
    let wrong_pool = f.with(&f.evidence, &f.key, &f.repo, "Lab-02").unwrap();
    assert_eq!(wrong_pool.read(t), Err(Problem::Changed));
    assert_eq!(wrong_pool.append(&rehearsed('b', t - 1)), Err(Problem::Changed));
}

#[test]
fn repository_config_change_after_open_is_rejected() {
    let f = fixture();
    let t = now();
    let book = f.open().unwrap();
    book.append(&rehearsed('a', t - 10)).unwrap();
    rewrite(&f.repo.join("config"), b"rewritten repository config");
    assert_eq!(book.read(t), Err(Problem::Changed));
    assert_eq!(book.append(&rehearsed('b', t - 1)), Err(Problem::Changed));
}

#[test]
fn every_byte_change_truncation_rename_and_gap_fail_closed() {
    let f = fixture();
    let t = now();
    let book = f.open().unwrap();
    book.append(&rehearsed('a', t - 20)).unwrap();
    book.append(&remote('b', t - 10)).unwrap();
    let first = f.position(1);
    let original = fs::read(&first).unwrap();
    for i in 0..original.len() {
        let mut bytes = original.clone();
        bytes[i] ^= 1;
        rewrite(&first, &bytes);
        assert!(book.read(t).is_err(), "byte {i}");
    }
    rewrite(&first, &original[..original.len() - 1]);
    assert!(book.read(t).is_err());
    rewrite(&first, &original);
    assert_eq!(book.read(t).unwrap().len(), 2);
    // A verbatim copy under another well-formed name is not this receipt.
    let renamed = f.evidence.join(format!("ev1-{}", "f".repeat(64)));
    fs::rename(&first, &renamed).unwrap();
    assert_eq!(book.read(t), Err(Problem::Output));
    fs::rename(&renamed, &first).unwrap();
    assert_eq!(book.read(t).unwrap().len(), 2);
    // A missing earlier receipt breaks the chain.
    fs::remove_file(&first).unwrap();
    assert_eq!(book.read(t), Err(Problem::Output));
    assert_eq!(book.append(&rehearsed('c', t - 1)), Err(Problem::Output));
}

#[test]
fn newest_receipt_removal_is_a_documented_local_limit() {
    let f = fixture();
    let t = now();
    let book = f.open().unwrap();
    let first = rehearsed('a', t - 20);
    book.append(&first).unwrap();
    book.append(&rehearsed('b', t - 10)).unwrap();
    fs::remove_file(f.position(2)).unwrap();
    // Only fewer drills remain; retention must still demand at least one.
    assert_eq!(book.read(t).unwrap(), vec![first]);
}

#[test]
fn unsafe_modes_links_and_foreign_entries_are_rejected() {
    let f = fixture();
    let t = now();
    let book = f.open().unwrap();
    book.append(&rehearsed('a', t - 10)).unwrap();
    let receipt = f.position(1);
    for mode in [0o600, 0o440, 0o404] {
        chmod(&receipt, mode);
        assert_eq!(book.read(t), Err(Problem::Path), "mode {mode:o}");
    }
    chmod(&receipt, 0o400);
    assert_eq!(book.read(t).unwrap().len(), 1);

    let alias = f.root.join("alias");
    fs::hard_link(&receipt, &alias).unwrap();
    assert_eq!(book.read(t), Err(Problem::Path));
    fs::remove_file(&alias).unwrap();

    let link = f.evidence.join(format!("ev1-{}", "e".repeat(64)));
    std::os::unix::fs::symlink(&receipt, &link).unwrap();
    assert_eq!(book.read(t), Err(Problem::Path));
    fs::remove_file(&link).unwrap();

    for name in [".DS_Store", ".rpool-copy-0123", "notes.txt"] {
        let path = f.evidence.join(name);
        put(&path, b"x", 0o400);
        assert_eq!(book.read(t), Err(Problem::Path), "{name}");
        assert_eq!(book.append(&rehearsed('b', t - 1)), Err(Problem::Path));
        fs::remove_file(&path).unwrap();
    }
    let nested = f.evidence.join(format!("ev1-{}", "d".repeat(64)));
    dir(&nested);
    assert_eq!(book.read(t), Err(Problem::Path));
    fs::remove_dir(&nested).unwrap();

    chmod(&f.evidence, 0o750);
    assert_eq!(book.read(t), Err(Problem::Path));
    chmod(&f.evidence, 0o700);
    assert_eq!(book.read(t).unwrap().len(), 1);
}

#[test]
fn future_dated_or_invalid_entries_are_refused() {
    let f = fixture();
    let t = now();
    let book = f.open().unwrap();
    let mut bad = vec![
        Entry {
            snapshot: "latest".into(),
            at: t - 1,
            kind: Kind::Rehearsed,
        },
        rehearsed('A', t - 1),
        rehearsed('0', t - 1),
        rehearsed('a', 0),
        rehearsed('a', t + 3600),
        Entry {
            snapshot: "a".repeat(63),
            at: t - 1,
            kind: Kind::Rehearsed,
        },
    ];
    for archive in ["bki-v1-x", "../escape", "", "bki-v1-".repeat(30).as_str()] {
        bad.push(Entry {
            snapshot: snapshot('a'),
            at: t - 1,
            kind: Kind::Remote {
                archive: archive.to_owned(),
            },
        });
    }
    for entry in &bad {
        assert_eq!(book.append(entry), Err(Problem::Consent), "{entry:?}");
    }
    assert!(f.receipts().is_empty());
    book.append(&rehearsed('a', t - 5)).unwrap();
    assert_eq!(book.read(t - 6), Err(Problem::Output));
    assert_eq!(book.read(t).unwrap().len(), 1);
}

#[test]
fn open_rejects_shared_aliased_or_weak_inputs() {
    let f = fixture();
    assert!(f.open().is_ok());
    for pool in ["", "bad.", "x".repeat(300).as_str()] {
        assert_eq!(
            f.with(&f.evidence, &f.key, &f.repo, pool).unwrap_err(),
            Problem::Consent
        );
    }
    assert_eq!(
        f.with(&f.root.join("missing"), &f.key, &f.repo, POOL).unwrap_err(),
        Problem::Path
    );
    assert_eq!(
        f.with(Path::new("evidence"), &f.key, &f.repo, POOL).unwrap_err(),
        Problem::Path
    );
    chmod(&f.evidence, 0o750);
    assert_eq!(f.open().unwrap_err(), Problem::Path);
    chmod(&f.evidence, 0o700);

    // The key may not live with the evidence or the repository.
    let inside = f.evidence.join("inside.key");
    put(&inside, &key_bytes(5), 0o600);
    assert_eq!(
        f.with(&f.evidence, &inside, &f.repo, POOL).unwrap_err(),
        Problem::Path
    );
    fs::remove_file(&inside).unwrap();
    let in_repo = f.repo.join("repo.key");
    put(&in_repo, &key_bytes(5), 0o600);
    assert_eq!(
        f.with(&f.evidence, &in_repo, &f.repo, POOL).unwrap_err(),
        Problem::Path
    );
    fs::remove_file(&in_repo).unwrap();

    // Evidence and repository are disjoint in both directions.
    let nested = f.repo.join("evidence");
    dir(&nested);
    assert_eq!(
        f.with(&nested, &f.key, &f.repo, POOL).unwrap_err(),
        Problem::Path
    );
    let outer = f.root.join("outer");
    dir(&outer);
    let inner = outer.join("repo");
    dir(&inner);
    put(&inner.join("config"), CONFIG, 0o400);
    assert_eq!(
        f.with(&outer, &f.key, &inner, POOL).unwrap_err(),
        Problem::Path
    );
    assert_eq!(
        f.with(&f.evidence, &f.key, &f.evidence, POOL).unwrap_err(),
        Problem::Path
    );

    // The key is never the password and never a multiply linked inode.
    assert_eq!(
        f.with(&f.evidence, &f.password, &f.repo, POOL).unwrap_err(),
        Problem::Password
    );
    let twin = f.root.join("secrets/key-twin");
    fs::hard_link(&f.key, &twin).unwrap();
    assert_eq!(f.open().unwrap_err(), Problem::Path);
    fs::remove_file(&twin).unwrap();
    chmod(&f.key, 0o644);
    assert_eq!(f.open().unwrap_err(), Problem::Path);
    chmod(&f.key, 0o600);

    // Exact raw random-looking bytes only.
    let samples: [(&str, Vec<u8>); 4] = [
        ("short.key", key_bytes(4)[..31].to_vec()),
        ("long.key", [key_bytes(4), vec![1]].concat()),
        ("same.key", vec![7; 32]),
        ("text.key", b"0123456789abcdef0123456789abcdef".to_vec()),
    ];
    for (name, bytes) in samples {
        let path = f.root.join("keys").join(name);
        put(&path, &bytes, 0o600);
        assert_eq!(
            f.with(&f.evidence, &path, &f.repo, POOL).unwrap_err(),
            Problem::Consent,
            "{name}"
        );
    }

    let empty = f.root.join("empty");
    dir(&empty);
    assert_eq!(
        f.with(&f.evidence, &f.key, &empty, POOL).unwrap_err(),
        Problem::Path
    );
    assert!(f.receipts().is_empty(), "failed opens must not create files");
}

#[test]
fn bounds_are_checked_before_parsing() {
    let f = fixture();
    let t = now();
    let book = f.open().unwrap();
    let large = f.evidence.join(format!("ev1-{}", "a".repeat(64)));
    put(&large, &[b' '; 2000], 0o400);
    assert_eq!(book.read(t), Err(Problem::Limit));
    fs::remove_file(&large).unwrap();
    for i in 0..=MAX_ENTRIES {
        put(&f.evidence.join(format!("ev1-{i:064x}")), b"", 0o400);
    }
    assert_eq!(book.read(t), Err(Problem::Limit));
}

#[test]
fn concurrent_book_users_fail_fast_without_the_repository_lock() {
    let f = fixture();
    let t = now();
    let book = f.open().unwrap();
    // A caller-held repository config lock does not affect the book.
    let config = fs::File::open(f.repo.join("config")).unwrap();
    config.lock().unwrap();
    book.append(&rehearsed('a', t - 10)).unwrap();
    assert_eq!(book.read(t).unwrap().len(), 1);
    config.unlock().unwrap();

    let holder = fs::File::open(&f.evidence).unwrap();
    holder.lock().unwrap();
    assert_eq!(book.read(t), Err(Problem::Busy));
    assert_eq!(book.append(&rehearsed('b', t - 1)), Err(Problem::Busy));
    holder.unlock().unwrap();
    holder.lock_shared().unwrap();
    assert_eq!(book.read(t).unwrap().len(), 1);
    assert_eq!(book.append(&rehearsed('b', t - 1)), Err(Problem::Busy));
    holder.unlock().unwrap();
    book.append(&rehearsed('b', t - 1)).unwrap();
    assert_eq!(book.read(t).unwrap().len(), 2);
}
