//! Synthetic only: no home directory, credentials, repository or network.
use super::{
    super::delivery,
    record::{self, Selection},
    *,
};
use clap::Parser;

const KEY: [u8; 32] = [0x87; 32];

/// Synthetic canonical R3 ticket, including its *unkeyed* transcription check.
fn selection() -> Selection {
    let pool = "Lab-01".to_owned();
    let snapshot = "a".repeat(64);
    let archive = format!(
        "bki-v1-r3-{}-0000000000000001-{}",
        "1".repeat(32),
        "2".repeat(32)
    );
    let body = format!(
        "r3v1_{archive}_{}_{}_{}_{}_{}",
        delivery::binding(&snapshot),
        blake3::hash(pool.as_bytes()).to_hex(),
        "3".repeat(64),
        "4".repeat(64),
        "5".repeat(64),
    );
    let ticket = format!("{body}_{}", blake3::hash(body.as_bytes()).to_hex());
    Selection {
        pool,
        snapshot,
        archive,
        ticket,
    }
}

#[test]
fn portable_round_trip_and_mac_rejects_every_single_byte_change() {
    let (mut bytes, sealed) = record::encode(selection(), &KEY).unwrap();
    let opened = record::decode(&bytes, &KEY).unwrap();
    assert_eq!(sealed.pool, opened.pool);
    assert_eq!(sealed.snapshot, opened.snapshot);
    assert_eq!(sealed.archive, opened.archive);
    assert_eq!(sealed.ticket, opened.ticket);
    assert!(record::decode(&bytes, &[0x88; 32]).is_err());
    for i in 0..bytes.len() {
        bytes[i] ^= 1;
        assert!(record::decode(&bytes, &KEY).is_err(), "byte {i}");
        bytes[i] ^= 1;
    }
    assert!(record::decode(&bytes[..bytes.len() - 1], &KEY).is_err());
    assert!(record::decode(&[0; record::MAX_BYTES + 1], &KEY).is_err());
}

#[test]
fn wrong_pool_snapshot_archive_or_ticket_cannot_be_sealed() {
    let mut input = selection();
    input.pool.make_ascii_lowercase();
    assert!(record::encode(input, &KEY).is_err());
    for id in [
        "latest".into(),
        "a".repeat(63),
        "A".repeat(64),
        "b".repeat(64),
        "0".repeat(64),
    ] {
        let mut input = selection();
        input.snapshot = id;
        assert!(record::encode(input, &KEY).is_err());
    }
    let mut input = selection();
    input.archive = input.archive.replace(&"2".repeat(32), &"9".repeat(32));
    assert!(record::encode(input, &KEY).is_err());
    let mut input = selection();
    input.ticket.push('x');
    assert!(record::encode(input, &KEY).is_err());
}

#[test]
fn valid_mac_never_bypasses_version_or_ticket_binding() {
    for version in [1, 2] {
        let mut input = selection();
        if version == 1 {
            input.snapshot = "b".repeat(64);
        }
        let body =
            serde_json::to_vec(&("RPool restic recovery selection", version, &input)).unwrap();
        let tag = blake3::keyed_hash(&KEY, &body).to_hex();
        let bytes = format!(
            r#"{{"version":{version},"selection":{},"mac":"{tag}"}}"#,
            serde_json::to_string(&input).unwrap()
        );
        assert!(record::decode(bytes.as_bytes(), &KEY).is_err());
    }
}

#[test]
fn canonical_schema_forbids_extensions_duplicates_and_trailing_whitespace() {
    let (bytes, _) = record::encode(selection(), &KEY).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    for bad in [
        text.replacen('{', r#"{"version":1,"#, 1),
        text.replacen('{', r#"{"settings":{},"#, 1),
        text.replace(r#""pool":"#, r#""password_file":"ignored","pool":"#),
        text.replace("Lab-01", r#"\u004cab-01"#),
        format!("{text}\n"),
    ] {
        assert_ne!(bad, text);
        assert!(record::decode(bad.as_bytes(), &KEY).is_err());
    }
}

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    options: Options,
}

#[test]
fn inspect_has_no_write_flags_or_debug_disclosure() {
    let args = [
        "recovery",
        "inspect",
        "--record",
        "/private/record",
        "--key-file",
        "/private/key",
    ];
    let cli = Cli::try_parse_from(args).unwrap();
    assert_eq!(
        format!("{:?}", cli.options),
        "RecoveryOptions([private inputs])"
    );
    assert!(Cli::try_parse_from(args.into_iter().chain(["--confirm-seal"])).is_err());
    if !POOL_WRITES {
        assert!(matches!(
            open_record(Path::new(""), Path::new("")),
            Err(Problem::Disabled)
        ));
        let result = run(cli.options, "");
        assert_eq!(
            result.unwrap_err().downcast_ref::<Problem>(),
            Some(&Problem::Disabled)
        );
    }
}

#[test]
fn write_confirmations_are_required_and_not_interchangeable() {
    let local = [
        "--record",
        "/record",
        "--key-file",
        "/key",
        "--repo",
        "/repo",
        "--executable",
        "/bin/restic",
        "--sha256",
        "digest",
        "--password-file",
        "/pw",
        "--confirm-idle",
    ];
    for (command, path, right, wrong) in [
        (
            "recover-repository",
            "--sftp-routes",
            "--confirm-recover",
            "--confirm-restore",
        ),
        (
            "restore-files",
            "--to",
            "--confirm-restore",
            "--confirm-recover",
        ),
    ] {
        let args = ["recovery", command, path, "/path"]
            .into_iter()
            .chain(local);
        assert!(Cli::try_parse_from(args.clone()).is_err());
        assert!(Cli::try_parse_from(args.clone().chain([wrong, "id"])).is_err());
        assert!(Cli::try_parse_from(args.chain([right, "id"])).is_ok());
    }
}
