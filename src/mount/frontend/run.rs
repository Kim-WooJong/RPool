//! Lifecycle of a native mount: mount, periodic background sync, stop file,
//! unmount. Cloud sync never gates the frontend's acknowledgements.
use super::super::fs_core::FsCore;
use super::super::lifecycle::StopControl;
use super::super::virtual_drive::VirtualDrive;
use crate::cli::Frontend;
use crate::prelude::*;
use std::time::Duration;

/// A mounted native filesystem.
pub(super) trait NativeMount {
    /// `false` once the OS unmounted it (for example `fusermount -u`).
    fn alive(&self) -> bool;
    /// Unmount and wait for in-flight operations to finish.
    fn stop(self: Box<Self>) -> Result<()>;
}

#[allow(unused_variables, reason = "each frontend exists on one OS")]
/// Mounts `core` with the requested native frontend; errors for frontends unavailable on this OS.
fn start(
    frontend: Frontend,
    core: Arc<FsCore>,
    mountpoint: &Path,
    volume: &str,
    read_only: bool,
    login_mount: bool,
) -> Result<Box<dyn NativeMount>> {
    if login_mount {
        crate::login_mount::ensure_free_target(mountpoint)?;
    }
    match frontend {
        Frontend::Dav | Frontend::Auto => bail!("not a native frontend"),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Frontend::Fuse => super::fuse::mount(core, mountpoint, volume, read_only, login_mount),
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        Frontend::Fuse => bail!("the FUSE frontend is available on Linux and macOS (macFUSE) only"),
        #[cfg(all(windows, feature = "winfsp"))]
        Frontend::Winfsp => super::winfsp::mount(core, mountpoint, read_only),
        #[cfg(not(all(windows, feature = "winfsp")))]
        Frontend::Winfsp => bail!(
            "the WinFsp frontend needs a Windows build with the `winfsp` feature (on by default) and WinFsp installed"
        ),
    }
}

/// Context marking an error from mounting a native frontend, before anything
/// was mounted (`--frontend auto` may then use WebDAV).
#[derive(Debug)]
struct NativeStartFailed;
impl std::fmt::Display for NativeStartFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("native frontend could not mount")
    }
}

/// Whether `error` came from a native frontend failing to mount, so that
/// nothing of it is left. An unanswered macFUSE attempt may still complete
/// and is not such a failure: the process must end instead of mounting WebDAV.
pub(crate) fn native_start_failed(error: &anyhow::Error) -> bool {
    #[cfg(target_os = "macos")]
    if error
        .downcast_ref::<super::fuse::macfuse::MountAbandoned>()
        .is_some()
    {
        return false;
    }
    error.downcast_ref::<NativeStartFailed>().is_some()
}

/// Parameters of [`run_native`], built by `virtual_drive::run`.
pub(crate) struct NativeRun<'a> {
    /// Native frontend to mount (FUSE or WinFsp).
    pub(crate) frontend: Frontend,
    /// Where to mount.
    pub(crate) mountpoint: &'a Path,
    /// Volume name shown by the OS where the frontend supports one (macOS).
    pub(crate) volume_name: &'a str,
    /// Serve without writes; only the periodic metadata pull runs.
    pub(crate) read_only: bool,
    /// Do not reclaim an occupied target when attaching after desktop login.
    pub(crate) login_mount: bool,
    /// Background maintenance interval.
    pub(crate) interval: Duration,
    /// Stop request and cancellation of the session.
    pub(crate) stop: &'a StopControl,
    /// Refreshes and publishes capacity (passed to `Maintenance::poll`).
    pub(crate) report: Arc<dyn Fn() + Send + Sync>,
    /// Registry identity of this run, not a drive letter that can be reused.
    pub(crate) registry_id: Option<&'a str>,
}

/// Mounts a native frontend over `drive`, runs background maintenance until a stop request
/// or external unmount, then unmounts and joins the workers. Mount errors are tagged
/// [`NativeStartFailed`] so `--frontend auto` can fall back to WebDAV.
pub(crate) fn run_native(drive: Arc<VirtualDrive>, run: NativeRun<'_>) -> Result<()> {
    // Backstop for future callers, deliberately outside NativeStartFailed.
    anyhow::ensure!(!run.frontend.blocks_mac_write(run.read_only), "Writable macFUSE disabled: a failed copy can publish an empty file");
    let core = Arc::new(FsCore::new(drive.clone()).map_err(|e| anyhow!("{e}"))?);
    let mount = start(
        run.frontend,
        core.clone(),
        run.mountpoint,
        run.volume_name,
        run.read_only,
        run.login_mount,
    )
    .context(NativeStartFailed)?;
    println!(
        "Native {:?} filesystem mounted at {} (read_only={}). fsync/close is the local durability point; cloud replication is asynchronous.",
        run.frontend,
        run.mountpoint.display(),
        run.read_only
    );
    let mut maintenance = super::super::maintenance::Maintenance::new(run.interval);
    let copy_ready = if !run.read_only {
        run.registry_id.and_then(|id| {
            match crate::drive_history::drop_import::Ready::register(&drive.root, id) {
                Ok(ready) => {
                    maintenance.enable_local_copy(core, id.to_owned());
                    Some(ready)
                }
                Err(error) => {
                    eprintln!("Drive file drop is unavailable: {error:#}");
                    None
                }
            }
        })
    } else {
        None
    };
    let outcome: Result<()> = (|| loop {
        if run.stop.requested() {
            return Ok(());
        }
        if !mount.alive() {
            // An eject (Finder, `umount`) ends the session cleanly and is a
            // normal stop; a session that failed reports its error from
            // `stop` below.
            println!("The drive was unmounted outside RPool (for example ejected in Finder), so this mount stops. Local data is retained; mount again to continue.");
            return Ok(());
        }
        if run.read_only {
            maintenance.poll_pull(&drive, &run.stop.flag)?;
        } else {
            maintenance.poll(&drive, &run.report, &run.stop.flag)?;
        }
        std::thread::sleep(Duration::from_millis(250));
    })();
    drop(copy_ready);
    run.stop.cancel();
    println!("Unmounting native filesystem; pending local data will be retained");
    let stopped = mount.stop();
    let joined = maintenance.join(&drive);
    stopped?;
    joined?;
    println!("Native mount stopped; pending spool/cache/history retained. Cloud replication was not drained.");
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_mount_start_failures_are_marked() {
        let start = anyhow!("macFUSE mount failed").context(NativeStartFailed);
        assert!(native_start_failed(&start));
        assert!(native_start_failed(&start.context("outer")));
        assert!(!native_start_failed(&anyhow!(
            "FUSE unmount failed; state retained"
        )));
        #[cfg(target_os = "macos")]
        assert!(!native_start_failed(
            &anyhow!("no answer")
                .context(super::super::fuse::macfuse::MountAbandoned)
                .context(NativeStartFailed)
        ));
    }
}
