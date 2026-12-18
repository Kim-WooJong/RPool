//! Synthetic contract fixtures only. No external tool, storage or credential.
use super::*;
use clap::Parser;
use serde_json::json;

#[path = "real_tool.rs"]
mod real_tool;

#[test]
fn local_command_bypasses_pool_history_and_requires_an_action() {
    let argv = [
        "rpool",
        "protection",
        "restic",
        "--confirm-idle",
        "--executable",
        "/tool/restic",
        "--sha256",
        "abcd",
        "--repo",
        "/local/store",
        "--password-file",
        "/private/path",
    ];
    assert!(crate::cli::Cli::try_parse_from(argv).is_err());
    for denied in [
        "init", "restore", "unlock", "forget", "prune", "backup", "copy", "repair",
    ] {
        assert!(crate::cli::Cli::try_parse_from(argv.into_iter().chain([denied])).is_err());
    }
    let cli =
        crate::cli::Cli::try_parse_from(argv.into_iter().chain(["preview", "--source", "/docs"]))
            .unwrap();
    let command = cli.command.unwrap();
    assert!(matches!(&command, crate::cli::Commands::Protection(p) if p.is_local_restic()));
    assert!(crate::history::describe_command(&command).is_none());
    assert!(!format!("{command:?}").contains("/private/path"));
}

#[test]
fn version_and_empty_inventory_are_not_inferred_from_empty_output() {
    assert!(report::version(br#"{"message_type":"version","version":"0.20.0"}"#).is_ok());
    assert!(report::version(br#"{"message_type":"version","version":"0.20.0-dev"}"#).is_err());
    assert!(
        matches!(report::decode(&Action::Snapshots, b"[]"), Ok(Data::Snapshots { entries }) if entries.is_empty())
    );
    for bad in ["", "null", "[", "[] junk", "[{\"id\":\"abc\"}]"] {
        assert!(report::decode(&Action::Snapshots, bad.as_bytes()).is_err());
    }
}

#[test]
fn inventory_uses_full_ids_and_offset_time_without_untrusted_names() {
    let older = json!({"id":"a".repeat(64),"time":"2026-01-01T10:00:00+09:00","hostname":"withheld","paths":["/withheld"]});
    let newer = json!({"id":"b".repeat(64),"time":"2026-01-01T02:00:00.125Z","tags":["withheld"]});
    let bytes = serde_json::to_vec(&[&older, &newer]).unwrap();
    let data = report::decode(&Action::Snapshots, &bytes).unwrap();
    assert!(matches!(&data, Data::Snapshots {entries} if entries[0].id=="b".repeat(64)));
    assert!(!serde_json::to_string(&Report::new(data))
        .unwrap()
        .contains("withheld"));
    assert!(report::decode(
        &Action::Snapshots,
        &serde_json::to_vec(&[&older, &older]).unwrap()
    )
    .is_err());
}

#[test]
fn simulated_snapshot_id_is_never_a_saved_snapshot() {
    let action = Action::Preview {
        source: "/docs".into(),
    };
    let mut summary = json!({"message_type":"summary","dry_run":true,"files_new":1,"files_changed":2,"files_unmodified":4,"total_files_processed":7,"total_bytes_processed":512,"data_added":200,"data_added_packed":150,"snapshot_id":"a".repeat(64)});
    let bytes = format!("{{\"message_type\":\"status\"}}\n{summary}\n");
    let data = report::decode(&action, bytes.as_bytes()).unwrap();
    let text = serde_json::to_string(&Report::new(data)).unwrap();
    assert!(text.contains("preview") && !text.contains("snapshot_id"));
    for bad in [
        format!("{summary}\n{summary}"),
        format!("{summary}\n{{"),
        format!("{{\"message_type\":\"status\",\"error_count\":1}}\n{summary}"),
    ] {
        assert!(report::decode(&action, bad.as_bytes()).is_err());
    }
    summary["dry_run"] = json!(false);
    assert!(report::decode(&action, summary.to_string().as_bytes()).is_err());
    summary["dry_run"] = json!(true);
    summary["total_files_processed"] = json!(5);
    assert!(report::decode(&action, summary.to_string().as_bytes()).is_err());
}

#[test]
fn full_check_does_not_accept_a_damaged_or_incomplete_summary() {
    let action = Action::Check { read_data: true };
    let ok = json!({"message_type":"summary","num_errors":0,"broken_packs":null,"suggest_repair_index":false,"suggest_prune":true});
    assert!(matches!(
        report::decode(&action, ok.to_string().as_bytes()),
        Ok(Data::Check {
            read_data: true,
            suggest_prune: true
        })
    ));
    for (field, value) in [
        ("num_errors", json!(1)),
        ("broken_packs", json!(["broken"])),
        ("suggest_repair_index", json!(true)),
    ] {
        let mut bad = ok.clone();
        bad[field] = value;
        assert!(report::decode(&action, bad.to_string().as_bytes()).is_err());
    }
    assert!(report::decode(&action, br#"{"message_type":"summary","num_errors":0}"#).is_err());
}
