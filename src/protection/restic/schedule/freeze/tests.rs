use super::record::{
    approval, config, issued, reserved, tree_digest, within, Marker, Plan, LIMIT, SCHEMA, VALID_FOR,
};
use super::{MARKER, REPOSITORY};
use crate::backup::transfer::Tree;
use std::path::Path;

fn tree() -> Tree {
    let id = "a".repeat(64);
    let mut tree: Tree = ["data", "index", "keys", "snapshots"]
        .into_iter()
        .map(|d| (d.to_owned(), None))
        .collect();
    tree.insert("config".into(), Some((3, "c".repeat(64))));
    tree.insert(format!("keys/{id}"), Some((3, "d".repeat(64))));
    tree.insert(format!("snapshots/{id}"), Some((3, "e".repeat(64))));
    tree
}

fn plan<'a>(snapshot: &'a str, to: &'a Path) -> Plan<'a> {
    Plan {
        slot: 120,
        snapshot,
        owner: "owner",
        profile: (1, 2),
        checkpoint: "generation",
        boot: "boot",
        tree: "tree",
        counts: (1, 3, 9),
        sha256: "digest",
        repo: Path::new("/private/job/repo"),
        origin: (1, 3),
        to,
        target: Path::new("/canonical/frozen"),
        parent: (1, 4),
    }
}

fn marker() -> Marker {
    Marker {
        schema: SCHEMA.into(),
        repository: REPOSITORY.into(),
        origin: (1, 3),
        generation: "d".repeat(64),
        config: "c".repeat(64),
        tree: tree_digest(&tree()).unwrap(),
        files: 3,
        bytes: 9,
        snapshots: 1,
        snapshot: "a".repeat(64),
        slot: 120,
        profile: (1, 2),
        live: "/private/job/repo".into(),
        owner: "owner".into(),
        bundle: "/canonical/frozen".into(),
        wrapper: (1, 5),
        root: (1, 6),
        checksum: String::new(),
    }
    .seal()
    .unwrap()
}

#[test]
fn approval_is_lowercase_hex_and_bound_to_every_selection() {
    let id = "a".repeat(64);
    let to = Path::new("/new/frozen");
    let base = plan(&id, to);
    let token = approval(&base, 1_000).unwrap();
    assert_eq!(token.len(), 64);
    assert!(token
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_eq!(issued(&token).unwrap(), 1_000);
    assert_eq!(approval(&base, 1_000).unwrap(), token);
    assert_ne!(approval(&base, 1_001).unwrap(), token);
    let other = "b".repeat(64);
    let elsewhere = Path::new("/new/other");
    let variants = [
        Plan { slot: 180, ..base },
        Plan {
            snapshot: &other,
            ..base
        },
        Plan {
            owner: "other",
            ..base
        },
        Plan {
            profile: (1, 9),
            ..base
        },
        Plan {
            checkpoint: "changed",
            ..base
        },
        Plan {
            boot: "renewed",
            ..base
        },
        Plan {
            tree: "changed",
            ..base
        },
        Plan {
            counts: (1, 3, 10),
            ..base
        },
        Plan {
            sha256: "other",
            ..base
        },
        Plan {
            repo: elsewhere,
            ..base
        },
        Plan {
            origin: (1, 9),
            ..base
        },
        Plan {
            to: elsewhere,
            ..base
        },
        Plan {
            target: elsewhere,
            ..base
        },
        Plan {
            parent: (1, 9),
            ..base
        },
    ];
    for variant in variants {
        assert_ne!(approval(&variant, 1_000).unwrap(), token);
    }
    for bad in [
        token.to_uppercase(),
        token[..63].to_owned(),
        format!("{token}0"),
    ] {
        assert!(issued(&bad).is_err());
    }
}

#[test]
fn confirmation_window_is_at_most_fifteen_minutes_and_never_future() {
    assert!(VALID_FOR <= 15 * 60);
    assert!(within(1_000, 1_000));
    assert!(within(1_000, 1_000 + VALID_FOR));
    assert!(!within(1_000, 1_001 + VALID_FOR));
    assert!(!within(1_000, 999));
}

#[test]
fn marker_rejects_damage_unknown_fields_and_other_selections() {
    let sealed = marker();
    let bytes = sealed.encode().unwrap();
    assert!(bytes.len() <= LIMIT);
    assert_eq!(Marker::decode(&bytes).unwrap(), sealed);
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for (field, replacement) in [
        ("origin", serde_json::json!([1, 99])),
        ("generation", serde_json::json!("e".repeat(64))),
        ("config", serde_json::json!("f".repeat(64))),
        ("tree", serde_json::json!("f".repeat(64))),
        ("snapshot", serde_json::json!("b".repeat(64))),
        ("slot", serde_json::json!(180)),
        ("profile", serde_json::json!([1, 99])),
        ("live", serde_json::json!("/elsewhere/repo")),
        ("owner", serde_json::json!("other")),
        ("bundle", serde_json::json!("/moved/frozen")),
        ("wrapper", serde_json::json!([1, 99])),
        ("root", serde_json::json!([1, 99])),
        ("repository", serde_json::json!("repo")),
        ("schema", serde_json::json!("other")),
    ] {
        let mut changed = value.clone();
        changed[field] = replacement;
        assert!(Marker::decode(&serde_json::to_vec(&changed).unwrap()).is_err());
    }
    let mut extra = value.clone();
    extra["note"] = serde_json::json!(1);
    assert!(Marker::decode(&serde_json::to_vec(&extra).unwrap()).is_err());
    assert!(Marker::decode(&[b' '; LIMIT + 1]).is_err());
    let mut unsealed = sealed.clone();
    unsealed.slot = 180;
    assert!(unsealed.encode().is_err());
    let mut relative = sealed.clone();
    relative.bundle = "relative/frozen".into();
    assert!(relative.seal().unwrap().encode().is_err());

    let tree = tree();
    assert!(sealed.covers(&"a".repeat(64), &tree).unwrap());
    assert!(!sealed.covers(&"b".repeat(64), &tree).unwrap());
    let mut changed = tree.clone();
    changed.insert("index".into(), Some((1, "f".repeat(64))));
    assert!(!sealed.covers(&"a".repeat(64), &changed).unwrap());
    let mut missing = tree.clone();
    missing.remove("config");
    assert!(sealed.covers(&"a".repeat(64), &missing).is_err());
    assert_eq!(config(&tree).unwrap(), "c".repeat(64));
}

#[test]
fn only_reserved_leaves_or_sibling_markers_are_guarded() {
    assert_ne!(MARKER, REPOSITORY);
    assert!(!reserved(Some("repo"), false));
    assert!(!reserved(None, false));
    assert!(reserved(Some("repo"), true));
    assert!(reserved(Some(REPOSITORY), false));
    assert!(reserved(Some(&REPOSITORY.to_uppercase()), false));
}
