//! Pure tests with synthetic values only: no files, keys, pools or tickets
//! from a real system. Records are built in memory with the R6 v1 layout.
use super::record::{decode, Expected, Record, Selection, MAX_BYTES, VERSION};
use super::{check, Failure};
use std::path::Path;

const POOL: &str = "Synthetic-Pool_1";
const OTHER_POOL: &str = "synthetic-pool_1";

/// Synthetic, non-repeating bytes; MAC tests do not use the key-file reader.
fn key() -> [u8; 32] {
    std::array::from_fn(|i| i as u8 + 1)
}

fn archive(tail: char) -> String {
    let random = tail.to_string().repeat(32);
    format!("bki-v1-r3-{}-{}-{random}", "a".repeat(32), "0".repeat(16))
}

fn snapshot(digit: char) -> String {
    digit.to_string().repeat(64)
}

fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Synthetic R4 ticket with the established field order and checksum.
fn ticket(pool: &str, archive: &str, snapshot: &str) -> String {
    let key = blake3::derive_key("RPool restic required snapshot v1", snapshot.as_bytes());
    let binding = blake3::Hash::from(key).to_hex();
    let pins = ["1", "2", "3"].map(|digit| digit.repeat(64)).join("_");
    let body = format!(
        "r3v1_{archive}_{binding}_{}_{pins}",
        digest(pool.as_bytes())
    );
    format!("{body}_{}", digest(body.as_bytes()))
}

fn selection(pool: &str, archive: &str, snapshot: &str, ticket: String) -> Selection {
    Selection {
        pool: pool.to_owned(),
        snapshot: snapshot.to_owned(),
        ticket,
        archive: archive.to_owned(),
    }
}

fn good() -> Selection {
    let (a, s) = (archive('b'), snapshot('c'));
    selection(POOL, &a, &s, ticket(POOL, &a, &s))
}

fn seal_with(selection: Selection, key: &[u8; 32], version: u8) -> Vec<u8> {
    let mac = selection.tag(key, version).unwrap().to_hex().to_string();
    let record = Record {
        version,
        selection,
        mac,
    };
    serde_json::to_vec(&record).unwrap()
}

fn seal(selection: Selection) -> Vec<u8> {
    seal_with(selection, &key(), VERSION)
}

fn failure<T>(result: Result<T, Failure>) -> Failure {
    match result {
        Ok(_) => panic!("unexpectedly accepted"),
        Err(error) => error,
    }
}

fn reencode(bytes: &[u8], change: impl FnOnce(&mut Record)) -> Vec<u8> {
    let mut record: Record = serde_json::from_slice(bytes).unwrap();
    change(&mut record);
    serde_json::to_vec(&record).unwrap()
}

#[test]
fn exact_authenticated_selection_matches() {
    let selected = decode(&seal(good()), &key()).unwrap();
    let (a, s) = (archive('b'), snapshot('c'));
    let expected = Expected::new(POOL, &a, &s).unwrap();
    expected.matches(&selected).unwrap();
}

#[test]
fn wrong_key_or_changed_field_fails_authentication() {
    let mut other = key();
    other[0] ^= 1;
    let bytes = seal(good());
    assert_eq!(failure(decode(&bytes, &other)), Failure::Authentication);
    let (a, s) = (archive('b'), snapshot('d'));
    let forged = reencode(&bytes, |record| {
        record.selection = selection(POOL, &a, &s, ticket(POOL, &a, &s));
    });
    assert_eq!(failure(decode(&forged, &key())), Failure::Authentication);
}

#[test]
fn only_canonical_v1_records_parse() {
    let bytes = seal(good());
    let mut trailing = bytes.clone();
    trailing.push(b'\n');
    let record: Record = serde_json::from_slice(&bytes).unwrap();
    let pretty = serde_json::to_vec_pretty(&record).unwrap();
    let upper = reencode(&bytes, |record| {
        record.mac = record.mac.to_ascii_uppercase()
    });
    let mut extended: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    extended["extra"] = serde_json::Value::Bool(true);
    let extended = serde_json::to_vec(&extended).unwrap();
    let version = seal_with(good(), &key(), 2);
    let oversized = [b' '; MAX_BYTES + 1];
    let rejected: [&[u8]; 6] = [&trailing, &pretty, &upper, &extended, &version, &oversized];
    for rejected in rejected {
        assert_eq!(failure(decode(rejected, &key())), Failure::Format);
    }
}

#[test]
fn authenticated_but_inconsistent_ticket_is_rejected() {
    let (a, s) = (archive('b'), snapshot('c'));
    let mut corrupt = ticket(POOL, &a, &s);
    corrupt.pop();
    corrupt.push('x');
    for inconsistent in [
        selection(POOL, &a, &s, ticket(OTHER_POOL, &a, &s)),
        selection(POOL, &a, &s, ticket(POOL, &a, &snapshot('d'))),
        selection(POOL, &archive('e'), &s, ticket(POOL, &a, &s)),
        selection(POOL, &a, &s, corrupt),
    ] {
        let bytes = seal(inconsistent);
        assert_eq!(failure(decode(&bytes, &key())), Failure::Selection);
    }
}

#[test]
fn every_expected_field_is_exact() {
    let selected = decode(&seal(good()), &key()).unwrap();
    let (a, s) = (archive('b'), snapshot('c'));
    let (other_a, other_s) = (archive('e'), snapshot('d'));
    for (pool, archive, snapshot) in [
        (OTHER_POOL, a.as_str(), s.as_str()),
        (POOL, other_a.as_str(), s.as_str()),
        (POOL, a.as_str(), other_s.as_str()),
    ] {
        let expected = Expected::new(pool, archive, snapshot).unwrap();
        assert_eq!(failure(expected.matches(&selected)), Failure::Mismatch);
    }
}

#[test]
fn malformed_expectations_fail_before_file_access() {
    let (a, s) = (archive('b'), snapshot('c'));
    let user_job = format!("bki-v1-backup-{}-{}", "0".repeat(16), "b".repeat(32));
    let (record, key_file) = (Path::new("r"), Path::new("k"));
    for (pool, archive, snapshot) in [
        ("", a.as_str(), s.as_str()),
        ("pool.", a.as_str(), s.as_str()),
        (POOL, "", s.as_str()),
        (POOL, user_job.as_str(), s.as_str()),
        (POOL, a.as_str(), ""),
        (POOL, a.as_str(), "latest"),
        (POOL, a.as_str(), &s[..8]),
    ] {
        // Relative placeholders would fail as Input if any file were consulted.
        let result = check(record, key_file, pool, archive, snapshot);
        assert_eq!(failure(result), Failure::Expected);
    }
    let result = check(record, key_file, POOL, &a, &s);
    assert_eq!(failure(result), Failure::Input);
}

#[test]
fn failures_never_contain_selection_values() {
    let (a, s) = (archive('b'), snapshot('c'));
    for kind in [
        Failure::Expected,
        Failure::Input,
        Failure::Alias,
        Failure::Key,
        Failure::Format,
        Failure::Authentication,
        Failure::Selection,
        Failure::Mismatch,
    ] {
        let text = format!("{:#} {kind:?}", anyhow::Error::new(kind));
        assert!(!text.contains(POOL) && !text.contains(&a) && !text.contains(&s));
    }
}
