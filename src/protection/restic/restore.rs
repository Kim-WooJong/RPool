//! Exact-ID plaintext recovery. Only portable directories and ordinary files
//! are eligible. Keep failed staging outputs and never merge into a destination.
use super::{checkpoint, process::Step, report, session::Session, Data, Problem};
use crate::backup::transfer::{self, Tree};
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Relative path to None for a directory, Some(length) for a regular file.
pub(super) type Layout = BTreeMap<String, Option<u64>>;

/// Parse all `ls --json` rows, requiring a header for this exact ID, each
/// parent once, and unambiguous, portable names. No symlinks or device nodes.
fn parse_layout(bytes: &[u8], id: &str) -> Result<Layout, Problem> {
    #[derive(Deserialize)]
    struct Header {
        message_type: String,
        id: String,
    }
    #[derive(Deserialize)]
    struct Node {
        message_type: String,
        path: String,
        name: String,
        #[serde(rename = "type")]
        kind: String,
        size: Option<u64>,
        #[serde(default)]
        mode: u32,
    }
    let mut lines = bytes
        .split(|b| *b == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|line| !line.is_empty());
    let header: Header = serde_json::from_slice(lines.next().ok_or(Problem::Output)?)
        .map_err(|_| Problem::Output)?;
    if header.message_type != "snapshot" || header.id != id || !report::object_id(id) {
        return Err(Problem::Output);
    }
    let mut layout = Layout::new();
    let mut folded = BTreeSet::new();
    for line in lines {
        if layout.len() >= 100_000 {
            return Err(Problem::Limit);
        }
        let node: Node = serde_json::from_slice(line).map_err(|_| Problem::Output)?;
        let relative = node.path.strip_prefix('/').ok_or(Problem::Path)?;
        let name = relative.rsplit('/').next().ok_or(Problem::Path)?;
        // FileMode Setuid/Setgid from Go's os.FileMode, not POSIX stat bits.
        if node.message_type != "node"
            || name != node.name
            || relative.is_empty()
            || relative.contains('\\')
            || relative.split('/').count() > 64
            || relative.split('/').any(|p| matches!(p, "" | "." | ".."))
            || node.mode & ((1 << 23) | (1 << 22)) != 0
            || !folded.insert(relative.to_lowercase())
        {
            return Err(Problem::Path);
        }
        crate::mount::namespace::valid_path(relative).map_err(|_| Problem::Path)?;
        let size = match (node.kind.as_str(), node.size) {
            ("dir", None) => None,
            ("file", Some(n)) => Some(n),
            _ => return Err(Problem::Path),
        };
        layout.insert(relative.to_owned(), size);
    }
    if layout.is_empty() {
        return Err(Problem::Incomplete);
    }
    for path in layout.keys() {
        if let Some((parent, _)) = path.rsplit_once('/') {
            if layout.get(parent) != Some(&None) {
                return Err(Problem::Path);
            }
        }
    }
    Ok(layout)
}

/// Only the external restic reader resolves IDs to names; no filename is fed
/// back to it as a command option.
pub(super) fn snapshot_layout(s: &Session<'_>, id: &str) -> Result<Layout, Problem> {
    let bytes = s.step(Step::Nodes(id))?;
    parse_layout(&bytes.0, id)
}

/// Compare all path, type and length information. `restore --verify` separately
/// checks the actual bytes against the snapshot contents.
fn matches(layout: &Layout, tree: &Tree) -> bool {
    layout.len() == tree.len()
        && tree
            .iter()
            .all(|(p, entry)| layout.get(p) == Some(&entry.as_ref().map(|(size, _)| *size)))
}

/// The JSON summary precedes verification, so `process` must have checked
/// process exit and both pipes first. Missing zero counters are normal.
fn restore_summary(bytes: &[u8], expected: u64) -> Result<(), Problem> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Summary {
        total_bytes: u64,
        bytes_restored: u64,
        bytes_skipped: u64,
        files_skipped: u64,
        files_deleted: u64,
    }
    let x: Summary =
        serde_json::from_slice(report::summary(bytes)?).map_err(|_| Problem::Output)?;
    if x.bytes_skipped != 0
        || x.files_skipped != 0
        || x.files_deleted != 0
        || x.total_bytes != expected
        || x.bytes_restored != expected
    {
        return Err(Problem::Incomplete);
    }
    Ok(())
}

/// Publish a verified child on one volume, atomically refusing existing names.
/// Device and parent handles are pinned. There is no fallback to ordinary rename.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn finalize(
    parent: &LocalRoot,
    stage: &LocalRoot,
    from: &str,
    to: &str,
) -> Result<(), Problem> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    let src = CString::new(from).map_err(|_| Problem::Path)?;
    let dst = CString::new(to).map_err(|_| Problem::Path)?;
    let fd = parent.directory().as_raw_fd();
    parent.check_path().map_err(|_| Problem::PartialRestore)?;
    stage.check_path().map_err(|_| Problem::PartialRestore)?;
    let expected = identity(stage.directory()).map_err(|_| Problem::PartialRestore)?;
    #[cfg(target_os = "macos")]
    // SAFETY: both names are checked, lifetime-bound single components under
    // the same open parent. RENAME_EXCL refuses an existing destination.
    let rc = unsafe { libc::renameatx_np(fd, src.as_ptr(), fd, dst.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(target_os = "linux")]
    // SAFETY: this is the Linux renameat2 ABI, with pinned parent and valid C strings.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            fd,
            src.as_ptr(),
            fd,
            dst.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc != 0 {
        return Err(Problem::PartialRestore);
    }
    parent
        .directory()
        .sync_all()
        .map_err(|_| Problem::Unconfirmed)?;
    let installed = safe::child(parent, to).map_err(|_| Problem::Unconfirmed)?;
    if identity(installed.directory()).map_err(|_| Problem::Unconfirmed)? != expected {
        return Err(Problem::Unconfirmed);
    }
    Ok(())
}

/// No unqualified rename path on unsupported platforms.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(super) fn finalize(_: &LocalRoot, _: &LocalRoot, _: &str, _: &str) -> Result<(), Problem> {
    Err(Problem::Disabled)
}

/// Restore a trusted exact recovery point. Never touch a pre-existing target,
/// follow a restored link or launch a restored program.
pub(super) fn restore(s: &Session<'_>, id: &str, to: &Path) -> Result<Data, Problem> {
    if !report::object_id(id) {
        return Err(Problem::Consent);
    }
    let parent = s.selection.unused_output(to)?;
    let leaf = to
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(Problem::Path)?;
    let _lock = s.exclusive()?;
    if !s.ids()?.iter().any(|x| x == id) {
        return Err(Problem::Consent);
    }
    let expected = snapshot_layout(s, id)?;
    let files = expected.values().flatten().count() as u64;
    let bytes = expected
        .values()
        .flatten()
        .try_fold(0u64, |sum, n| sum.checked_add(*n))
        .ok_or(Problem::Limit)?;
    s.stable()?;
    // Check the uncompressed layout, not the smaller encrypted repository.
    // Past create_child, even a space error can leave a partial destination.
    parent.check_path().map_err(|_| Problem::Path)?;
    transfer::space::Demand::from_sizes(expected.values().copied())
        .and_then(|need| need.check(&parent))
        .map_err(Problem::Space)?;
    let pending = format!("rpool-incomplete-{}", crate::monitor::registry::new_id());
    let stage = parent.create_child(&pending).map_err(|_| Problem::Path)?;
    let verify = || -> Result<(), Problem> {
        safe::owner_only(stage.directory(), true).map_err(|_| Problem::Path)?;
        let result = s.step(Step::Restore(id, stage.path()))?;
        restore_summary(&result.0, bytes)?;
        stage.check_path().map_err(|_| Problem::Path)?;
        safe::owner_only(stage.directory(), true).map_err(|_| Problem::Path)?;
        let actual = transfer::scan(&stage, s.cancel).map_err(|_| Problem::Incomplete)?;
        if !matches(&expected, &actual) {
            return Err(Problem::Incomplete);
        }
        s.stable()?;
        checkpoint(s.cancel)
    };
    verify().map_err(|_| Problem::PartialRestore)?;
    finalize(&parent, &stage, &pending, leaf)?;
    Ok(Data::Restored {
        snapshot: id.to_owned(),
        files,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_links_missing_parents_and_duplicate_names() {
        let id = "a".repeat(64);
        let head = format!("{{\"message_type\":\"snapshot\",\"id\":\"{id}\"}}\n");
        let file = r#"{"message_type":"node","path":"/x","name":"x","type":"file","size":0}"#;
        assert!(parse_layout(format!("{head}{file}").as_bytes(), &id).is_ok());
        for n in [
            file.replace("file", "symlink"),
            file.replace("/x", "/a/x"),
            format!("{file}\n{file}"),
            file.replace("/x", "/../x"),
        ] {
            assert!(parse_layout(format!("{head}{n}").as_bytes(), &id).is_err());
        }
    }
}
