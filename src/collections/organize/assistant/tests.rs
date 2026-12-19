//! Synthetic CLI and redaction checks; no pool, device, or application config.
use super::*;
use crate::collections::organize::{self, Row};
use clap::Parser;

#[derive(Parser)]
struct Machine {
    #[command(flatten)]
    args: Options,
}

#[derive(Parser)]
struct Local {
    #[command(flatten)]
    args: organize::Options,
}

#[test]
fn machine_grammar_separates_planning_from_redemption() {
    let plan = ["organize", "plan", "--pool", "fixture", "--folder", "Inbox"];
    let parsed = Machine::try_parse_from(plan).unwrap().args;
    assert_eq!(parsed.operation(), "organize.plan");
    assert!(!parsed.mutating());
    assert_eq!(format!("{parsed:?}"), "organize.plan");
    assert!(Machine::try_parse_from(plan.into_iter().chain(["--details"])).is_err());
    assert!(Machine::try_parse_from(["organize", "approve"]).is_err());
    assert!(Machine::try_parse_from(["organize", "apply"]).is_err());
    assert!(
        Machine::try_parse_from(["organize", "apply", "--approval", "private-reference"]).is_err()
    );
    let apply = ["organize", "apply", "--approval-stdin"];
    let parsed = Machine::try_parse_from(apply).unwrap().args;
    assert_eq!(parsed.operation(), "organize.apply");
    assert!(parsed.mutating());
    assert_eq!(format!("{parsed:?}"), "organize.apply");
    for flag in [
        "--pool",
        "--folder",
        "--select",
        "--label",
        "--confirm",
        "--move-to",
        "--approval",
    ] {
        assert!(Machine::try_parse_from(apply.into_iter().chain([flag, "2"])).is_err());
    }
}

#[test]
fn only_a_bounded_local_grant_envelope_is_accepted() {
    let grant = format!("org1_{}", "a".repeat(192));
    let mut value = json!({"schema":"rpool.organize.approval.v1", "approval":grant,"selected":1});
    assert!(parse_grant(&serde_json::to_vec(&value).unwrap()).is_ok());
    value["select"] = json!([2]);
    assert!(parse_grant(&serde_json::to_vec(&value).unwrap()).is_err());
    assert!(parse_grant(&vec![b'0'; 1025]).is_err());
    assert!(parse_grant(br#"["schema","approval",1]"#).is_err());
}

#[test]
fn human_approval_requires_explicit_share_and_selection() {
    let base = [
        "organize",
        "approve",
        "--pool",
        "fixture",
        "--folder",
        "Inbox",
        "--confirm",
        "plan-id",
    ];
    assert!(Local::try_parse_from(base.into_iter().chain(["--select", "1,3"])).is_err());
    assert!(Local::try_parse_from(base.into_iter().chain(["--confirm-share"])).is_err());
    let args = base
        .into_iter()
        .chain(["--select", "1,3", "--confirm-share"]);
    assert!(Machine::try_parse_from(args.clone()).is_err());
    let parsed = Local::try_parse_from(args).unwrap().args;
    assert_eq!(format!("{parsed:?}"), "Organize([private inputs])");
}

#[test]
fn machine_output_is_an_exact_count_whitelist() {
    let plan = Plan {
        id: "private-plan".into(),
        rows: vec![Row {
            number: 49,
            path: "private-path".into(),
            revision: "private-revision".into(),
            size: 808,
            label: Some("private-label".into()),
            destination: None,
            duplicate: true,
        }],
        held: 2,
        already: 3,
        more: 4,
    };
    assert_eq!(
        counts(&plan),
        json!({
            "candidates": 1, "held": 2, "already": 3, "more": 4, "duplicate_candidates": 1
        })
    );
    let outcome = Outcome {
        confirmed: vec![21, 30],
        uncertain: Some(37),
        remaining: vec![49],
        moved: false,
    };
    assert_eq!(
        receipt(&outcome),
        json!({"confirmed": 2, "uncertain": 1, "remaining": 1})
    );
}
