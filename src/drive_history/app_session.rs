//! A single GUI-owned, private endpoint. Not an OS mount registration.
//! Only this parent process resolves it. The persistent workspace holds data;
//! the ephemeral control root holds commands for one child lifetime only.
use super::export_local::{user_temp_dir, LocalRoot, PrivateDir};
use crate::monitor::{model::MountEntry, registry};
use anyhow::{ensure, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

mod snapshot;
pub(crate) use snapshot::Prepared;
#[cfg(not(test))]
pub(crate) use snapshot::prepare_cancellable;

static OWNED: Mutex<Weak<Endpoint>> = Mutex::new(Weak::new());

struct Endpoint {
    entry: MountEntry,
    root: LocalRoot,
    control: LocalRoot,
    _private: PrivateDir,
    read_only: bool,
    ready: AtomicBool,
}

impl Endpoint {
    fn confirmed(&self) -> Result<()> {
        self.control.check_path()?;
        self.root.check_path()?;
        let file = self.control.path().join("app-ready.json");
        let (id, pool, workspace, pid, read_only): (String, String, PathBuf, u32, bool) =
            crate::utils::read_json(&file)?;
        ensure!(
            id == self.entry.id
                && pool == self.entry.pool
                && pid == self.entry.pid
                && workspace == self.root.path()
                && read_only == self.read_only,
            "workspace readiness did not match this session"
        );
        ensure!(registry::pid_alive(pid), "workspace process exited");
        if !read_only {
            let marker = super::drop_import::ready_file(self.control.path(), &id);
            ensure!(
                crate::utils::read_json::<String>(&marker)? == id,
                "workspace is not writable"
            );
        }
        Ok(())
    }
}

fn current() -> Option<Arc<Endpoint>> {
    OWNED.lock().unwrap_or_else(|p| p.into_inner()).upgrade()
}

pub(crate) fn reservation() -> Option<(String, String)> {
    current().map(|e| (e.entry.pool.clone(), e.entry.workspace.clone()))
}

pub(crate) fn session_id(pool: &str) -> Option<String> {
    current()
        .filter(|e| e.entry.pool == pool && e.ready.load(Ordering::Acquire))
        .map(|e| e.entry.id.clone())
}

/// Adapt to the existing listing/stamp model only in memory. A registry file
/// can never supply or replace the private GUI endpoint.
pub(crate) fn owners(pool: &str) -> Result<Vec<MountEntry>> {
    let dir = registry::registry_dir()?;
    let mut entries: Vec<_> = registry::list_read_only(&dir, registry::presence)
        .into_iter()
        .filter(|m| m.pool == pool)
        .collect();
    ensure!(
        entries.iter().all(|m| m.frontend != "explorer"),
        "invalid workspace registration"
    );
    if let Some(e) = current().filter(|e| e.entry.pool == pool) {
        ensure!(e.ready.load(Ordering::Acquire), "workspace is not ready");
        e.confirmed()?;
        entries.push(e.entry.clone());
    }
    Ok(entries)
}

pub(crate) fn channel(entry: &MountEntry) -> Result<PathBuf> {
    if entry.frontend != "explorer" {
        return Ok(PathBuf::from(&entry.workspace));
    }
    let e = current()
        .filter(|e| &e.entry == entry && e.ready.load(Ordering::Acquire))
        .context("workspace session changed")?;
    e.confirmed()?;
    Ok(e.control.path().to_owned())
}

pub(crate) struct Worker {
    child: Child,
    endpoint: Arc<Endpoint>,
    started: Instant,
    stopping: bool,
}

impl Worker {
    pub(crate) fn start(
        pool: &str,
        workspace: &Path,
        read_only: bool,
        args: &[std::ffi::OsString],
    ) -> Result<Self> {
        crate::pool::validate_pool_name(pool)?;
        ensure!(
            workspace.is_absolute() && workspace.parent().is_some(),
            "choose a dedicated local workspace folder"
        );
        ensure!(owners(pool)?.is_empty(), "a drive already owns this pool");
        let root = LocalRoot::open(workspace)
            .context("choose an existing dedicated local workspace folder")?;
        // New workspaces must be empty. Never adopt a directory of ordinary user files.
        if !root.path().join("virtual.json").try_exists()? {
            ensure!(
                !read_only && std::fs::read_dir(root.path())?.next().is_none(),
                "choose an empty folder or the pool's existing workspace"
            );
        }
        let private = LocalRoot::open(&user_temp_dir()?)?.private_dir()?;
        let control = LocalRoot::open(private.path())?;
        let workspace = root
            .path()
            .to_str()
            .context("workspace name is not UTF-8")?
            .to_owned();
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("cannot create private session"))?;
        let id = blake3::Hash::from_bytes(bytes).to_hex().to_string();
        let mut owned = OWNED
            .lock()
            .map_err(|_| anyhow::anyhow!("workspace manager unavailable"))?;
        ensure!(
            owned.upgrade().is_none(),
            "another Explorer workspace is still active"
        );
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(args)
            .arg("--workspace")
            .arg(root.path())
            .arg("--app-workspace")
            .arg(control.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let mut child = command.spawn()?;
        let send = child
            .stdin
            .as_mut()
            .context("workspace pipe unavailable")
            .and_then(|pipe| Ok(pipe.write_all(id.as_bytes())?));
        if let Err(error) = send {
            drop(child.stdin.take());
            let _ = std::thread::Builder::new().spawn(move || {
                let _ = child.wait();
            });
            return Err(error);
        }
        let endpoint = Arc::new(Endpoint {
            entry: MountEntry {
                id,
                pool: pool.into(),
                workspace,
                mountpoint: String::new(),
                frontend: "explorer".into(),
                pid: child.id(),
                started_unix: crate::utils::now_unix(),
                process_identity: None,
            },
            root,
            control,
            _private: private,
            read_only,
            ready: AtomicBool::new(false),
        });
        *owned = Arc::downgrade(&endpoint);
        Ok(Self {
            child,
            endpoint,
            started: Instant::now(),
            stopping: false,
        })
    }

    pub(crate) fn stop(&mut self) {
        self.endpoint.ready.store(false, Ordering::Release);
        self.stopping = true;
        // Never signal a PID. Closing our end also works on abrupt GUI exit.
        drop(self.child.stdin.take());
    }
    pub(crate) fn stopping(&self) -> bool {
        self.stopping
    }
    pub(crate) fn ready(&self) -> bool {
        self.endpoint.ready.load(Ordering::Acquire)
    }

    /// None until terminal status. A failed readiness check revokes the
    /// endpoint and requests graceful shutdown, never unlocks a live child.
    pub(crate) fn poll(&mut self) -> Result<Option<bool>> {
        if let Some(status) = self.child.try_wait()? {
            self.endpoint.ready.store(false, Ordering::Release);
            return Ok(Some(status.success() && self.stopping));
        }
        if !self.stopping && !self.ready() {
            if self
                .endpoint
                .control
                .path()
                .join("app-ready.json")
                .try_exists()?
            {
                self.endpoint.confirmed()?;
                self.endpoint.ready.store(true, Ordering::Release);
            } else {
                ensure!(
                    self.started.elapsed() < Duration::from_secs(300),
                    "workspace startup timed out"
                );
            }
        }
        Ok(None)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}
