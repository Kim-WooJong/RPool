//! The directory projection never consults a real local filesystem.
use super::*;
use crate::mount::offline::Entry;

#[test]
fn exact_prefix_explicit_empty_and_implicit_parents() {
    let digest = blake3::hash(b"").to_hex().to_string();
    let mut snap = Snapshot {
        format: 1,
        scope: digest.clone(),
        selection: "/".into(),
        files: BTreeMap::new(),
        folders: BTreeMap::from([("a/empty".into(), digest.clone())]),
    };
    for key in ["a/b/x", "a/zero", "ab/other"] {
        snap.files.insert(key.into(), Entry {
            revision: digest.clone(), size: 0, hash: digest.clone(), parts: vec![],
        });
    }
    snap.validate().unwrap();
    assert_eq!(Directory::new(&snap, String::new()).rows,
        vec![("a".to_string(), None), ("ab".to_string(), None)]);
    assert_eq!(Directory::new(&snap, "a".into()).rows, vec![
        ("b".to_string(), None), ("empty".to_string(), None), ("zero".to_string(), Some(0))
    ]);
    assert!(Directory::new(&snap, "a/empty".into()).rows.is_empty());
}

#[test]
fn content_is_literal_and_controls_do_not_change_display_direction() {
    assert_eq!(escaped("a\u{202e}\0\n", false, true), "a\\u{202e}\\u{0}\n");
    assert_eq!(escaped("\\u{202e}", false, false), "\\\\u{202e}");
    assert_eq!(escaped("가", true, true), "\\u{ac00}");
    assert_eq!(dump(&[0, 0x1b, 0xff], 4096), "0000000000001000   00 1b ff\n");
}
