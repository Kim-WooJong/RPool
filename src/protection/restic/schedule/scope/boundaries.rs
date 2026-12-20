use super::*;
use crate::protection::restic::process::DispatchWindow;
#[test]
fn post_intent_deadline_does_not_slide_into_the_following_window() {
    let mut s = Scope {
        window_start: 22 * 60,
        window_end: 2 * 60,
        expires_at: 4 * DAY,
        max_source_bytes: 100,
        max_growth_bytes: None,
    };
    let late = DAY - 1;
    assert_eq!(s.closes_at(late), Some(DAY + 7200));
    assert_eq!(s.closes_at(DAY + 1), Some(DAY + 7200));
    assert_eq!(s.closes_at(DAY + 7200), None);
    s.expires_at = DAY + 17;
    let gate = DispatchWindow {
        sampled: late,
        exclusive_end: s.closes_at(late).unwrap(),
    };
    assert!(gate.allows(DAY + 16));
    assert!(!gate.allows(late - 1) && !gate.allows(DAY + 17) && !gate.allows(2 * DAY));
    assert_eq!(
        s.caps(Measure::previewed(90, 1, 1).with_scan(101)),
        Err(Stop::Source)
    );
    assert_eq!(
        s.caps(Measure::previewed(101, 1, 1).with_scan(90)),
        Err(Stop::Source)
    );
}
