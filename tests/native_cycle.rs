//! Native WinFsp release qualification, not a command for an operator's pool.
//! The pure checks also run on other platforms. No live OS volume in unit tests.
use anyhow::{ensure, Result};
use serde_json::Value;

#[cfg(all(windows, feature = "winfsp"))]
#[path = "native_cycle/windows.rs"]
mod windows;

// WinFsp uppercases an open node's name on case-insensitive volumes when
// the callback supplies no normalized name (src/sys/create.c). Use invariant
// fixture leaves so the *entire* NT path can still be compared verbatim.
fn fixture_names(pool: &str) -> (String, String) {
    let tag = pool.to_ascii_uppercase();
    (format!("{tag}.PROOF"), format!("{tag}-한글 파일-🌿.BIN"))
}

#[test]
fn fixture_leaves_survive_winfsp_upcase_without_folding_the_verified_path() {
    let (proof, data) = fixture_names("rpool-native-aB3xY7");
    assert_eq!(proof, "RPOOL-NATIVE-AB3XY7.PROOF");
    assert_eq!(data, "RPOOL-NATIVE-AB3XY7-한글 파일-🌿.BIN");
    for name in [proof, data] {
        assert_eq!(name, name.to_uppercase());
        assert!(!name.contains(['/', '\\', ':']));
    }
}

/// Never select the usual RPool letter. A missing baseline is not an empty PC.
fn candidate(mask: u32, absent: impl Fn(u8) -> bool) -> Option<u8> {
    if mask == 0 {
        return None;
    }
    (b'D'..=b'Z')
        .rev()
        .find(|&c| c != b'R' && (mask & (1 << (c - b'A'))) == 0 && absent(c))
}

/// Match the private registry, the worker's live report and the exact stop
/// binding. A volume label, filesystem type or live PID alone is insufficient.
struct Expected<'a> {
    pid: u32,
    pool: &'a str,
    workspace: &'a str,
    letter: &'a str,
    control: &'a str,
}

impl Expected<'_> {
    fn matches(&self, entry: &Value, net: &Value, now: u64) -> bool {
        let Some(id) = entry["id"].as_str() else {
            return false;
        };
        let Some(updated) = net["updated_unix"].as_u64() else {
            return false;
        };
        entry["pid"] == self.pid
            && entry["frontend"] == "winfsp"
            && id.len() == 32
            && id.bytes().all(|x| x.is_ascii_hexdigit())
            && entry["pool"] == self.pool
            && entry["workspace"] == self.workspace
            && entry["mountpoint"] == self.letter
            && net["pool"] == self.pool
            && net["version"] == 1
            && net["publication"]["mount_id"] == id
            && net["publication"]["control_key"] == self.control
            && entry["started_unix"]
                .as_u64()
                .is_some_and(|start| start <= updated)
            && now.checked_sub(updated).is_some_and(|age| age < 8)
    }
}

fn quiescent(net: &Value) -> bool {
    let backlog = &net["publication"]["unpublished"];
    net["queue"]["pending_files"] == 0
        && net["queue"]["pending_bytes"] == 0
        && backlog["file_changes"] == 0
        && backlog["folder_changes"] == 0
        && net["remotes"].as_array().is_some_and(|rs| {
            rs.len() == 1
                && rs.iter().all(|r| {
                    r["active_uploads"] == 0 && r["active_downloads"] == 0 && r["failed_ops"] == 0
                })
        })
}

/// Use the same checks for the synthetic filesystem and the driver run.
fn expect_bytes(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() == bytes.len() as u64,
        "file type or length changed"
    );
    ensure!(std::fs::read(path)? == bytes, "byte mismatch");
    Ok(())
}

#[test]
fn occupied_unknown_and_reserved_letters_never_selected() {
    assert_eq!(candidate(0, |_| true), None);
    assert_eq!(candidate(u32::MAX, |_| true), None);
    assert_eq!(candidate(4, |c| c == b'R'), None);
    assert_eq!(candidate(4 | (1 << 25), |c| c != b'Y'), Some(b'X'));
}

#[test]
fn stale_wrong_worker_or_unpublished_receipt_fails() {
    use serde_json::json;
    let e = Expected {
        pid: 7,
        pool: "proof",
        workspace: "w",
        letter: "X:",
        control: "binding",
    };
    let id = "abc01234012345670123456701234567";
    let entry = json!({"pid":7,"frontend":"winfsp","pool":"proof","workspace":"w","mountpoint":"X:","started_unix":10,"id":id});
    let mut n = json!({"pool":"proof","updated_unix":11,"version":1,"queue":{"pending_files":0,"pending_bytes":0},"remotes":[{"active_uploads":0,"active_downloads":0,"failed_ops":0}],"publication":{"mount_id":id,"control_key":"binding","unpublished":{"file_changes":0,"folder_changes":0}}});
    assert!(e.matches(&entry, &n, 12) && quiescent(&n));
    for field in [
        "pid",
        "frontend",
        "pool",
        "workspace",
        "mountpoint",
        "started_unix",
        "id",
    ] {
        let mut bad = entry.clone();
        bad[field] = Value::Null;
        assert!(!e.matches(&bad, &n, 12));
    }
    assert!(!e.matches(&entry, &n, 19));
    n["publication"]["unpublished"]["file_changes"] = json!(1);
    assert!(!quiescent(&n));
    n["publication"]["control_key"] = json!("different");
    assert!(!e.matches(&entry, &n, 12));
}

#[test]
fn local_byte_oracle_checks_overwrite_tail_and_unicode() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let name = temp.path().join("한글 파일-🌿.bin");
    std::fs::write(&name, b"data-leftover")?;
    assert!(expect_bytes(&name, b"data").is_err());
    std::fs::write(&name, b"data")?;
    expect_bytes(&name, b"data")?;
    assert!(expect_bytes(&name, b"DATA").is_err());
    Ok(())
}
