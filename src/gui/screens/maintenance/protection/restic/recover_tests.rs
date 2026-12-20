//! Pure transition tests for the R6 recovery wizard. No I/O, no workers.

use super::recover::{
    phase_after, plan_recover, plan_restore, pool_state, recover_destination, recover_request,
    restore_destination, restore_matches, restore_request, retryable, settle, Block, Flow, Inputs,
    Phase, Place, Receipt, Selection, Step,
};
use crate::protection::restic::{Action, Data, Problem, LOCAL_WRITES, POOL_WRITES};
use std::path::PathBuf;

fn snap() -> String {
    "a".repeat(64)
}

fn abs(name: &str) -> PathBuf {
    std::env::temp_dir().join("rpool-r6-test").join(name)
}

fn selection() -> Selection {
    Selection {
        pool: "vault".into(),
        snapshot: snap(),
        ticket: "ticket-1".into(),
        archive: "archive-1".into(),
    }
}

fn inputs() -> Inputs {
    Inputs {
        executable: Some(abs("restic")),
        sha256: "AB".repeat(32),
        password_file: Some(abs("pw")),
        routes: Some(abs("routes")),
        repo_parent: Some(abs("repos")),
        restore_parent: Some(abs("restored")),
    }
}

fn recovered(archive: &str, snapshot: &str) -> Data {
    Data::Recovered {
        archive: archive.into(),
        snapshot: snapshot.into(),
    }
}

/// A receipt for the recovery of `selection()`, built through the real path.
fn receipt() -> Receipt {
    let request = plan_recover(&selection(), &inputs(), "vault").unwrap();
    Receipt::from_outcome(&request, &recovered("archive-1", &snap())).unwrap()
}

fn selected() -> Flow {
    Flow {
        selection: Some(selection()),
        ..Flow::default()
    }
}

fn restore_err(receipt: Option<&Receipt>) -> Option<Block> {
    plan_restore(&selection(), &inputs(), "vault", receipt).err()
}

#[test]
fn pool_must_match_the_selected_pool_exactly() {
    let s = selection();
    assert_eq!(pool_state(&s, ""), Err(Block::NoPool));
    assert_eq!(pool_state(&s, "Vault"), Err(Block::PoolMismatch));
    assert_eq!(pool_state(&s, "vault "), Err(Block::PoolMismatch));
    assert_eq!(pool_state(&s, "vault"), Ok(()));
    assert_eq!(plan_recover(&s, &inputs(), "").err(), Some(Block::NoPool));
    assert_eq!(
        plan_recover(&s, &inputs(), "other").err(),
        Some(Block::PoolMismatch)
    );
}

#[test]
fn recovery_hands_the_verified_values_to_r4_with_a_fresh_child() {
    let request = plan_recover(&selection(), &inputs(), "vault").unwrap();
    assert_eq!(request.sha256, "ab".repeat(32));
    assert_eq!(
        request.repository,
        abs("repos").join(format!("repository-{}", snap()))
    );
    let Action::PoolRecover {
        target,
        ticket,
        confirm_recover,
    } = &request.action
    else {
        panic!("not a pool recovery");
    };
    assert_eq!(target.pool, "vault");
    assert_eq!(target.snapshot, snap());
    assert_eq!(target.routes, abs("routes"));
    assert_eq!(ticket, "ticket-1");
    assert!(*confirm_recover);
}

#[test]
fn malformed_selection_or_inputs_never_build_a_request() {
    let mut s = selection();
    s.snapshot = "A".repeat(64);
    assert_eq!(
        plan_recover(&s, &inputs(), "vault").err(),
        Some(Block::Selection)
    );
    let mut s = selection();
    s.ticket = "  ".into();
    assert_eq!(
        plan_recover(&s, &inputs(), "vault").err(),
        Some(Block::Selection)
    );
    let mut s = selection();
    s.archive.clear();
    assert_eq!(
        plan_recover(&s, &inputs(), "vault").err(),
        Some(Block::Selection)
    );

    let mut i = inputs();
    i.sha256 = "ab".repeat(31);
    assert_eq!(
        plan_recover(&selection(), &i, "vault").err(),
        Some(Block::Inputs)
    );
    let mut i = inputs();
    i.executable = Some(PathBuf::from("restic"));
    assert_eq!(
        plan_recover(&selection(), &i, "vault").err(),
        Some(Block::Inputs)
    );
    let mut i = inputs();
    i.routes = None;
    assert_eq!(
        plan_recover(&selection(), &i, "vault").err(),
        Some(Block::Inputs)
    );
    let mut i = inputs();
    i.repo_parent = Some(PathBuf::from("relative"));
    assert_eq!(
        plan_recover(&selection(), &i, "vault").err(),
        Some(Block::Inputs)
    );
    let mut i = inputs();
    i.password_file = None;
    assert_eq!(
        plan_recover(&selection(), &i, "vault").err(),
        Some(Block::Inputs)
    );
}

#[test]
fn build_gates_are_independent_of_the_pure_plan() {
    if !POOL_WRITES {
        assert_eq!(
            recover_request(&selection(), &inputs(), "vault").err(),
            Some(Block::Disabled)
        );
    } else {
        assert!(recover_request(&selection(), &inputs(), "vault").is_ok());
    }
    if !LOCAL_WRITES {
        assert_eq!(
            restore_request(&selection(), &inputs(), "vault", Some(&receipt())).err(),
            Some(Block::Disabled)
        );
    } else {
        assert!(restore_request(&selection(), &inputs(), "vault", Some(&receipt())).is_ok());
    }
}

#[test]
fn restore_needs_a_recovery_receipt() {
    assert_eq!(restore_err(None), Some(Block::NotRecovered));
}

#[test]
fn restore_rejects_a_receipt_for_a_different_archive_or_snapshot() {
    let request = plan_recover(&selection(), &inputs(), "vault").unwrap();
    let other = "b".repeat(64);
    for (archive, snapshot) in [
        ("archive-2", snap()),
        ("archive-1", other.clone()),
        ("archive-2", other),
    ] {
        let wrong = Receipt::from_outcome(&request, &recovered(archive, &snapshot)).unwrap();
        assert_eq!(restore_err(Some(&wrong)), Some(Block::WrongReceipt));
    }
}

#[test]
fn restore_rejects_a_receipt_from_another_pool_ticket_or_snapshot_request() {
    let mut s = selection();
    s.pool = "other".into();
    let foreign = plan_recover(&s, &inputs(), "other").unwrap();
    let wrong = Receipt::from_outcome(&foreign, &recovered("archive-1", &snap())).unwrap();
    assert_eq!(restore_err(Some(&wrong)), Some(Block::WrongReceipt));

    let mut s = selection();
    s.ticket = "ticket-2".into();
    let foreign = plan_recover(&s, &inputs(), "vault").unwrap();
    let wrong = Receipt::from_outcome(&foreign, &recovered("archive-1", &snap())).unwrap();
    assert_eq!(restore_err(Some(&wrong)), Some(Block::WrongReceipt));

    // A receipt built from a request that is not an R4 recovery is not evidence.
    let mut other_action = plan_recover(&selection(), &inputs(), "vault").unwrap();
    other_action.action = Action::Restore {
        snapshot: snap(),
        to: abs("x"),
        confirm_restore: true,
    };
    let forged = Receipt {
        request: other_action,
        archive: "archive-1".into(),
        snapshot: snap(),
    };
    assert_eq!(restore_err(Some(&forged)), Some(Block::WrongReceipt));
}

#[test]
fn only_a_recovered_report_from_a_recovery_request_makes_a_receipt() {
    let request = plan_recover(&selection(), &inputs(), "vault").unwrap();
    let restored = Data::Restored {
        snapshot: snap(),
        files: 1,
        bytes: 1,
    };
    assert!(Receipt::from_outcome(&request, &restored).is_none());
    let mut local = request.clone();
    local.action = Action::Snapshots;
    assert!(Receipt::from_outcome(&local, &recovered("archive-1", &snap())).is_none());
}

#[test]
fn matching_receipt_builds_a_separate_restore_request() {
    let r = receipt();
    let request = plan_restore(&selection(), &inputs(), "vault", Some(&r)).unwrap();
    assert_eq!(request.repository, r.request.repository);
    assert_eq!(request.executable, r.request.executable);
    assert_eq!(request.sha256, r.request.sha256);
    assert_eq!(request.password_file, r.request.password_file);
    let Action::Restore {
        snapshot,
        to,
        confirm_restore,
    } = &request.action
    else {
        panic!("not a restore");
    };
    assert_eq!(*snapshot, snap());
    assert_eq!(*to, abs("restored").join(format!("restore-{}", snap())));
    assert!(*confirm_restore);
    assert_ne!(*to, request.repository);
}

#[test]
fn restore_requires_the_same_selected_pool_and_a_usable_parent() {
    let r = receipt();
    assert_eq!(
        plan_restore(&selection(), &inputs(), "other", Some(&r)).err(),
        Some(Block::PoolMismatch)
    );
    assert_eq!(
        plan_restore(&selection(), &inputs(), "", Some(&r)).err(),
        Some(Block::NoPool)
    );
    let mut i = inputs();
    i.restore_parent = None;
    assert_eq!(
        plan_restore(&selection(), &i, "vault", Some(&r)).err(),
        Some(Block::Inputs)
    );
}

#[test]
fn restore_folder_cannot_overlap_the_recovered_repository() {
    let r = receipt();
    let mut i = inputs();
    i.restore_parent = Some(r.request.repository.clone());
    assert_eq!(
        plan_restore(&selection(), &i, "vault", Some(&r)).err(),
        Some(Block::Overlap)
    );
    let mut nested = receipt();
    nested.request.repository = abs("restored")
        .join(format!("restore-{}", snap()))
        .join("inner");
    assert_eq!(
        plan_restore(&selection(), &inputs(), "vault", Some(&nested)).err(),
        Some(Block::Overlap)
    );
}

#[test]
fn destinations_are_distinct_and_use_the_exact_snapshot_id() {
    let (s, i) = (selection(), inputs());
    let repo = recover_destination(&i, &s).unwrap();
    let restore = restore_destination(&i, &s).unwrap();
    assert_ne!(repo, restore);
    assert!(repo.ends_with(format!("repository-{}", snap())));
    assert!(restore.ends_with(format!("restore-{}", snap())));
    let mut bad = selection();
    bad.snapshot = "abc".into();
    assert!(recover_destination(&i, &bad).is_none());
    assert!(restore_destination(&i, &bad).is_none());
}

#[test]
fn only_definite_preflight_rejections_may_be_retried() {
    let data = recovered("archive-1", &snap());
    assert_eq!(phase_after(Ok(&data)), Phase::Spent);
    for problem in [
        Problem::Unconfirmed,
        Problem::PartialRestore,
        Problem::Failed,
        Problem::Transfer,
        Problem::Busy,
        Problem::Cancelled,
        Problem::Timeout,
        Problem::Limit,
        Problem::Output,
        Problem::Incomplete,
        Problem::Changed,
    ] {
        assert!(!retryable(problem));
        assert_eq!(phase_after(Err(problem)), Phase::Spent);
    }
    for problem in [
        Problem::Disabled,
        Problem::Consent,
        Problem::Path,
        Problem::Binary,
        Problem::Password,
        Problem::Version,
    ] {
        assert_eq!(phase_after(Err(problem)), Phase::Open);
    }
}

#[test]
fn cancellation_of_a_write_is_never_reported_as_clean() {
    assert_eq!(
        settle::<()>(Err(Problem::Cancelled)),
        Err(Problem::Unconfirmed)
    );
    assert_eq!(settle::<()>(Err(Problem::Password)), Err(Problem::Password));
    assert_eq!(settle(Ok(3)), Ok(3));
}

#[test]
fn successful_recovery_creates_a_receipt_and_unlocks_restore_only_then() {
    let mut flow = selected();
    assert_eq!(flow.step(), Step::Recover);
    let request = plan_recover(&selection(), &inputs(), "vault").unwrap();
    let data = recovered("archive-1", &snap());
    assert_eq!(flow.apply(&request, false, Ok(&data)), Place::Recover);
    assert_eq!(flow.recover, Phase::Spent);
    assert_eq!(flow.step(), Step::Restore);
}

#[test]
fn failed_or_wrong_recovery_does_not_advance() {
    let request = plan_recover(&selection(), &inputs(), "vault").unwrap();
    let mut flow = selected();
    assert_eq!(
        flow.apply(&request, false, Err(Problem::Password)),
        Place::Recover
    );
    assert_eq!(flow.recover, Phase::Open);
    assert_eq!(flow.step(), Step::Recover);

    assert_eq!(
        flow.apply(&request, false, Err(Problem::Unconfirmed)),
        Place::Recover
    );
    assert_eq!(flow.recover, Phase::Spent);
    assert_eq!(flow.step(), Step::Recover);

    // Wrong kind of success is not a receipt.
    let restored = Data::Restored {
        snapshot: snap(),
        files: 0,
        bytes: 0,
    };
    flow.apply(&request, false, Ok(&restored));
    assert!(flow.receipt.is_none());
    assert_eq!(flow.step(), Step::Recover);
}

#[test]
fn a_wrong_receipt_may_exist_but_never_yields_a_restore_request() {
    let request = plan_recover(&selection(), &inputs(), "vault").unwrap();
    let mut flow = selected();
    let wrong = recovered("archive-9", &snap());
    flow.apply(&request, false, Ok(&wrong));
    assert!(flow.receipt.is_some());
    let selected = flow.selection.as_ref().unwrap();
    assert_eq!(
        plan_restore(selected, &inputs(), "vault", flow.receipt.as_ref()).err(),
        Some(Block::WrongReceipt)
    );
}

#[test]
fn an_outcome_arriving_after_a_context_change_is_review_only() {
    let request = plan_recover(&selection(), &inputs(), "vault").unwrap();
    let mut flow = selected();
    let data = recovered("archive-1", &snap());
    assert_eq!(flow.apply(&request, true, Ok(&data)), Place::Previous);
    assert!(flow.receipt.is_none());
    assert_eq!(flow.recover, Phase::Spent);
    assert_eq!(flow.step(), Step::Recover);
    let r = receipt();
    let restore = plan_restore(&selection(), &inputs(), "vault", Some(&r)).unwrap();
    assert_eq!(
        flow.apply(&restore, true, Err(Problem::Failed)),
        Place::Previous
    );
    assert_eq!(flow.restore, Phase::Spent);
}

#[test]
fn restore_outcome_is_recorded_and_closes_the_step() {
    let mut flow = Flow {
        receipt: Some(receipt()),
        ..selected()
    };
    assert_eq!(flow.step(), Step::Restore);
    let restore = plan_restore(&selection(), &inputs(), "vault", flow.receipt.as_ref()).unwrap();
    let data = Data::Restored {
        snapshot: snap(),
        files: 2,
        bytes: 3,
    };
    assert_eq!(flow.apply(&restore, false, Ok(&data)), Place::Restore);
    assert_eq!(flow.step(), Step::Finished);
    assert!(restore_matches(&selection(), &data));
    let other = Data::Restored {
        snapshot: "b".repeat(64),
        files: 2,
        bytes: 3,
    };
    assert!(!restore_matches(&selection(), &other));
    assert!(!restore_matches(
        &selection(),
        &recovered("archive-1", &snap())
    ));
}

#[test]
fn approvals_are_revoked_by_edits_leaving_and_context_changes() {
    let recover = plan_recover(&selection(), &inputs(), "vault").unwrap();
    let restore = plan_restore(&selection(), &inputs(), "vault", Some(&receipt())).unwrap();
    for action in [Flow::edited, Flow::leave, Flow::invalidate] {
        let mut flow = Flow {
            recover_consent: Some(recover.clone()),
            restore_consent: Some(restore.clone()),
            ..Flow::default()
        };
        action(&mut flow);
        assert!(flow.recover_consent.is_none() && flow.restore_consent.is_none());
    }
}

#[test]
fn an_approval_never_matches_a_different_request() {
    let first = plan_recover(&selection(), &inputs(), "vault").unwrap();
    let mut i = inputs();
    i.repo_parent = Some(abs("other-repos"));
    let second = plan_recover(&selection(), &i, "vault").unwrap();
    assert!(first == first.clone());
    assert!(first != second);
    let mut i = inputs();
    i.routes = Some(abs("other-routes"));
    assert!(first != plan_recover(&selection(), &i, "vault").unwrap());
}

#[test]
fn context_change_drops_the_receipt_and_blocks_restore() {
    let mut flow = Flow {
        receipt: Some(receipt()),
        recover: Phase::Spent,
        ..selected()
    };
    flow.invalidate();
    assert!(flow.receipt.is_none());
    assert_eq!(flow.step(), Step::Recover);
    assert_eq!(flow.recover, Phase::Spent);
    assert_eq!(
        plan_restore(&selection(), &inputs(), "vault", flow.receipt.as_ref()).err(),
        Some(Block::NotRecovered)
    );
}

#[test]
fn start_over_discards_the_selection_and_inputs_but_keeps_context() {
    let mut flow = Flow {
        inputs: inputs(),
        record: Some(abs("record")),
        key: Some(abs("key")),
        recover: Phase::Spent,
        receipt: Some(receipt()),
        recover_consent: Some(plan_recover(&selection(), &inputs(), "vault").unwrap()),
        context: ("vault".into(), "fp".into()),
        ..selected()
    };
    flow.reset();
    assert!(flow.selection.is_none() && flow.receipt.is_none());
    assert!(flow.inputs.executable.is_none() && flow.inputs.sha256.is_empty());
    assert!(flow.record.is_none() && flow.key.is_none());
    assert!(flow.recover_consent.is_none());
    assert_eq!(flow.recover, Phase::Open);
    assert_eq!(flow.context, ("vault".to_owned(), "fp".to_owned()));
    assert_eq!(flow.step(), Step::Record);
}

#[test]
fn no_step_runs_while_verification_is_pending() {
    let (_tx, rx) = std::sync::mpsc::channel();
    let mut flow = Flow {
        verifying: Some(rx),
        ..selected()
    };
    assert!(flow.busy());
    flow.reset();
    assert!(flow.selection.is_some(), "reset is refused while busy");
    flow.begin_verify();
    assert!(flow.busy());
}
