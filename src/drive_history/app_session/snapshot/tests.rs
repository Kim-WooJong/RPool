//! Private temporary directories and fake dispatch only. No worker, network or OS opener.
use super::*;
use std::fs;
use std::io::Write;

const NAME: &str = "notes.txt";
const DATA: &[u8] = b"one private copy";

fn armed(parent: &tempfile::TempDir) -> Result<Slot> {
    let mut slot = Slot::new(&LocalRoot::open(parent.path())?, NAME)?;
    slot.arm()?;
    Ok(slot)
}

fn publish(slot: &Slot, gate: &File) -> Result<open_copy::Receipt> {
    let receipt = open_copy::Receipt {
        hash: blake3::hash(DATA).to_hex().to_string(),
        size: DATA.len() as u64,
    };
    open_copy::install(
        &slot.anchor,
        NAME,
        gate,
        &AtomicBool::new(false),
        &receipt,
        |file| Ok(file.write_all(DATA)?),
    )?;
    Ok(receipt)
}

fn answer(value: serde_json::Value) -> request::CopyWait {
    request::CopyWait::Answer(request::Response {
        id: "a".into(),
        ok: true,
        value,
        error: None,
        notes: vec![],
    })
}

#[test]
fn confirmed_slot_contains_only_the_copy_and_is_removed_on_drop() -> Result<()> {
    let parent = tempfile::tempdir()?;
    let mut slot = armed(&parent)?;
    let dir = slot.anchor.path().to_owned();
    let receipt = publish(&slot, &open_copy::regular(&slot.anchor, open_copy::GATE)?)?;
    assert_eq!(
        slot.confirm(answer(serde_json::to_value(&receipt)?))?,
        receipt
    );
    slot.pin = Some(slot.pin()?);
    assert_eq!(fs::read_dir(&dir)?.count(), 1);
    assert_eq!(fs::read(dir.join(NAME))?, DATA);
    drop(slot);
    assert!(!dir.exists());
    Ok(())
}

#[test]
fn unconfirmed_or_bad_receipt_removes_only_the_installed_copy() -> Result<()> {
    let parent = tempfile::tempdir()?;
    for response in [
        request::CopyWait::Unknown {
            may_read_staging: true,
            answer: parent.path().join("absent"),
        },
        answer(serde_json::Value::Null),
        answer(serde_json::json!({"size": DATA.len(), "hash": "a".repeat(64)})),
    ] {
        let mut slot = armed(&parent)?;
        let dir = slot.anchor.path().to_path_buf();
        publish(&slot, &open_copy::regular(&slot.anchor, open_copy::GATE)?)?;
        assert_eq!(fs::read(dir.join(NAME))?, DATA);
        fs::write(dir.join("other"), b"untouched")?;
        assert!(slot.confirm(response).is_err());
        drop(slot);
        assert!(!dir.join(NAME).exists());
        assert_eq!(fs::read(dir.join("other"))?, b"untouched");
        assert_eq!(fs::read_dir(dir)?.count(), 1);
    }
    Ok(())
}

#[test]
fn late_claim_with_an_open_gate_cannot_publish_after_revocation() -> Result<()> {
    let parent = tempfile::tempdir()?;
    let mut slot = armed(&parent)?;
    let worker_gate = open_copy::regular(&slot.anchor, open_copy::GATE)?;
    assert!(slot.confirm(request::CopyWait::Withdrawn).is_err());
    assert!(publish(&slot, &worker_gate).is_err());
    assert!(!slot.anchor.path().join(NAME).exists());
    assert!(!slot.anchor.path().join(open_copy::PROOF).exists());
    Ok(())
}

#[test]
fn no_clobber_failure_never_removes_an_existing_name() -> Result<()> {
    let parent = tempfile::tempdir()?;
    let mut slot = armed(&parent)?;
    let path = slot.anchor.path().join(NAME);
    fs::write(&path, b"other file")?;
    assert!(publish(&slot, &open_copy::regular(&slot.anchor, open_copy::GATE)?).is_err());
    assert!(slot.confirm(request::CopyWait::Withdrawn).is_err());
    drop(slot);
    assert_eq!(fs::read(path)?, b"other file");
    Ok(())
}

#[test]
fn replacement_is_neither_dispatched_nor_removed() -> Result<()> {
    let parent = tempfile::tempdir()?;
    let copy = Prepared::for_test(parent.path(), NAME, DATA, |_, _, _, _, _| {
        panic!("dispatched")
    })?;
    let path = copy.staged_path();
    fs::rename(&path, path.with_extension("saved"))?;
    fs::write(&path, DATA)?;
    assert!(copy.hand_off(launch::Kind::Document).is_err());
    assert_eq!(fs::read(&path)?, DATA);
    assert_eq!(fs::read(path.with_extension("saved"))?, DATA);
    Ok(())
}

#[test]
fn preserve_only_after_dispatch_was_attempted() -> Result<()> {
    let parent = tempfile::tempdir()?;
    for dispatch in [false, true] {
        let mut copy = Prepared::for_test(parent.path(), NAME, DATA, |_, _, _, _, _| {
            bail!("ambiguous")
        })?;
        let path = copy.staged_path();
        if !dispatch {
            copy.opener = None;
        }
        assert!(copy.hand_off(launch::Kind::Document).is_err());
        assert_eq!(path.exists(), dispatch);
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn unix_preflight_failure_is_not_dispatch() -> Result<()> {
    let parent = tempfile::tempdir()?;
    let mut copy = Prepared::for_test(parent.path(), "bad.pdf", DATA, |_, _, _, _, _| panic!())?;
    let path = copy.staged_path();
    // The Unix launch module compiles only the recording dispatcher in tests.
    assert!(launch::launch_tracked(
        copy.slot.anchor.path(),
        &copy.slot.name,
        &copy.receipt.hash,
        copy.receipt.size,
        launch::Kind::Document,
        copy.slot.installed.unwrap(),
        &mut copy.slot.dispatched
    )
    .is_err());
    assert!(!copy.slot.dispatched);
    drop(copy);
    assert!(!path.exists());
    Ok(())
}
