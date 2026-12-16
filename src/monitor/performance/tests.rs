//! Deterministic fixtures only. No mount, credential, registry or network.
use super::*;
use crate::models::{Shard, ShardKind};
use crate::storage::error::StorageError;
use std::time::{Duration, Instant};

fn shard(root: &str) -> Shard {
    Shard {
        remote: root.into(),
        object: format!("{root}/archive/data"),
        size: 4096,
        blake3: "a".repeat(64),
        index: 0,
        offset: 0,
        kind: ShardKind::Data,
        group: 0,
        slot: 0,
    }
}

#[test]
fn unknown_or_stale_is_not_zero_and_sizes_do_not_mix() {
    let now = Instant::now();
    let mut health = health::Health::default();
    assert_eq!(health.snapshot(1, now).latency.p95_us, None);
    for ms in 1..=20 {
        health.start(Route::Rclone);
        health.finish(now, Duration::from_millis(ms), 4096, &Ok(()));
    }
    let row = health.snapshot(1, now);
    assert_eq!(row.latency.p50_us, Some(10_000));
    assert_eq!(row.latency.p95_us, Some(19_000));
    assert!(health.score(now, 8192).predicted.is_none());
    assert!(health.score(now, 4096).predicted.is_some());
    assert_eq!(
        health
            .snapshot(1, now + Duration::from_secs(61))
            .latency
            .samples,
        0
    );
}

#[test]
fn temporary_outage_expires_and_object_or_auth_errors_are_not_outages() {
    let now = Instant::now();
    let mut h = health::Health::default();
    for e in [
        StorageError::Authentication {
            detail: String::new(),
        },
        StorageError::not_found("object"),
    ] {
        h.start(Route::Rclone);
        h.finish(now, Duration::ZERO, 1, &Err(e.into()));
        assert!(!h.score(now, 1).cooling);
    }
    h.start(Route::Rclone);
    h.finish(
        now,
        Duration::ZERO,
        1,
        &Err(StorageError::RateLimited {
            retry_after: Some(Duration::from_secs(90)),
            detail: String::new(),
        }
        .into()),
    );
    assert!(h.score(now + Duration::from_secs(89), 1).cooling);
    assert!(!h.score(now + Duration::from_secs(90), 1).cooling);
}

#[test]
fn stable_choice_then_soft_penalty_and_single_consumption() {
    let a = shard("aa:pool");
    let b = shard("bb:pool");
    let meter = Meter::new(&[a.remote.clone(), b.remote.clone()], true, false);
    let options = [(0, &a, false, 0), (1, &b, false, 0)];
    assert_eq!(meter.choose(&options, false), Some(0));
    assert!(meter
        .attempt(&a, Route::Rclone, || Err(StorageError::Timeout {
            detail: String::new()
        }
        .into()))
        .is_err());
    assert_eq!(meter.choose(&options, false), Some(1));
    let mut bad = b.clone();
    bad.object = "bb:pool-other/archive/data".into();
    assert!(!meter.knows(&bad));
    meter.fetching("key", true);
    meter.prefetched("key".into(), 4096, true);
    meter.consumed("key");
    meter.consumed("key");
    let snapshot = meter.snapshot();
    assert_eq!(snapshot.prefetch_used, 1);
    assert_eq!(snapshot.last_choice.unwrap().reason, Reason::Cooling);
    assert_eq!(snapshot.reads_per_second, None);
    assert!(!serde_json::to_string(&snapshot)
        .unwrap()
        .contains("aa:pool"));
    assert_eq!(
        Meter::new(&[a.remote.clone(), b.remote.clone()], false, false).choose(&options, false),
        None
    );
}
