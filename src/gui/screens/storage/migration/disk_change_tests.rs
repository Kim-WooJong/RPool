use super::super::state::{MigrationForm, PlanOutcome, Watched};
use super::super::tests::{sample_drive_status, sample_plan, sample_status, ID};
use super::*;
use crate::gui::i18n::{tr_in, Language};
use crate::gui::task::JobStatus;

fn saved(remotes: &[&str]) -> PoolDefinition {
    PoolDefinition {
        remotes: remotes.iter().map(|r| r.to_string()).collect(),
        ..PoolDefinition::default()
    }
}

fn preview(disks: Vec<DiskStoragePreview>) -> StoragePreview {
    StoragePreview {
        admitted: true,
        disks,
        local_scratch_peak_bytes: Some(7),
        blocked_reasons: Vec::new(),
    }
}

#[test]
fn intents_only_preset_the_plan_options() {
    let (mut rebalance, mut reapply) = (true, true);
    ChangeIntent::Unspecified.apply(&mut rebalance, &mut reapply);
    assert!(rebalance && reapply, "no preset changes nothing");
    ChangeIntent::Recode.apply(&mut rebalance, &mut reapply);
    assert!(
        !rebalance && reapply,
        "an explicit re-upload choice is kept"
    );
    ChangeIntent::AddSpread.apply(&mut rebalance, &mut reapply);
    assert!(rebalance && !reapply);
    ChangeIntent::AddKeep.apply(&mut rebalance, &mut reapply);
    assert!(!rebalance && !reapply);
    rebalance = true;
    ChangeIntent::Replace.apply(&mut rebalance, &mut reapply);
    assert!(!rebalance && !reapply);
    assert_eq!(ChangeIntent::default(), ChangeIntent::Unspecified);
    assert_eq!(ChangeIntent::Unspecified.expected(), None);
}

#[test]
fn the_plan_decides_what_kind_of_change_it_is() {
    let mut plan = sample_plan("p");
    assert_eq!(PlanFacts::from_plan(&plan).kind, PlanKind::Spread);

    plan.entries[0].detail = Some(
        "2 shard(s) on remotes no longer in the pool: old-crypt:, older-crypt:; other note".into(),
    );
    let facts = PlanFacts::from_plan(&plan);
    assert_eq!(facts.kind, PlanKind::Replace);
    assert_eq!(facts.leaving, ["old-crypt:", "older-crypt:"]);
    assert!(facts.unreachable.is_empty());

    plan.entries[1].losses[0].missing[0].reason = MissingReason::RemoteRemoved;
    let facts = PlanFacts::from_plan(&plan);
    assert_eq!(facts.unreachable, ["gone-crypt:"]);
    assert_eq!(facts.lost, 1);

    let mut idle = sample_plan("p");
    idle.counts.relocate = 0;
    assert_eq!(PlanFacts::from_plan(&idle).kind, PlanKind::NothingMoves);

    let mut recode = sample_plan("p");
    recode.counts.reencode = 2;
    let facts = PlanFacts::from_plan(&recode);
    assert_eq!(facts.kind, PlanKind::Recode);
    assert_eq!(facts.movable(), 3);
}

#[test]
fn space_numbers_come_from_the_physical_preview_and_unknown_stays_unknown() {
    let mut plan = sample_plan("p");
    let none = PlanFacts::from_plan(&plan);
    assert_eq!(none.logical_move_bytes, None);
    assert_eq!(none.move_share_percent(), None);
    assert!(none.full_reupload_bytes > 0);

    plan.storage_preview = Some(preview(vec![
        DiskStoragePreview {
            capacity_domain: "a".into(),
            logical_move_in_bytes: Some(10),
            logical_move_out_bytes: Some(0),
            additional_created_bytes: Some(30),
            actual_copy_bytes: Some(25),
            headroom_bytes: Some(-5),
            ..DiskStoragePreview::default()
        },
        DiskStoragePreview {
            capacity_domain: "b".into(),
            logical_move_in_bytes: Some(0),
            logical_move_out_bytes: Some(10),
            additional_created_bytes: Some(5),
            actual_copy_bytes: Some(5),
            headroom_bytes: Some(90),
            ..DiskStoragePreview::default()
        },
    ]));
    let facts = PlanFacts::from_plan(&plan);
    assert_eq!(facts.logical_move_bytes, Some(10));
    assert_eq!(facts.copy_bytes, Some(30));
    assert_eq!(facts.peak_extra_bytes, Some(35));
    assert_eq!(facts.min_headroom, Some(-5));
    assert_eq!(facts.short_accounts, ["a"]);
    assert_eq!(facts.receiving, [("a".to_string(), 10)]);
    assert_eq!(facts.giving, [("b".to_string(), 10)]);
    assert_eq!(facts.scratch_peak_bytes, Some(7));

    // One unknown disk makes the whole sum unknown, never a smaller number.
    if let Some(p) = plan.storage_preview.as_mut() {
        p.disks[1].logical_move_in_bytes = None;
    }
    assert_eq!(PlanFacts::from_plan(&plan).logical_move_bytes, None);
}

#[test]
fn drift_compares_accounts_by_name_and_names_what_changed() {
    let planned = saved(&["a:root", "old:"]);
    assert!(
        drift(&saved(&["a:", "old:"]), &planned).is_empty(),
        "roots do not count"
    );
    let items = drift(&saved(&["a:", "new:"]), &planned);
    assert_eq!(
        items,
        [
            Drift::AccountsAdded(vec!["new".into()]),
            Drift::AccountsRemoved(vec!["old".into()])
        ]
    );
    assert!(!items[0].blocking() && items[1].blocking());
    let mut changed = saved(&["a:", "old:"]);
    changed.placement = crate::models::Placement::FreeRatioUnbounded;
    changed.data_shards += 1;
    changed.parity_shards += 1;
    changed.native_crypt = !changed.native_crypt;
    changed.shard_size =
        crate::models::shard_size::ShardSize::from_mib(changed.shard_size.mib_ceil() + 1).unwrap();
    assert_eq!(
        drift(&changed, &planned),
        [
            Drift::Placement,
            Drift::Coding,
            Drift::ShardSize,
            Drift::NativeCrypt
        ]
    );
}

#[test]
fn a_mismatch_between_intent_and_plan_is_reported_not_enforced() {
    let mut plan = sample_plan("p");
    plan.counts.relocate = 0;
    let nothing = PlanFacts::from_plan(&plan);
    assert!(intent_mismatch(ChangeIntent::AddKeep, &nothing).is_none());
    assert!(intent_mismatch(ChangeIntent::Unspecified, &nothing).is_none());
    assert!(intent_mismatch(ChangeIntent::Replace, &nothing).is_some());
    assert!(intent_mismatch(ChangeIntent::AddSpread, &nothing).is_some());
    assert!(intent_mismatch(ChangeIntent::Recode, &nothing).is_some());

    let mut replace = sample_plan("p");
    replace.entries[0].detail = Some("1 shard(s) on remotes no longer in the pool: old:".into());
    let replace = PlanFacts::from_plan(&replace);
    assert!(intent_mismatch(ChangeIntent::Replace, &replace).is_none());
    let text = intent_mismatch(ChangeIntent::AddKeep, &replace).unwrap();
    assert!(text.contains("old:"), "{text}");
}

#[test]
fn recommendations_point_back_to_planning_and_never_run_anything() {
    let mut plan = sample_plan("p");
    plan.counts.relocate = 0;
    let nothing = PlanFacts::from_plan(&plan);
    let keep = recommendations(ChangeIntent::AddKeep, &nothing);
    assert!(keep.iter().any(|r| r
        .replan
        .is_some_and(|(_, intent)| intent == ChangeIntent::AddSpread)));

    let mut short = PlanFacts::from_plan(&sample_plan("p"));
    short.short_accounts = vec!["a".into()];
    short.unreachable = vec!["gone:".into()];
    let items = recommendations(ChangeIntent::Replace, &short);
    assert!(items
        .iter()
        .any(|r| r.tone == StatusTone::Error && r.text.contains('a')));
    assert!(items
        .iter()
        .any(|r| r.tone == StatusTone::Warning && r.text.contains("gone:")));

    let mut big = PlanFacts::from_plan(&sample_plan("p"));
    big.logical_move_bytes = Some(big.full_reupload_bytes);
    assert_eq!(big.move_share_percent(), Some(100));
    let items = recommendations(ChangeIntent::AddSpread, &big);
    assert!(items.iter().any(|r| r
        .replan
        .is_some_and(|(_, intent)| intent == ChangeIntent::AddKeep)));
}

fn gate(
    status: &MigrationStatus,
    brief: Option<&Result<PlanBrief, String>>,
    pool: Option<&PoolDefinition>,
    take_over: bool,
) -> ResumeGate {
    resume_gate(&ResumeInput {
        status,
        drive: None,
        resumable: true,
        brief,
        saved: pool,
        pc: "studio",
        now: 1_000_000,
        take_over,
    })
}

fn never_started() -> MigrationStatus {
    let mut status = sample_status("p");
    status.switched = 0;
    status.verified = 0;
    status.pcs.clear();
    status
}

#[test]
fn resume_of_a_never_started_plan_has_the_guards_start_has() {
    let status = never_started();
    assert!(!has_started(&status, None));
    assert!(
        !resume_gate(&ResumeInput {
            resumable: false,
            ..input(&status, None, None)
        })
        .allowed
    );

    let loading = gate(&status, None, None, false);
    assert!(
        !loading.allowed && loading.blocked.is_some(),
        "no facts yet: blocked"
    );

    let plan = sample_plan("p");
    let failed: Result<PlanBrief, String> = Err("offline".into());
    // An absent pool is itself a block. Isolate the journal failure here.
    let gate_failed = gate(&status, Some(&failed), Some(&plan.target), false);
    assert!(!gate_failed.allowed);
    assert!(gate_failed.blocked.unwrap().contains("offline"));

    let ok: Result<PlanBrief, String> = Ok(PlanBrief::from_plan(&plan));
    assert!(!gate(&status, Some(&ok), None, false).allowed);
    assert!(gate(&status, Some(&ok), Some(&plan.target), false).allowed);

    let mut stale_plan = plan.clone();
    stale_plan.target.remotes = vec!["a:".into(), "old:".into()];
    let stale: Result<PlanBrief, String> = Ok(PlanBrief::from_plan(&stale_plan));
    let removed = gate(&status, Some(&stale), Some(&saved(&["a:"])), false);
    assert!(!removed.allowed, "plan would still use a removed account");
    assert!(removed.drift.iter().any(Drift::blocking));

    // A new account only means the plan does not use it.
    let mut added_plan = plan.clone();
    added_plan.target.remotes = vec!["a:".into()];
    let added: Result<PlanBrief, String> = Ok(PlanBrief::from_plan(&added_plan));
    let with_new = gate(&status, Some(&added), Some(&saved(&["a:", "new:"])), false);
    assert!(with_new.allowed && !with_new.needs_ack && !with_new.drift.is_empty());

    let mut over = plan.clone();
    over.quota_ok = Some(false);
    let over: Result<PlanBrief, String> = Ok(PlanBrief::from_plan(&over));
    assert!(!gate(&status, Some(&over), Some(&plan.target), false).allowed);
}

fn input<'a>(
    status: &'a MigrationStatus,
    brief: Option<&'a Result<PlanBrief, String>>,
    pool: Option<&'a PoolDefinition>,
) -> ResumeInput<'a> {
    ResumeInput {
        status,
        drive: None,
        resumable: true,
        brief,
        saved: pool,
        pc: "studio",
        now: 1_000_000,
        take_over: false,
    }
}

#[test]
fn resume_of_a_started_migration_needs_an_acknowledgement_after_a_pool_change() {
    let status = sample_status("p");
    assert!(has_started(&status, None));
    let mut plan = sample_plan("p");
    plan.target.remotes = vec!["a:".into(), "old:".into()];
    let brief: Result<PlanBrief, String> = Ok(PlanBrief::from_plan(&plan));
    let changed = gate(&status, Some(&brief), Some(&saved(&["a:"])), false);
    assert!(changed.allowed, "an in-progress run is never stranded");
    assert!(changed.needs_ack);
    let same = gate(&status, Some(&brief), Some(&plan.target), false);
    assert!(same.allowed && !same.needs_ack);
    // A missing pool or missing plan cannot establish that destinations match.
    assert!(!gate(&status, None, None, false).allowed);
    assert!(!gate(&status, Some(&brief), None, false).allowed);
    assert!(!gate(&status, None, Some(&plan.target), false).allowed);
    let failed = Err("offline".to_owned());
    assert!(!gate(&status, Some(&failed), Some(&plan.target), false).allowed);
}

#[test]
fn another_pcs_recent_work_is_called_out_until_taken_over() {
    let mut status = sample_status("p");
    status.pcs = vec!["laptop".into(), "studio".into()];
    status.last_activity_unix = 1_000_000 - 60;
    let warn = gate(&status, None, None, false);
    assert!(warn
        .notes
        .iter()
        .any(|(tone, text)| *tone == StatusTone::Warning && text.contains("laptop")));
    let taken = gate(&status, None, None, true);
    assert!(!taken
        .notes
        .iter()
        .any(|(tone, _)| *tone == StatusTone::Warning));
    status.pcs = vec!["studio".into()];
    assert!(!gate(&status, None, None, false)
        .notes
        .iter()
        .any(|(tone, _)| *tone == StatusTone::Warning));
    status.pcs = vec!["laptop".into()];
    status.last_activity_unix = 1_000_000 - crate::migration::execute::CLAIM_LEASE_SECONDS - 1;
    assert!(
        !gate(&status, None, None, false)
            .notes
            .iter()
            .any(|(tone, _)| *tone == StatusTone::Warning),
        "expired claims are not a warning"
    );
}

#[test]
fn the_phase_follows_the_journal_and_a_fresh_plan_has_not_run() {
    let mut status = sample_status("p");
    assert_eq!(current_phase(Step::Plan, None, None), Phase::Plan);
    assert_eq!(
        current_phase(Step::Review, Some(&status), None),
        Phase::Copy
    );
    assert_eq!(current_phase(Step::Run, Some(&status), None), Phase::Copy);
    status.complete = true;
    assert_eq!(
        current_phase(Step::Run, Some(&status), None),
        Phase::Cleanup
    );
    let mut drive = sample_drive_status("p");
    drive.ready = true;
    assert_eq!(
        current_phase(Step::Run, Some(&status), Some(&drive)),
        Phase::Adopt
    );
    drive.ready = false;
    assert_eq!(
        current_phase(Step::Run, Some(&status), Some(&drive)),
        Phase::Copy,
        "the drive part still has to run"
    );
    status.abandoned = true;
    assert_eq!(current_phase(Step::Run, Some(&status), None), Phase::Copy);
    assert!(Phase::Cleanup < Phase::Detach);
}

#[test]
fn back_keeps_the_plan_to_compare_and_the_previous_plan_can_be_reviewed_again() {
    let first = sample_plan("family");
    let mut second = sample_plan("family");
    second.migration_id = "b".repeat(32);
    let outcome = |plan| PlanOutcome {
        plan: Ok(plan),
        drive: None,
        speed_note: None,
    };
    let mut form = MigrationForm::default();
    form.select_pool("family");
    form.intent = ChangeIntent::AddKeep;
    form.apply_plan(outcome(first));
    assert_eq!(form.step, Step::Review);
    assert_eq!(form.plan_intent, ChangeIntent::AddKeep);
    assert!(
        form.briefs.get(ID).is_some_and(|brief| brief.is_ok()),
        "the resume checks of a new plan need no cloud read"
    );
    form.back_to_plan_keeping();
    assert_eq!(form.step, Step::Plan);
    assert!(form.plan.is_none() && form.plan_facts.is_none() && form.previous.is_some());

    form.intent = ChangeIntent::AddSpread;
    form.apply_plan(outcome(second));
    assert_eq!(form.plan_intent, ChangeIntent::AddSpread);
    assert_eq!(
        form.previous.as_ref().unwrap().intent,
        ChangeIntent::AddKeep
    );

    form.use_previous_plan();
    assert_eq!(form.step, Step::Review);
    assert_eq!(form.active_id.as_deref(), Some(ID));
    assert_eq!(form.plan_intent, ChangeIntent::AddKeep);
    let kept = form.previous.as_ref().unwrap();
    assert_eq!(kept.plan.migration_id, "b".repeat(32));
    assert_eq!(kept.intent, ChangeIntent::AddSpread);
    assert!(form.review_facts().is_some() && form.active_facts().is_some());

    // Discarding the kept plan forgets it; switching pools forgets everything.
    form.finish_task(Watched::Abandon("b".repeat(32)), Some(JobStatus::Completed));
    assert!(form.previous.is_none());
    assert!(!form.briefs.contains_key(&"b".repeat(32)));
    form.back_to_plan_keeping();
    form.select_pool("other");
    assert!(form.previous.is_none() && form.briefs.is_empty());
}

#[test]
fn account_names_and_leaving_lists_are_read_tolerantly() {
    assert_eq!(account_name(" a-crypt:dir/x "), "a-crypt");
    assert_eq!(account_name("plain"), "plain");
    assert_eq!(
        leaving_accounts("3 shard(s) on remotes no longer in the pool: a:, b:; x"),
        ["a:", "b:"]
    );
    assert!(leaving_accounts("changed wording").is_empty());
}

#[test]
fn new_disk_change_strings_have_translations() {
    for key in [
        "Safe order",
        "What did you change?",
        "Continue this migration",
        "Before you start",
        "Compare with the previous plan",
    ] {
        for language in [Language::Korean, Language::Japanese, Language::Chinese] {
            assert_ne!(tr_in(language, key), key, "{key}");
        }
    }
}
