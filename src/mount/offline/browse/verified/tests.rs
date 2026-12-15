//! Pure in-memory verification tests. No local store, settings or providers.
use super::*;
use std::io::Cursor;

fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn recipe(parts: &[&[u8]]) -> Entry {
    let bytes = parts.concat();
    Entry {
        revision: hash(b"revision"),
        size: bytes.len() as u64,
        hash: hash(&bytes),
        parts: parts.iter().map(|p| Part { size: p.len() as u64, hash: hash(p) }).collect(),
    }
}

fn capture(entry: &Entry, keep: Range<u64>, actual: &[&[u8]]) -> Result<Zeroizing<Vec<u8>>> {
    let mut parts = actual.iter();
    scan(entry, keep, &mut [0; 3], &AtomicBool::new(false), |_| {
        Ok(Cursor::new(*parts.next().context("missing part")?))
    })
}

#[test]
fn window_across_repeated_parts_and_short_reads() {
    let parts: &[&[u8]] = &[b"abcde", b"12", b"abcde"];
    let entry = recipe(parts);
    let captured = capture(&entry, 3..10, parts).unwrap();
    assert_eq!(captured.as_slice(), b"de12abc");
    assert!(capture(&entry, 0..1, &[b"abcde", b"12", b"abcd"]).is_err());
    assert!(capture(&entry, 0..1, &[b"abcde", b"12", b"abcde!"]).is_err());
    assert!(capture(&entry, 0..1, &[b"abcde", b"12"]).is_err());
}

#[test]
fn valid_prefix_never_escapes_on_bad_tail_part_or_whole_digest() {
    let parts: &[&[u8]] = &[b"good", b"tail"];
    let mut entry = recipe(parts);
    assert!(capture(&entry, 0..4, &[b"good", b"evil"]).is_err());
    entry.parts[1].hash = hash(b"evil");
    assert!(capture(&entry, 0..4, parts).is_err());
    assert!(capture(&entry, 0..4, &[b"good", b"evil"]).is_err());
    entry.parts[1].hash = hash(b"tail");
    entry.hash = hash(b"tailgood");
    assert!(capture(&entry, 0..0, parts).is_err());
}

#[test]
fn empty_file_bounds_and_cancellation_are_checked() {
    let mut empty = recipe(&[]);
    assert!(capture(&empty, 0..0, &[]).unwrap().is_empty());
    assert!(capture(&empty, 0..1, &[]).is_err());
    empty.hash = hash(b"x");
    assert!(capture(&empty, 0..0, &[]).is_err());
    let stop = AtomicBool::new(true);
    assert!(scan(&recipe(&[b"a"]), 0..1, &mut [0], &stop, |_| {
        Ok(Cursor::new(b"a"))
    }).is_err());
}

#[test]
fn text_pages_do_not_split_characters_but_hex_offsets_are_exact() {
    let mut content = vec![b'a'; PAGE as usize - 1];
    content.extend_from_slice("😀끝".as_bytes());
    let mut preview = Preview {
        path: String::from("x"), size: content.len() as u64, page: 0, origin: 0,
        bytes: Zeroizing::new(content.clone()),
    };
    let mut text = preview.data(true).to_vec();
    assert!(std::str::from_utf8(&text).unwrap().ends_with('😀'));
    assert_eq!(preview.data(false), &content[..PAGE as usize]);
    assert!(preview.seek(1));
    assert_eq!(preview.data(true), "끝".as_bytes());
    text.extend_from_slice(preview.data(true));
    assert_eq!(text, content);
    assert!(!preview.seek(2));
    assert!(!preview.seek(u64::MAX));
    assert_eq!(preview.page(), 1);
    assert_eq!(boundary(&[0xff, 0x80, 0x80], 1), 1);
}

#[test]
fn navigation_cannot_reuse_context_bytes_as_a_verified_page() {
    let mut preview = Preview {
        path: String::from("x"), size: WINDOW + 1, page: 0, origin: 0,
        bytes: Zeroizing::new(vec![0; WINDOW as usize + 1]),
    };
    assert!(preview.seek(WINDOW / PAGE - 1));
    assert!(!preview.seek(WINDOW / PAGE));
    assert_eq!(preview.data(false).len(), PAGE as usize);
}
