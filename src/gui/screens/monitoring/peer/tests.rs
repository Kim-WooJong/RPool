use super::inputs::{self, Inputs, Problem, Tool};
use super::{view, Note, PeerState};
use crate::peer::Action;

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn filled() -> Inputs {
    let mut inputs = Inputs::default();
    inputs.key_file = if cfg!(windows) {
        r"C:\keys\this-pc.key"
    } else {
        "/keys/this-pc.key"
    }.into();
    inputs.workspace = if cfg!(windows) {
        r"C:\data\workspace"
    } else {
        "/data/workspace"
    }.into();
    inputs.pool = " pool-a ".into();
    inputs.folder = "Projects/Plans".into();
    inputs.peer_key = KEY.into();
    inputs.offer = "offer-text".into();
    inputs.receipt = "receipt-text".into();
    inputs
}

fn problem_of(inputs: &Inputs, action: Action) -> Option<Problem> {
    inputs::request(inputs, action).err()
}

#[test]
fn key_requests_carry_only_the_key_file() {
    let inputs = filled();
    for action in [Action::Create, Action::Public] {
        let request = inputs::request(&inputs, action).ok().unwrap();
        assert!(request.workspace.as_os_str().is_empty());
        assert!(request.pool.is_empty() && request.folder.is_empty());
        assert!(request.absent.is_none() && request.peer_key.is_empty());
        assert!(request.offer.is_empty() && request.receipt.is_empty());
        assert!(request.confirmed == (action == Action::Create));
    }
}

#[test]
fn each_operation_carries_exactly_its_entries() {
    let mut inputs = filled();
    inputs.absent = "Old/Place".into();
    let offer = inputs::request(&inputs, Action::Offer).ok().unwrap();
    assert!(offer.confirmed && offer.pool == "pool-a" && offer.absent.as_deref() == Some("Old/Place"));
    assert!(offer.offer.is_empty() && offer.receipt.is_empty());
    let ack = inputs::request(&inputs, Action::Acknowledge).ok().unwrap();
    assert!(ack.confirmed && ack.offer == "offer-text" && ack.receipt.is_empty());
    let verify = inputs::request(&inputs, Action::Verify).ok().unwrap();
    assert!(!verify.confirmed && verify.offer == "offer-text" && verify.receipt == "receipt-text");
}

#[test]
fn unusable_entries_are_named() {
    let mut inputs = filled();
    inputs.key_file = "relative.key".into();
    assert!(problem_of(&inputs, Action::Offer) == Some(Problem::KeyFile));
    let mut inputs = filled();
    inputs.peer_key = KEY.to_uppercase();
    assert!(problem_of(&inputs, Action::Offer) == Some(Problem::PeerKey));
    let mut inputs = filled();
    inputs.folder = "/".into();
    assert!(problem_of(&inputs, Action::Offer) == Some(Problem::Folder));
    let mut inputs = filled();
    inputs.absent = "/Projects/Plans/".into();
    assert!(problem_of(&inputs, Action::Offer) == Some(Problem::Absent));
    let mut inputs = filled();
    inputs.offer = "two\nlines".into();
    assert!(problem_of(&inputs, Action::Acknowledge) == Some(Problem::Offer));
    let mut inputs = filled();
    inputs.receipt = "x".repeat(inputs::MAX_TRANSFER + 1);
    assert!(problem_of(&inputs, Action::Verify) == Some(Problem::Receipt));
    // Unused entries never matter.
    assert!(problem_of(&inputs, Action::Offer).is_none());
}

#[test]
fn only_creating_and_signing_need_confirmation() {
    assert!(inputs::needs_confirmation(Action::Create));
    assert!(inputs::needs_confirmation(Action::Offer));
    assert!(inputs::needs_confirmation(Action::Acknowledge));
    assert!(!inputs::needs_confirmation(Action::Public));
    assert!(!inputs::needs_confirmation(Action::Verify));
    assert!(Tool::Key.action() == Action::Create);
}

#[test]
fn an_edit_disarms_the_confirmation() {
    let mut peer = PeerState::default();
    peer.inputs = filled();
    let request = inputs::request(&peer.inputs, Action::Offer).ok().unwrap();
    peer.armed = Some(request.clone());
    peer.sync_armed(Some(&request));
    assert!(peer.armed.is_some());
    peer.inputs.folder = "Projects/Other".into();
    let edited = inputs::request(&peer.inputs, Action::Offer).ok().unwrap();
    peer.sync_armed(Some(&edited));
    assert!(peer.armed.is_none());
    peer.armed = Some(edited);
    peer.sync_armed(None);
    assert!(peer.armed.is_none());
}

#[test]
fn leaving_wipes_entries_and_closes_the_card() {
    let mut peer = PeerState::default();
    peer.enabled = true;
    peer.tool = Tool::Verify;
    peer.inputs = filled();
    peer.armed = inputs::request(&peer.inputs, Action::Offer).ok();
    peer.note = Some(Note::Failed(Action::Offer));
    peer.leave();
    assert!(!peer.enabled && !peer.inputs.any() && peer.armed.is_none());
    assert!(peer.tool == Tool::Key && peer.note.is_none() && !peer.holds_content());
}

#[test]
fn a_card_not_drawn_for_whole_passes_is_wiped() {
    let mut peer = PeerState::default();
    peer.enabled = true;
    peer.inputs = filled();
    peer.drawn_pass = 10;
    peer.leave_if_away(Some(10));
    peer.leave_if_away(Some(11));
    assert!(peer.enabled && peer.inputs.any());
    peer.leave_if_away(Some(12));
    assert!(!peer.enabled && !peer.inputs.any());
}

#[test]
fn a_changed_set_of_mounts_drops_confirmation_but_keeps_entries() {
    let mut peer = PeerState::default();
    peer.inputs = filled();
    peer.sync_context(&["/a", "/b"]);
    peer.armed = inputs::request(&peer.inputs, Action::Offer).ok();
    peer.sync_context(&["/b", "/a"]);
    assert!(peer.armed.is_some());
    peer.sync_context(&["/a"]);
    assert!(peer.armed.is_none() && peer.inputs.any());
}

#[test]
fn the_operation_shows_pasted_texts_only_as_fingerprints() {
    let inputs = filled();
    let request = inputs::request(&inputs, Action::Verify).ok().unwrap();
    let lines = view::operation_lines(&request);
    assert!(lines.iter().all(|(_, value)| !value.contains("offer-text")));
    assert!(lines.iter().all(|(_, value)| !value.contains("receipt-text")));
    assert!(lines.iter().any(|(_, value)| value.contains(&inputs::fingerprint("offer-text"))));
}
