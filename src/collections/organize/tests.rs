//! Synthetic rules and admission cases, no device or pool needed.
use super::*;

fn folder() -> Query {
    Query {
        pool: "fixture".into(),
        folder: "/Inbox".into(),
        ..Query::default()
    }
}

#[test]
fn direct_scope_is_component_bound_and_recursion_is_opt_in() {
    let mut q = rules::checked(&folder()).unwrap();
    assert!(rules::scoped(&q, "Inbox/회의 발표.PPTX"));
    assert!(!rules::scoped(&q, "Inbox2/a.pdf"));
    assert!(!rules::scoped(&q, "Inbox/sub/file.pdf"));
    q.recursive = true;
    assert!(rules::scoped(&q, "Inbox/sub/file.pdf"));
    assert!(!rules::scoped(&q, "Other/Inbox/file.pdf"));
    assert_eq!(rules::automatic("회의 발표.PPTX"), Some("발표자료"));
    assert_eq!(rules::automatic("set.TAR.GZ"), Some("압축파일"));
    assert_eq!(rules::automatic("unknown"), None);
}

#[test]
fn no_roots_sensitive_areas_or_commands() {
    for name in [
        "",
        "/",
        "//outer",
        "../escape",
        "Docs/../unsafe",
        ".settings/work",
        "Backups/Example/restic",
        "Files/.ssh",
        "C:\\data",
        "/Inbox/keys",
        "Folder/개인정보",
        "/Inbox/혼동\u{202e}exe",
    ] {
        assert!(rules::checked(&Query {
            folder: name.into(),
            ..folder()
        })
        .is_err());
    }
    for name in [
        "Inbox/access.key",
        "Inbox/credentials.json",
        "Inbox/~$budget.xlsx",
        "Inbox/secret.pdf",
        "Inbox/._preview.png",
        "Inbox/data.part",
    ] {
        assert!(!rules::safe_path(name));
    }
    assert!(rules::checked(&Query {
        label: Some("회의".into()),
        ..folder()
    })
    .is_err());
    let q = rules::checked(&Query {
        label: Some("회의".into()),
        contains: Some("회의".into()),
        extension: Some(".PDF".into()),
        ..folder()
    })
    .unwrap();
    assert!(rules::matches(&q, "회의자료.PdF"));
    assert!(!rules::matches(&q, "회의자료.txt"));
    assert!(!rules::matches(&q, "자료.pdf"));
}

#[test]
fn no_implicit_all_no_double_selection_no_batch_move() {
    for invalid in [&[][..], &[0], &[3], &[1, 1]] {
        assert!(selection(2, invalid, false).is_err());
    }
    assert_eq!(selection(2, &[2, 1], false).unwrap(), vec![1, 2]);
    assert!(selection(2, &[1, 2], true).is_err());
    assert_eq!(selection(2, &[1], true).unwrap(), vec![1]);
    assert_eq!(consent::validate(&"a".repeat(112)), Err(Problem::Stale));
    assert!(consent::validate("../token").is_err());
}

#[test]
fn cli_requires_explicit_numbers_and_does_not_record_names() {
    use clap::Parser;
    let base = [
        "rpool",
        "organize",
        "apply",
        "--pool",
        "fixture",
        "--folder",
        "private-folder",
        "--confirm",
        "review",
    ];
    assert!(crate::cli::Cli::try_parse_from(base).is_err());
    let cmd = crate::cli::Cli::try_parse_from(base.into_iter().chain(["--select", "1,2"]))
        .unwrap()
        .command
        .unwrap();
    assert!(crate::history::describe_command(&cmd).is_none());
    assert!(!format!("{cmd:?}").contains("private-folder"));
}

#[test]
fn never_send_after_a_stale_row_unknown_result_or_claim_failure() {
    let selected = [1, 3, 5];
    for first_failure in [None, Some(false)] {
        let mut calls = Vec::new();
        let result = dispatch(
            &selected,
            false,
            || Ok(()),
            |n| {
                calls.push(n);
                if n == 1 {
                    Some(true)
                } else {
                    first_failure
                }
            },
        )
        .unwrap();
        assert_eq!(calls, [1, 3]);
        assert_eq!(result.confirmed, [1]);
        assert_eq!(result.uncertain, first_failure.map(|_| 3));
        assert_eq!(
            result.remaining,
            if first_failure.is_none() {
                vec![3, 5]
            } else {
                vec![5]
            }
        );
    }
    assert!(matches!(
        dispatch(&selected, false, || Ok(()), |_| None),
        Err(Problem::Stale)
    ));
    assert!(matches!(
        dispatch(
            &selected,
            false,
            || Err(Problem::Consumed),
            |_| panic!("sent")
        ),
        Err(Problem::Consumed)
    ));
}

#[test]
fn advanced_modes_cannot_be_combined_with_unrelated_actions() {
    for by in [By::Year, By::Project, By::Content] {
        assert!(rules::checked(&Query {
            by,
            extension: Some("md".into()),
            label: Some("Notes".into()),
            ..folder()
        })
        .is_err());
        assert!(rules::checked(&Query {
            by,
            move_to: Some("Other".into()),
            ..folder()
        })
        .is_err());
    }
    assert_eq!(
        rules::checked(&Query {
            by: By::Content,
            ..folder()
        })
        .is_ok(),
        LAB
    );
    assert_eq!(
        rules::checked(&Query {
            move_to: Some("Other".into()),
            ..folder()
        })
        .is_ok(),
        LAB
    );
}
