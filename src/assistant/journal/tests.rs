use super::*;
use std::fs;
use std::path::PathBuf;

const ID: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "0123456789abcdef0123456789abcdee";

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let temp =
        tempfile::tempdir_in(crate::drive_history::export_local::user_temp_dir().unwrap()).unwrap();
    let profile = temp.path().canonicalize().unwrap();
    (temp, profile)
}

#[test]
fn status_and_invalid_input_never_initialize_the_journal() {
    let (_temp, profile) = fixture();
    assert_eq!(
        status_at(&profile, ID).unwrap(),
        json!({"state":"not_found"})
    );
    for id in [
        "",
        "..",
        &ID[..31],
        &ID.to_uppercase(),
        &format!("{ID}0"),
        "0123456789abcdef0123456789abcde/",
        "0123456789abcdef0123456789abcdeg",
    ] {
        assert!(status_at(&profile, id).is_err());
        assert!(Attempt::begin_at(&profile, id, "write").is_err());
    }
    for op in ["", "A", "foo/bar", "two words", "a\nb", "é"] {
        assert!(Attempt::begin_at(&profile, ID, op).is_err());
    }
    assert!(label(&"a".repeat(65)).is_err());
    assert!(label(&"a".repeat(64)).is_ok());
    assert!(label("a.2_b-c").is_ok());
    assert_eq!(fs::read_dir(profile).unwrap().count(), 0);
}

#[test]
fn new_job_id_cannot_spend_a_consumed_preview() {
    let (_temp, profile) = fixture();
    let first = Attempt::begin_at(&profile, ID, "backup.create").unwrap();
    disk::reserve_preview(&profile, "test review").unwrap();
    drop(first);
    let _other = Attempt::begin_at(&profile, OTHER, "backup.create").unwrap();
    assert!(disk::reserve_preview(&profile, "test review").is_err());
    disk::reserve_preview(&profile, "new review").unwrap();
}

#[test]
fn lost_reply_recovers_only_terminal_protocol_fields() {
    let (_temp, profile) = fixture();
    let attempt = Attempt::begin_at(&profile, ID, "files.write").unwrap();
    assert_eq!(
        status_at(&profile, ID).unwrap(),
        json!({"state":"in_progress", "operation":"files.write"})
    );
    assert!(Attempt::begin_at(&profile, ID, "delete").is_err());
    assert_eq!(
        status_at(&profile, OTHER).unwrap(),
        json!({"state":"not_found"})
    );
    attempt
        .finish("failed", "remote_error", "check-first")
        .unwrap();
    let expected = json!({"state":"finished", "operation":"files.write",
        "outcome":"failed", "code":"remote_error", "retry":"check-first"});
    assert_eq!(status_at(&profile, ID).unwrap(), expected);
    assert!(Attempt::begin_at(&profile, ID, "files.write").is_err());
    assert_eq!(status_at(&profile, ID).unwrap(), expected);
}

#[test]
fn abandoned_attempt_and_concurrent_readers_are_not_active() {
    let (_temp, profile) = fixture();
    drop(Attempt::begin_at(&profile, ID, "upload").unwrap());
    let dir = disk::lookup(&profile, ID).unwrap().unwrap();
    let reader = disk::file(&dir, OWNER).unwrap().unwrap();
    reader.try_lock_shared().unwrap();
    assert_eq!(
        status_at(&profile, ID).unwrap(),
        json!({"state":"unknown", "operation":"upload"})
    );
    assert!(Attempt::begin_at(&profile, ID, "upload").is_err());
    let attempt = Attempt::begin_at(&profile, OTHER, "upload").unwrap();
    assert!(attempt.finish("ok", "", "never").is_err());
    assert_eq!(status_at(&profile, OTHER).unwrap()["state"], "unknown");
}

#[test]
fn concurrent_initializers_have_exactly_one_winner() {
    let (_temp, profile) = fixture();
    let ready = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let start = || {
            ready.wait();
            Attempt::begin_at(&profile, ID, "create").is_ok()
        };
        let worker = scope.spawn(start);
        assert_ne!(start(), worker.join().unwrap());
    });
    assert_eq!(status_at(&profile, ID).unwrap()["state"], "unknown");
}

#[test]
fn missing_or_empty_start_is_not_evidence_but_still_fences_replay() {
    let (_temp, profile) = fixture();
    let dir = disk::claim(&profile, ID).unwrap();
    assert!(status_at(&profile, ID).is_err());
    disk::publish(&dir, OWNER, b"").unwrap();
    assert!(status_at(&profile, ID).is_err());
    disk::publish(&dir, START, b"").unwrap();
    assert!(status_at(&profile, ID).is_err());
    assert!(Attempt::begin_at(&profile, ID, "create").is_err());
}

#[test]
fn malformed_terminal_evidence_is_never_ignored_or_overwritten() {
    for record in [
        String::new(),
        "x".repeat(294),
        format!("{OTHER}\nwrite\nok\ndone\nnever\n"),
        format!("{ID}\nother\nok\ndone\nnever\n"),
        format!("{ID}\nwrite\nok\n\nnever\n"),
        format!("{ID}\nwrite\nok\ndone\nnever"),
        format!("{ID}\nwrite\nok\ndone\nnever\nextra\n"),
        format!("{ID}\nwrite\nok\nuser/path\nnever\n"),
    ] {
        let (_temp, profile) = fixture();
        let attempt = Attempt::begin_at(&profile, ID, "write").unwrap();
        disk::publish(&attempt.dir, FINISH, record.as_bytes()).unwrap();
        assert!(attempt.finish("ok", "done", "never").is_err());
        assert!(status_at(&profile, ID).is_err());
        assert!(Attempt::begin_at(&profile, ID, "write").is_err());
        assert_eq!(
            fs::read(profile.join(disk::SCOPE).join(ID).join(FINISH)).unwrap(),
            record.as_bytes()
        );
    }
}

#[test]
fn hardlinked_receipt_is_refused() {
    let (_temp, profile) = fixture();
    drop(Attempt::begin_at(&profile, ID, "write").unwrap());
    fs::hard_link(
        profile.join(disk::SCOPE).join(ID).join(START),
        profile.join("alias"),
    )
    .unwrap();
    assert!(status_at(&profile, ID).is_err());
    assert!(Attempt::begin_at(&profile, ID, "write").is_err());
}

#[cfg(unix)]
#[test]
fn symlink_ancestors_and_public_journal_are_refused() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let (_temp, profile) = fixture();
    let alias = profile.join("alias");
    symlink(&profile, &alias).unwrap();
    let real = profile.join("profile");
    fs::create_dir(&real).unwrap();
    assert!(Attempt::begin_at(&alias.join("profile"), ID, "write").is_err());
    assert!(!real.join(disk::SCOPE).exists());
    drop(Attempt::begin_at(&real, ID, "write").unwrap());
    fs::set_permissions(real.join(disk::SCOPE), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(status_at(&real, ID).is_err());
    assert!(Attempt::begin_at(&real, OTHER, "write").is_err());
}
