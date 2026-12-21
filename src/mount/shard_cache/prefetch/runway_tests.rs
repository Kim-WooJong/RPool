use super::super::ranged::{CHUNK, NEAR};
use super::*;

#[test]
fn extra_lead_requires_both_sustained_progress_and_full_credit() {
    for (steps, recent, expected) in [
        (0, 0, NEAR),
        (7, CHUNK, CHUNK),
        (8, CHUNK - 1, CHUNK - 1),
        (8, CHUNK, 2 * CHUNK),
        (u8::MAX, CHUNK, 2 * CHUNK),
    ] {
        assert_eq!(Pace { steps, recent }.runway(), expected);
    }
    let mut pace = Pace { steps: 8, recent: CHUNK };
    pace.advance(1, Duration::from_secs(1));
    assert!(pace.runway() < CHUNK);
    pace.advance(CHUNK, Duration::from_secs(2));
    assert_eq!(pace.runway(), NEAR);
}

#[test]
fn warm_stream_respects_the_extended_boundary_then_revokes_on_seek() {
    for smart in [false, true] {
        let mut seq = Sequential::default();
        let now = Instant::now();
        for i in 0..8 {
            seq.at("a:v1", i * NEAR, (i + 1) * NEAR, 1, now, smart);
        }
        let (far, _) = seq.plan("a:v1", 8 * NEAR, 9 * NEAR, 2, smart, 2 * CHUNK + 1);
        assert!(!far.due && far.shards == 0);
        let (ready, ticket) = seq.plan("a:v1", 9 * NEAR, 10 * NEAR, 2, smart, 2 * CHUNK);
        assert!(ready.due && ready.shards > 0 && ticket.current());
        let (seek, _) = seq.plan("a:v1", 0, NEAR, 1, smart, CHUNK + 1);
        assert!(!seek.due && !ticket.current());
    }
}

#[test]
fn a_single_large_advance_does_not_warm_a_distant_shard() {
    for smart in [false, true] {
        let mut seq = Sequential::default();
        seq.plan("b:v1", 0, NEAR, 1, smart, 2 * CHUNK);
        let (probe, _) = seq.plan("b:v1", NEAR, NEAR + CHUNK, 1, smart, CHUNK + 1);
        assert!(!probe.due && probe.shards == 0);
    }
}
