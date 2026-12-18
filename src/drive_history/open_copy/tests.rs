use super::*;

#[test]
fn cancellation_stops_the_next_archive_chunk_without_retry() -> Result<()> {
    let mut file = tempfile::tempfile()?;
    let cancel = AtomicBool::new(false);
    let mut checked = CheckedWriter {
        file: &mut file,
        cancel: &cancel,
    };
    checked.write_all(b"first")?;
    cancel.store(true, Ordering::Release);
    assert!(checked.write_all(b"second").is_err());
    assert_eq!(file.metadata()?.len(), 5);
    Ok(())
}

#[test]
fn slot_cancellation_and_worker_stop_are_independent() -> Result<()> {
    let gate = tempfile::tempfile()?;
    gate.set_len(1)?;
    let stopped = AtomicBool::new(false);
    active(&gate, &stopped)?;
    gate.set_len(0)?;
    assert!(active(&gate, &stopped).is_err());
    assert!(!stopped.load(Ordering::Acquire));
    gate.set_len(1)?;
    stopped.store(true, Ordering::Release);
    assert!(active(&gate, &stopped).is_err());
    Ok(())
}

#[test]
fn zero_and_oversize_snapshots_are_not_eligible() {
    let kind = launch::Kind::Document;
    let max = 8_u64 << 30;
    assert!(!launch::valid_size(kind, 0));
    assert!(launch::valid_size(kind, 1));
    assert!(launch::valid_size(kind, max));
    assert!(!launch::valid_size(kind, max + 1));
}
