//! Confirmed move sent only to the native mount behind the shown listing.
use super::{drop_import, ops::Op, request};
use crate::monitor::registry;
use crate::mount::namespace::valid_path;
use crate::pool::browse_local::MountedStamp;
use crate::prelude::*;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct MoveRequest {
    pub(crate) mount_id: String,
    pub(crate) generation: u64,
    pub(crate) from: String,
    pub(crate) to: String,
}

pub(crate) fn move_entry(pool: &str, stamp: &MountedStamp, from: &str, to: &str) -> Result<()> {
    valid_path(from)?;
    valid_path(to)?;
    anyhow::ensure!(from != to, "choose a different destination");
    let mount = drop_import::mounted(pool)?;
    let workspace = &super::app_session::channel(&mount)?;
    anyhow::ensure!(
        stamp.matches(&mount),
        "the drive listing changed; refresh and review the move again"
    );
    anyhow::ensure!(
        stamp.matches(&mount) && drop_import::mounted(pool)? == mount,
        "the drive or mount session changed; refresh and review the move again"
    );
    let op = Op::ExplorerMove(MoveRequest {
        mount_id: mount.id.clone(),
        generation: stamp.generation,
        from: from.into(),
        to: to.into(),
    });
    let id = request::send(workspace, &mount.pool, &op)?;
    match request::wait_for_receipt(workspace, &id, Duration::from_secs(300), mount.frontend == "explorer", || {
        let alive = registry::pid_alive(mount.pid);
        (
            alive && drop_import::ready_file(workspace, &mount.id).is_file(),
            alive,
        )
    }) {
        request::CopyWait::Answer(answer) if answer.ok => Ok(()),
        request::CopyWait::Answer(answer) => {
            bail!("{}", answer.error.unwrap_or_else(|| "move failed".into()))
        }
        request::CopyWait::Withdrawn => bail!("the mount did not accept the move; nothing changed"),
        request::CopyWait::Unknown { .. } => {
            bail!("move {id} has no confirmed result; refresh before retrying")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::fs_core::FsCore;
    use crate::mount::namespace::Namespace;
    use crate::mount::virtual_drive::fixture;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn explorer_move_ipc_requires_the_confirmed_session_and_applies_only_once() {
        let root = tempfile::tempdir().unwrap();
        let drive = Arc::new(fixture(root.path()));
        let core = Arc::new(FsCore::new(drive.clone()).unwrap());
        core.mkdir("source").unwrap();
        let generation = Namespace::load_existing(root.path()).unwrap().generation;
        let movement = |id: &str| {
            Op::ExplorerMove(MoveRequest {
                mount_id: id.into(),
                generation,
                from: "source".into(),
                to: "moved".into(),
            })
        };
        let stopped = AtomicBool::new(false);
        let native = (core.clone(), "right-session".into());
        let serve = |op: &Op, native| {
            let id = request::send(root.path(), "test", op).unwrap();
            super::super::dispatch::serve_mount_with_copy(&drive, native, &stopped).unwrap();
            match request::wait_copy(root.path(), &id, Duration::from_secs(1), || (true, true)) {
                request::CopyWait::Answer(answer) => answer.ok,
                _ => panic!("test must get a confirmed answer"),
            }
        };
        assert!(!serve(&movement("wrong-session"), Some(&native)));
        assert!(!serve(&movement("right-session"), None));
        assert!(core.lookup("source").unwrap().directory);
        assert!(serve(&movement("right-session"), Some(&native)));
        assert!(!serve(&movement("right-session"), Some(&native)));
        assert!(core.lookup("source").is_err());
        assert!(core.lookup("moved").unwrap().directory);
        assert_eq!(
            Namespace::load_existing(root.path()).unwrap().generation,
            generation + 1
        );
    }
}
