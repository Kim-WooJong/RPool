use super::orphan_candidate;
use std::path::Path;

#[test]
fn requires_init_parent_exact_adapter_and_both_original_paths() {
    let cache = Path::new("/workspace/cache dir");
    let target = Path::new("/volumes/My Pool");
    let verb = if cfg!(target_os = "macos") { "nfsmount" } else { "mount" };
    let command = format!("/opt/tools/rclone {verb} :webdav: /volumes/My Pool --vfs-cache-mode full --vfs-write-back 60s --cache-dir /workspace/cache dir --rc --rc-addr 127.0.0.1:34567");
    assert!(orphan_candidate(1, &command, cache, target));
    for parent in [0, 2, std::process::id(), u32::MAX] {
        assert!(!orphan_candidate(parent, &command, cache, target));
    }
    assert!(!orphan_candidate(1, &command, cache, Path::new("/volumes/My")));
    assert!(!orphan_candidate(1, &command, Path::new("/workspace/cache"), target));
    assert!(!orphan_candidate(1, &command.replace("rclone", "wrapper"), cache, target));
    assert!(!orphan_candidate(1, &command.replace("--rc-addr", "--other"), cache, target));
}
