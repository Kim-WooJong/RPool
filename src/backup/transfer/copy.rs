//! Materialize a checked encrypted inventory into a caller-owned private stage.
//! Never use links to the live generation, merge a tree or replace a file.
use super::{checkpoint, local, scan, space, LocalRoot, Tree};
use crate::drive_history::export_local::identity;
use crate::mount::offline::inspection as safe;
use anyhow::{ensure, Context, Result};
use std::io::Write;
use std::sync::atomic::AtomicBool;

/// Maximum logical bytes between probes, including across file boundaries.
const BYTE_INTERVAL: usize = 64 * 1024 * 1024;
/// Also probe on metadata-heavy trees, even when no bytes are written.
const ENTRY_INTERVAL: u64 = 256;

/// The caller keeps the schedule and repository locked and is responsible for
/// validating the restic layout and publishing the enclosing bundle atomically.
pub(crate) fn copy_verified(
    source: &LocalRoot,
    destination: &LocalRoot,
    expected: &Tree,
    cancel: &AtomicBool,
) -> Result<()> {
    checkpoint(Some(cancel))?;
    source.check_path()?;
    destination.check_path()?;
    safe::owner_only(destination.directory(), true)?;
    ensure!(
        !expected.is_empty()
            && identity(source.directory())? != identity(destination.directory())?
            && !destination.path().starts_with(source.path())
            && !source.path().starts_with(destination.path())
            && std::fs::read_dir(destination.path())?.next().is_none(),
        "invalid or occupied freeze stage"
    );
    // A physical alias placing the stage inside the source changes the live
    // inventory and is rejected before a single destination file is created.
    ensure!(scan(source, cancel)? == *expected, "live inventory changed");
    let original_bytes = expected
        .values()
        .flatten()
        .try_fold(0u64, |sum, (len, _)| sum.checked_add(*len))
        .context("freeze inventory size overflow")?;
    let original_entries = u64::try_from(expected.len())?;
    let mut remaining_bytes = original_bytes;
    let mut remaining_entries = original_entries;
    let mut until_probe = BYTE_INTERVAL;
    let probe = |bytes, entries| space::progress(destination, bytes, entries, original_bytes);
    checkpoint(Some(cancel))?;
    probe(remaining_bytes, remaining_entries)?;
    local::walk(source, |name, file| {
        checkpoint(Some(cancel))?;
        let want = expected.get(name).context("unexpected input")?;
        let (parent, leaf) = name.rsplit_once('/').unwrap_or(("", name));
        let mut dir = None;
        if !parent.is_empty() {
            for part in parent.split('/') {
                ensure!(!matches!(part, "" | "." | ".."), "invalid component");
                let child = safe::child(dir.as_ref().unwrap_or(destination), part)?;
                safe::owner_only(child.directory(), true)?;
                dir = Some(child);
            }
        }
        let target = dir.as_ref().unwrap_or(destination);
        match (file, want) {
            (None, None) => {
                let child = target.create_child(leaf)?;
                safe::owner_only(child.directory(), true)?;
                child.directory().sync_all()?;
            }
            (Some(file), Some(expected_file)) => {
                target.install_new(leaf, |out| {
                    let seen = local::capture_chunks(file, Some(cancel), |mut chunk| {
                        while !chunk.is_empty() {
                            let n = chunk.len().min(until_probe);
                            let next = remaining_bytes
                                .checked_sub(n as u64)
                                .context("source exceeded freeze inventory")?;
                            out.write_all(&chunk[..n])?;
                            remaining_bytes = next;
                            chunk = &chunk[n..];
                            until_probe -= n;
                            if until_probe == 0 {
                                probe(remaining_bytes, remaining_entries)?;
                                until_probe = BYTE_INTERVAL;
                            }
                        }
                        Ok(())
                    })?;
                    out.sync_all()?;
                    ensure!(&seen == expected_file, "source changed during freeze");
                    Ok(())
                })?;
                let installed = safe::file(target, leaf)?.context("missing frozen file")?;
                safe::owner_only(&installed, false)?;
            }
            _ => anyhow::bail!("changed source type"),
        }
        target.directory().sync_all()?;
        remaining_entries = remaining_entries
            .checked_sub(1)
            .context("unexpected freeze entry")?;
        if (original_entries - remaining_entries).is_multiple_of(ENTRY_INTERVAL) {
            probe(remaining_bytes, remaining_entries)?;
            until_probe = BYTE_INTERVAL;
        }
        Ok(())
    })?;
    ensure!(
        remaining_entries == 0 && remaining_bytes == 0,
        "incomplete frozen tree"
    );
    ensure!(
        scan(destination, cancel)? == *expected,
        "frozen copy did not verify"
    );
    ensure!(
        scan(source, cancel)? == *expected,
        "changed live repository"
    );
    source.check_path()?;
    destination.check_path()?;
    destination.directory().sync_all()?;
    probe(remaining_bytes, remaining_entries)?;
    checkpoint(Some(cancel))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn copy_requires_fresh_content_an_empty_stage_and_independent_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = LocalRoot::open(temp.path())?;
        let live = parent.create_child("live")?;
        let stage = parent.create_child("stage")?;
        let cancel = AtomicBool::new(false);
        let input = live.path().join("config");
        fs::write(&input, b"first")?;
        live.create_child("empty")?;
        let expected = scan(&live, &cancel)?;
        fs::write(&input, b"other")?;
        assert!(copy_verified(&live, &stage, &expected, &cancel).is_err());
        assert!(fs::read_dir(stage.path())?.next().is_none());
        fs::write(&input, b"first")?;
        assert!(copy_verified(&live, &stage, &expected, &AtomicBool::new(true)).is_err());
        copy_verified(&live, &stage, &expected, &cancel)?;
        let copy = stage.path().join("config");
        let copied = fs::metadata(&copy)?;
        assert_eq!(copied.nlink(), 1);
        assert_ne!(copied.ino(), fs::metadata(&input)?.ino());
        assert!(stage.path().join("empty").is_dir());
        assert!(copy_verified(&live, &stage, &expected, &cancel).is_err());
        fs::write(input, b"later")?;
        assert_eq!(fs::read(copy)?, b"first");
        Ok(())
    }
}
