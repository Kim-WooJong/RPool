//! A GUI-owned workspace process, not an OS mount. The stdin pipe is both the
//! source of the session id and the lifetime of the worker, including startup.
use super::fs_core::FsCore;
use super::lifecycle::StopControl;
use super::maintenance::Maintenance;
use super::virtual_drive::VirtualDrive;
use crate::drive_history::export_local::{user_temp_dir, LocalRoot};
use anyhow::{anyhow, ensure, Context, Result};
use std::fs;
use std::io::{self, IsTerminal, Read};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) struct Session {
    control: LocalRoot,
    workspace: LocalRoot,
    id: String,
    stop: StopControl,
    _signals: super::shutdown_signal::Finished,
}

impl Session {
    pub(super) fn start(path: &Path, workspace: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "app control directory must be absolute");
        ensure!(!io::stdin().is_terminal(), "expected an app session pipe");
        let mut bytes = [0_u8; 64];
        io::stdin()
            .lock()
            .read_exact(&mut bytes)
            .context("missing app session handshake")?;
        ensure!(
            bytes
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)),
            "invalid app session handshake"
        );
        let id = std::str::from_utf8(&bytes)?.to_owned();
        let signals = super::shutdown_signal::install();
        let stop = StopControl::new(None)?;
        let cancelled = stop.flag.clone();
        // Any next byte, EOF or error cancels storage operations too. This
        // process-only reader owns no workspace resources. Never wait for the
        // parent to close its pipe on a startup error or a shutdown signal.
        std::thread::Builder::new()
            .name("app-parent".into())
            .spawn(move || {
                let _ = io::stdin().lock().read(&mut [0]);
                cancelled.store(true, Ordering::Release);
            })?;

        let temp = LocalRoot::open(&user_temp_dir()?)?;
        ensure!(
            path.parent() == Some(temp.path()) && real_entry(path)?.is_some_and(|m| m.is_dir()),
            "expected a local app control directory"
        );
        let control = LocalRoot::open(path)?;
        ensure!(
            control.path() == path && fs::read_dir(control.path())?.next().is_none(),
            "expected a fresh private app control directory"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = control.directory().metadata()?;
            // SAFETY: geteuid takes no arguments and retains no memory.
            let uid = unsafe { libc::geteuid() };
            ensure!(
                metadata.uid() == uid && metadata.mode() & 0o077 == 0,
                "app control directory must be private to this user"
            );
        }
        // The GUI chooses an existing local directory, empty for a new drive.
        // Pin it separately from the transient control root for the whole run.
        ensure!(
            real_entry(workspace)?.is_some_and(|m| m.is_dir()),
            "expected an existing workspace directory"
        );
        let workspace = LocalRoot::open(workspace)?;
        ensure!(
            !workspace.path().starts_with(control.path())
                && !control.path().starts_with(workspace.path()),
            "app control directory must be separate from the workspace"
        );
        Ok(Self {
            control,
            workspace,
            id,
            stop,
            _signals: signals,
        })
    }

    /// Under the transition lock. In particular, never use preflight_virtual
    /// (which can stop an orphan) or freeze, replay or discard a DAV cache.
    fn preflight(&self, read_only: bool) -> Result<()> {
        self.check_startup()?;
        let workspace = self.workspace.path();
        ensure!(
            !read_only || workspace.join("virtual.json").try_exists()?,
            "read-only access requires an existing workspace binding"
        );
        for name in [".rpool", "spool", "clean-cache", "anchor"] {
            if let Some(meta) = real_entry(&workspace.join(name))? {
                ensure!(meta.is_dir(), "unexpected workspace directory: {name}");
            }
        }
        for name in [
            "virtual.json",
            "virtual.lock",
            "namespace.json",
            "pool-worker.json",
        ] {
            if let Some(meta) = real_entry(&workspace.join(name))? {
                ensure!(meta.is_file(), "unexpected workspace file: {name}");
            }
        }
        super::adapter::preflight_login(workspace)?;
        super::cache_recovery::ensure_vfs_cache_clean(&workspace.join("vfs-cache"))?;
        // The regular opener resumes interrupted, confirmed cancellations by
        // deleting their spool. Leave that recovery to a normal mount as well.
        for name in ["recovered-native-cache", ".rpool/pending-cancellations"] {
            let path = workspace.join(name);
            if let Some(meta) = real_entry(&path)? {
                ensure!(
                    meta.is_dir() && fs::read_dir(&path)?.next().is_none(),
                    "workspace recovery required before opening in the app: {name}"
                );
            }
        }
        Ok(())
    }

    fn check_startup(&self) -> Result<()> {
        ensure!(!self.stop.requested(), "app workspace startup cancelled");
        self.workspace.check_path()?;
        self.control.check_path()
    }

    /// Use the mount's migration view and fence, but never switch an existing
    /// workspace. Only a fresh workspace can take the adopted epoch here.
    pub(super) fn open_epoch(
        &self,
        rclone: &str,
        pool: &str,
        workspace: &Path,
    ) -> Result<Option<String>> {
        self.check_startup()?;
        let generation = super::adoption_fence::workspace_generation(workspace)?;
        let known = crate::migration::drive_journal::known(rclone, pool)
            .context("cannot check pool migrations before opening the app workspace")?;
        self.check_startup()?;
        super::adoption_fence::open_decision(generation, &known, pool)
    }

    pub(super) fn run(
        &self,
        args: &crate::cli::MountArgs,
        open: impl FnOnce() -> Result<Arc<VirtualDrive>>,
    ) -> Result<()> {
        let read_only = args.native_read_only;
        let startup = (|| -> Result<_> {
            self.preflight(read_only)?;
            let drive = open()?;
            self.check_startup()?;
            ensure!(drive.root == self.workspace.path(), "app workspace changed");
            drive
                .pull()
                .context("initial app workspace metadata pull failed; local work retained")?;
            Ok(drive)
        })();
        // A deliberate close during discovery can make the in-flight pull
        // fail. Without a stop request, a failed pull is always fatal.
        if self.stop.requested() {
            return Ok(());
        }
        let drive = startup?;
        self.check_startup()?;
        let core = Arc::new(FsCore::new(drive.clone()).map_err(|e| anyhow!("{e}"))?);
        let control = self.control.path();
        let mut copy_ready = None;
        let ready = control.join("app-ready.json");
        let mut maintenance = Maintenance::new(Duration::from_secs(args.interval_seconds));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
            self.check_startup()?;
            // The authenticated control root was empty on admission. Watch
            // only its private queue, never the public workspace or providers.
            let channel = self.control.create_child("drive-history")?;
            let requests = channel.create_child("requests")?;
            if !read_only {
                // Register only after creating the channel. The marker's
                // filename contains the id; never propagate it to logs.
                copy_ready = Some(
                    crate::drive_history::drop_import::Ready::register(control, &self.id)
                        .map_err(|_| anyhow!("cannot register app file transfer"))?,
                );
            }
            let mut wake = crate::drive_history::ticket_wake::Wake::new(requests.path());
            const PERIOD: Duration = Duration::from_millis(100);
            let mut next_upkeep = Instant::now();
            super::namespace::durable_json(
                &ready,
                &(
                    &self.id,
                    &drive.pool,
                    &drive.root,
                    std::process::id(),
                    read_only,
                ),
            )?;
            while !self.stop.requested() {
                self.control.check_path()?;
                self.workspace.check_path()?;
                if Instant::now() >= next_upkeep {
                    if read_only {
                        maintenance.poll_pull(&drive, &self.stop.flag)?;
                    } else {
                        maintenance.poll_sync(&drive, &self.stop.flag)?;
                    }
                    next_upkeep = Instant::now() + PERIOD;
                }
                channel.check_path()?;
                requests.check_path()?;
                crate::drive_history::dispatch::serve_app(
                    &drive,
                    &core,
                    control,
                    &self.id,
                    read_only,
                    &self.stop.flag,
                )
                .map_err(|_| anyhow!("app workspace request service failed"))?;
                wake.wait(next_upkeep.saturating_duration_since(Instant::now()));
            }
            Ok(())
        }))
        .unwrap_or_else(|_| Err(anyhow!("app workspace worker failed; local work retained")));
        self.stop.cancel();
        drop(copy_ready);
        if self.control.check_path().is_ok() {
            let _ = fs::remove_file(ready);
            // PrivateDir only removes an empty control root. Never recursively
            // remove a request, an unread result or a user-opened file.
            let channel = control.join("drive-history");
            if real_entry(&channel).is_ok_and(|m| m.is_some_and(|m| m.is_dir())) {
                let _ = fs::remove_dir(channel.join("requests"));
                let _ = fs::remove_dir(channel.join("responses"));
                let _ = fs::remove_dir(channel);
            }
        }
        outcome.and(maintenance.join(&drive))
    }
}

/// Do not follow a symlink or a Windows junction when checking workspace state.
fn real_entry(path: &Path) -> Result<Option<fs::Metadata>> {
    let meta = match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    ensure!(!meta.file_type().is_symlink(), "unexpected workspace symlink");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "unexpected workspace reparse point"
        );
    }
    Ok(Some(meta))
}
