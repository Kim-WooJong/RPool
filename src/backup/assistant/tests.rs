use super::*;
use clap::Parser;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    options: Options,
}

fn parse(tail: &[&str]) -> Result<Options, clap::Error> {
    let head = ["backup", "--pool", "p", "--name", "photos"];
    Cli::try_parse_from(head.into_iter().chain(tail.iter().copied())).map(|cli| cli.options)
}

#[test]
fn mutations_are_never_classified_as_observations() {
    for (words, op) in [
        (&["create", "src", "--confirm", "t"][..], "backup.create"),
        (
            &["resume", "src", "--expect-snapshot", "id"],
            "backup.resume",
        ),
        (
            &["restore", "id", "--to", "dst", "--confirm", "id"],
            "backup.restore",
        ),
    ] {
        let options = parse(words).unwrap();
        assert_eq!(options.operation(), op);
        assert!(options.mutating());
    }
    for words in [
        &["status"][..],
        &["list"],
        &["preview", "src"],
        &["verify", "latest"],
        &["retention-preview"],
    ] {
        assert!(!parse(words).unwrap().mutating());
    }
    assert!(parse(&["resume", "src"]).is_err());
    assert!(parse(&["run-due", "src"]).is_err());
    assert!(parse(&["restore", "id", "--to", "dst", "--overwrite"]).is_err());
}

#[test]
fn current_journal_status_is_not_remote_proof_and_exposes_no_private_fields() {
    let absent = review::status_data(None);
    assert_eq!(absent["state"], "no_evidence");
    assert!(absent["snapshot"].is_null());
    let mut state = run::State {
        version: 2,
        id: "selected-id".into(),
        source_identity: (123, 456),
        policy: "sensitive".into(),
        tree_hash: "private".into(),
        entries: Default::default(),
        completed: false,
        reused_files: 0,
        transfer: None,
    };
    assert_eq!(review::status_data(Some(&state))["state"], "unfinished");
    state.completed = true;
    assert_eq!(
        review::status_data(Some(&state)),
        json!({"state":"completed", "snapshot":"selected-id",
        "journal_version":2, "scope":"local_journal", "remote_verified":false})
    );
}
