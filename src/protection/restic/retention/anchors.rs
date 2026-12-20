//! A rehearsal of an older snapshot must override even the narrowest calendar policy.
use super::*;
#[test]
fn latest_rehearsal_can_target_older_data() {
    let entries: Vec<_> = (1..=4)
        .map(|n| Snapshot {
            id: format!("{n:064x}"),
            time: format!("2025-01-0{n}T00:00:00Z"),
        })
        .collect();
    let verified = BTreeSet::from([
        entries[0].id.clone(),
        entries[1].id.clone(),
        entries[2].id.clone(),
    ]);
    let last = BTreeSet::from([entries[0].id.clone(), entries[1].id.clone()]);
    let rules = Rules {
        keep_last: 0,
        keep_daily: 0,
        keep_weekly: 0,
        keep_monthly: 0,
        keep_yearly: 0,
        keep_within_days: 0,
        protect_verified: Protect::Latest,
    };
    let mut decision = plan::decide(&entries, &verified, &rules, 1_800_000_000).unwrap();
    assert_eq!(decision.candidates(), 2);
    assert!(protect_last_drill(&mut decision, &verified, &BTreeSet::new()).is_err());
    protect_last_drill(&mut decision, &verified, &last).unwrap();
    assert_eq!(decision.candidates(), 0);
}
