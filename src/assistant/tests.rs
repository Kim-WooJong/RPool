//! Pure wire admission tests. They do not open a real profile or a backend.
use super::*;

#[test]
fn no_accidental_activation_and_no_ambient_dispatch() {
    for words in [
        vec!["rpool"],
        vec!["rpool", "backup", "assistant"],
        vec!["rpool", "--rclone", "assistant", "gui"],
        vec!["rpool", "put", "assistant"],
    ] {
        assert!(arguments(&words.into_iter().map(OsString::from).collect::<Vec<_>>()).is_none());
    }
    for words in [
        vec!["rpool", "assistant", "capabilities"],
        vec!["rpool", "--rclone", "some tool", "assistant", "doctor"],
        vec!["rpool", "--rclone=tool", "assistant", "status", "0011"],
    ] {
        let rest = arguments(&words.into_iter().map(OsString::from).collect::<Vec<_>>()).unwrap();
        assert!(Args::try_parse_from(rest).is_ok());
    }
    for forbidden in ["gui", "mount", "scrub", "repair", "shell", "run-due"] {
        assert!(Args::try_parse_from(["rpool assistant", forbidden]).is_err());
    }
}

#[test]
fn anonymous_or_invalid_changing_request_never_reaches_the_profile() {
    let create = [
        "rpool assistant",
        "backup",
        "--pool",
        "example",
        "--name",
        "fixture",
        "create",
        "private-file",
    ];
    let args = Args::try_parse_from(create).unwrap();
    assert!(args.action.mutating());
    let rejected = dispatch(args);
    assert_eq!(rejected.outcome, "approval_required");
    assert_eq!(rejected.code, "job_id_required");
    for id in ["", "bad/path", "user@example.invalid", "ABCD", "aabbccdd"] {
        assert!(!valid_id(id));
        let args = Args::try_parse_from(create.into_iter().chain(["--job-id", id])).unwrap();
        assert_eq!(dispatch(args).outcome, "usage");
    }
    assert!(valid_id(&"a".repeat(32)));
}

#[test]
fn verdicts_are_machine_readable_and_unknown_never_authorizes_replay() {
    let cases = [
        (Reply::ok(json!({"files":2})), 0),
        (Reply::usage(), 2),
        (Reply::error("unavailable", "inspect"), 10),
        (Reply::partial("unfinished", Value::Null), 11),
        (Reply::unknown("lost_response", Value::Null), 12),
        (Reply::approval("review_required"), 13),
    ];
    for (reply, expected) in cases {
        let wire = reply.envelope("fixture", None);
        assert_eq!(wire["schema"], "rpool.assistant.v1");
        assert_eq!(wire["exit_code"], expected);
        assert!(!wire.to_string().contains('\n'));
        if matches!(expected, 11 | 12) {
            assert_eq!(wire["retry"], "verify_first");
        }
    }
}

#[test]
fn build_flags_never_claim_provider_qualification() {
    let caps = capabilities().data;
    assert_eq!(
        caps["backup"]["strict_routes"],
        crate::backup::STRICT_ROUTES
    );
    assert_eq!(caps["backup"]["routes_qualified"], false);
    assert_eq!(caps["backup"]["unattended"], false);
    assert_eq!(caps["organize"]["moves"], false);
    if cfg!(windows) {
        assert!(!crate::backup::STRICT_SCHEDULES);
    }
}
