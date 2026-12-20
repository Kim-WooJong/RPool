//! R9 compatibility: an unscoped policy keeps its exact v1 bytes (and so its
//! binding key and checkpoint checksum); a scoped one is unreadable by any v1
//! reader instead of being read as unrestricted.
use super::super::{scope::Scope, Inputs};
use super::{Pins, Policy};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The pre-R9 persisted shape, as older binaries and the readiness reader parse it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct V1 {
    format: u8,
    repo: PathBuf,
    inputs: Inputs,
    boot: String,
    pins: Pins,
}

fn inputs() -> Inputs {
    Inputs {
        executable: "/opt/restic".into(),
        sha256: "a".repeat(64),
        password_file: "/private/password".into(),
        source: "/data/source".into(),
        interval_seconds: 86_400,
    }
}

fn pins() -> Pins {
    Pins {
        profile: (1, 1),
        repository: (1, 2),
        source: (1, 3),
        config: (1, 4),
        config_digest: "b".repeat(64),
        executable: (1, 5),
        password_file: (1, 6),
    }
}

fn policy(format: u8, scope: Option<Scope>) -> Policy {
    Policy {
        format,
        repo: "/private/repo".into(),
        inputs: inputs(),
        boot: "c".repeat(64),
        pins: pins(),
        scope,
    }
}

fn scope() -> Scope {
    Scope {
        window_start: 60,
        window_end: 300,
        expires_at: 2_000_000_000,
        max_source_bytes: 1_000,
        max_growth_bytes: None,
    }
}

#[test]
fn unscoped_policy_keeps_exact_v1_bytes() {
    let bytes = serde_json::to_vec(&policy(1, None)).unwrap();
    let old = V1 {
        format: 1,
        repo: "/private/repo".into(),
        inputs: inputs(),
        boot: "c".repeat(64),
        pins: pins(),
    };
    assert_eq!(bytes, serde_json::to_vec(&old).unwrap());
    // Both directions: v1 bytes read today re-serialize identically.
    let read: Policy = serde_json::from_slice(&bytes).unwrap();
    assert!(read.scope.is_none());
    assert_eq!(serde_json::to_vec(&read).unwrap(), bytes);
    assert!(read.validate(std::path::Path::new("/private/repo")).is_ok());
}

#[test]
fn scoped_policy_is_refused_by_every_v1_reader() {
    let scoped = policy(2, Some(scope()));
    let bytes = serde_json::to_vec(&scoped).unwrap();
    assert!(serde_json::from_slice::<V1>(&bytes).is_err());
    // Even with the scope stripped by hand, format 2 fails a v1 validator.
    let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    value.as_object_mut().unwrap().remove("scope");
    let stripped: V1 = serde_json::from_value(value).unwrap();
    assert_ne!(stripped.format, 1);
    let read: Policy = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(read.scope, Some(scope()));
    assert!(read.validate(std::path::Path::new("/private/repo")).is_ok());
}

#[test]
fn format_and_scope_must_agree() {
    let repo = std::path::Path::new("/private/repo");
    assert!(policy(1, None).validate(repo).is_ok());
    assert!(policy(2, Some(scope())).validate(repo).is_ok());
    assert!(policy(2, None).validate(repo).is_err());
    assert!(policy(1, Some(scope())).validate(repo).is_err());
    assert!(policy(3, Some(scope())).validate(repo).is_err());
    let empty = Scope {
        window_end: 60,
        ..scope()
    };
    assert!(policy(2, Some(empty)).validate(repo).is_err());
    let mut value = serde_json::to_value(policy(2, Some(scope()))).unwrap();
    value["scope"]["unbounded"] = serde_json::json!(true);
    assert!(serde_json::from_value::<Policy>(value).is_err());
}
