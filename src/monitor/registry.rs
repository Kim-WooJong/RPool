//! `<config>/mounts/<id>.json`: one [`MountEntry`] per running mount process.
use super::files::write_json_atomic;
use super::model::{MountEntry, MountProcessIdentity, REGISTRY_DIR};
use std::path::{Path, PathBuf};

/// `<app config dir>/mounts`, where running mounts register.
pub(crate) fn registry_dir() -> anyhow::Result<PathBuf> {
    Ok(crate::config::app_config_dir()?.join(REGISTRY_DIR))
}

/// Random 16-byte id in hex.
pub(crate) fn new_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // Still unique per process and moment; ids only name registry files.
        let seed = format!("{}-{:?}", std::process::id(), std::time::SystemTime::now());
        bytes.copy_from_slice(&blake3::hash(seed.as_bytes()).as_bytes()[..16]);
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Registry ids are 1-64 hex characters (they become file names).
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Writes `entry` and returns its file.
pub(crate) fn register(dir: &Path, entry: &MountEntry) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(valid_id(&entry.id), "invalid mount registry id");
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.json", entry.id));
    write_json_atomic(&path, entry)?;
    Ok(path)
}

/// Whether `pid` may still run. An unprovable answer counts as alive, so a
/// live mount is never unregistered by mistake.
pub(crate) fn pid_alive(pid: u32) -> bool {
    pid != 0 && crate::mount::adapter::process_alive(pid).unwrap_or(true)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Presence {
    Confirmed,
    /// Query failed or an older record lacks an exact process token.
    Unverified,
    Exited,
    /// Not the original mount process. Keep the record for diagnosis.
    #[cfg(any(windows, test))]
    ReusedPid,
}

pub(super) fn own_process_identity() -> Option<MountProcessIdentity> {
    #[cfg(windows)]
    if let super::process_identity::Probe::Observed(identity, _) =
        super::process_identity::probe(std::process::id())
    {
        return Some(identity);
    }
    None
}

/// Registry-only observation. Lifecycle and workspace locks retain their PID checks.
pub(crate) fn presence(entry: &MountEntry) -> Presence {
    #[cfg(windows)]
    {
        use super::process_identity::{self, Probe};
        match process_identity::probe(entry.pid) {
            Probe::Exited => Presence::Exited,
            Probe::Unavailable => Presence::Unverified,
            Probe::Observed(identity, resembles) => process_identity::classify(
                entry.process_identity.as_ref(),
                entry.started_unix,
                &identity,
                resembles,
            ),
        }
    }
    #[cfg(not(windows))]
    {
        if entry.pid == 0 {
            return Presence::Exited;
        }
        match crate::mount::adapter::process_alive(entry.pid) {
            Ok(true) => Presence::Confirmed,
            Ok(false) => Presence::Exited,
            Err(_) => Presence::Unverified,
        }
    }
}

/// Possibly running registrations. Do not discard unverifiable reservations.
pub(crate) fn list(dir: &Path, observe: impl Fn(&MountEntry) -> Presence) -> Vec<MountEntry> {
    list_inner(dir, observe, true)
}

/// The same conservative list without changing the registry.
pub(crate) fn list_read_only(
    dir: &Path,
    observe: impl Fn(&MountEntry) -> Presence,
) -> Vec<MountEntry> {
    list_inner(dir, observe, false)
}

fn list_inner(
    dir: &Path,
    observe: impl Fn(&MountEntry) -> Presence,
    prune: bool,
) -> Vec<MountEntry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut mounts = Vec::new();
    for file in entries.flatten() {
        let path = file.path();
        let name = file.file_name();
        let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
            continue;
        };
        if !valid_id(id) {
            continue;
        }
        let Some(entry) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<MountEntry>(&bytes).ok())
        else {
            continue;
        };
        match observe(&entry) {
            Presence::Confirmed | Presence::Unverified => mounts.push(entry),
            Presence::Exited if prune => {
                let _ = std::fs::remove_file(&path);
            }
            _ => {}
        }
    }
    mounts.sort_by(|a, b| (&a.pool, &a.mountpoint, &a.id).cmp(&(&b.pool, &b.mountpoint, &b.id)));
    mounts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, pool: &str, pid: u32) -> MountEntry {
        MountEntry {
            id: id.into(),
            pool: pool.into(),
            workspace: "/w".into(),
            mountpoint: format!("/mnt/{pool}"),
            frontend: "dav".into(),
            pid,
            started_unix: 1,
            process_identity: None,
        }
    }

    #[test]
    fn lists_alive_sorted_and_deletes_stale_entries() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("mounts");
        assert!(list(&dir, |_| Presence::Confirmed).is_empty());
        let stale = register(&dir, &entry("aa", "zeta", 7)).unwrap();
        register(&dir, &entry("bb", "beta", 8)).unwrap();
        register(&dir, &entry("cc", "alpha", 9)).unwrap();
        std::fs::write(dir.join("dd.json"), b"{bad").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let mounts = list(&dir, |e| {
            if e.pid == 7 {
                Presence::Exited
            } else {
                Presence::Confirmed
            }
        });
        let pools: Vec<_> = mounts.iter().map(|m| m.pool.as_str()).collect();
        assert_eq!(pools, ["alpha", "beta"]);
        assert!(!stale.exists());
        assert!(dir.join("dd.json").exists() && dir.join("notes.txt").exists());
        assert!(register(&dir, &entry("../x", "p", 1)).is_err());
    }

    #[test]
    fn reused_pid_is_hidden_but_record_and_unknown_reservation_remain() {
        let root = tempfile::tempdir().unwrap();
        let stale = register(root.path(), &entry("aa", "P", 7)).unwrap();
        let unknown = register(root.path(), &entry("bb", "P", 8)).unwrap();
        let observe = |e: &MountEntry| {
            if e.pid == 7 {
                Presence::ReusedPid
            } else {
                Presence::Unverified
            }
        };
        let listed = list(root.path(), observe);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "bb");
        assert_eq!(list_read_only(root.path(), observe), listed);
        assert!(stale.exists() && unknown.exists());
    }

    #[test]
    fn ids_are_random_hex_and_own_pid_is_alive() {
        let (a, b) = (new_id(), new_id());
        assert!(valid_id(&a) && a.len() == 32 && a != b);
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(0));
    }
}
