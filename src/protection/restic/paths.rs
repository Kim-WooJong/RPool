//! Pin physical inputs and recheck them before accepting a local observation.
//! Restic reopens paths itself: trusted, quiescent directories are a prerequisite,
//! not a sandbox or a promise to resist a hostile process running as this user.
use super::{checkpoint, inventory, Action, Problem, Request};
use crate::drive_history::export_local::{identity, user_temp_dir, LocalRoot, PrivateDir};
use crate::mount::offline::inspection as safe;
use anyhow::{ensure, Context};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

/// Reject lexical aliases before the physical directory walk.
fn root(path: &Path) -> anyhow::Result<LocalRoot> {
    safe::plain(path)?;
    let root = safe::directory(path)?;
    for marker in [
        ".rpool",
        "rpool-offline-v1",
        ".rpool-sync",
        ".openclaw",
        ".ssh",
    ] {
        ensure!(
            safe::metadata(&root.path().join(marker))?.is_none(),
            "reserved root"
        );
    }
    Ok(root)
}

/// Conservative comparison only, never a string passed to a child process.
fn folded(path: &Path) -> PathBuf {
    PathBuf::from(
        path.to_string_lossy()
            .trim_start_matches("\\\\?\\")
            .replace('\\', "/")
            .to_lowercase(),
    )
}

/// Uses component boundaries, not filename prefixes.
pub(super) fn inside(path: &Path, tree: &Path) -> bool {
    folded(path).starts_with(folded(tree))
}

/// An executable or password file is opened relative to its protected parent.
struct Pin {
    /// Pinned parent, kept alive through the observation.
    parent: LocalRoot,
    /// One real, unambiguous component.
    leaf: String,
    /// Handle opened without following the final link.
    file: File,
    /// Size at selection, not a substitute for executable digest verification.
    size: u64,
    /// Reject ordinary in-place changes as well as replacement.
    modified: SystemTime,
}

impl Pin {
    /// Resolve a user selection once. The GUI never persists it.
    fn open(path: &Path) -> anyhow::Result<Self> {
        safe::plain(path)?;
        let parent = safe::directory(path.parent().context("parent")?)?;
        let leaf = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("leaf")?
            .to_owned();
        let file = safe::file(&parent, &leaf)?.context("missing file")?;
        let m = file.metadata()?;
        Ok(Self {
            parent,
            leaf,
            file,
            size: m.len(),
            modified: m.modified()?,
        })
    }

    /// Compute the canonical spelling for overlap checks.
    fn path(&self) -> PathBuf {
        self.parent.path().join(&self.leaf)
    }

    /// Re-open and compare identities. No path from restic output is used here.
    fn current(&self) -> anyhow::Result<File> {
        let file = safe::file(&self.parent, &self.leaf)?.context("file changed")?;
        let m = file.metadata()?;
        ensure!(
            identity(&file)? == identity(&self.file)?
                && m.len() == self.size
                && m.modified()? == self.modified,
            "input changed"
        );
        Ok(file)
    }

    /// Restrict launch to a native, pinned file, never a command interpreter.
    fn executable(&self, expected: &str, cancel: &AtomicBool) -> Result<(), Problem> {
        if expected.len() != 64
            || !expected.bytes().all(|b| b.is_ascii_hexdigit())
            || !(4..=256 * 1024 * 1024).contains(&self.size)
        {
            return Err(Problem::Binary);
        }
        let mut file = self.current().map_err(|_| Problem::Binary)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let md = file.metadata().map_err(|_| Problem::Binary)?;
            // SAFETY: geteuid takes no arguments and returns the effective uid.
            if (md.uid() != 0 && md.uid() != unsafe { libc::geteuid() })
                || md.mode() & 0o6022 != 0
                || md.mode() & 0o111 == 0
            {
                return Err(Problem::Binary);
            }
        }
        #[cfg(windows)]
        if !self.leaf.to_ascii_lowercase().ends_with(".exe") {
            return Err(Problem::Binary);
        }
        let mut header = [0u8; 4];
        file.read_exact(&mut header).map_err(|_| Problem::Binary)?;
        if !native_binary(header) {
            return Err(Problem::Binary);
        }
        let mut hasher = Sha256::new();
        hasher.update(header);
        let mut reader = file.take(self.size - 4);
        let mut buf = [0u8; 65536];
        while reader.limit() != 0 {
            checkpoint(cancel)?;
            let n = reader.read(&mut buf).map_err(|_| Problem::Binary)?;
            if n == 0 {
                return Err(Problem::Binary);
            }
            hasher.update(&buf[..n]);
        }
        let digest = format!("{:x}", hasher.finalize());
        if !digest.eq_ignore_ascii_case(expected) {
            return Err(Problem::Binary);
        }
        self.current().map_err(|_| Problem::Binary)?;
        Ok(())
    }
}

/// Unsupported platforms and script interpreters have no fallback.
fn native_binary(header: [u8; 4]) -> bool {
    if cfg!(target_os = "macos") {
        matches!(
            u32::from_be_bytes(header),
            0xcffaedfe | 0xfeedfacf | 0xcafebabe | 0xcafebabf
        )
    } else if cfg!(target_os = "linux") {
        &header == b"\x7fELF"
    } else {
        cfg!(windows) && header.starts_with(b"MZ")
    }
}

/// Keep both directory guards and file guards alive until the result is accepted.
pub(super) struct Selection {
    /// Independently pinned executable.
    executable: Pin,
    /// Not read into an RPool string, even temporarily.
    secret: Pin,
    /// Local-only restic repository.
    repository: LocalRoot,
    /// Only preview and approved local capture accept a source.
    source: Option<LocalRoot>,
    /// Non-secret metadata fingerprint, never a restore or authentication proof.
    before: blake3::Hash,
}

impl Selection {
    /// Validate input roots and exclude credentials, executables and recursive repositories.
    pub(super) fn open(req: &Request, cancel: &AtomicBool) -> Result<Self, Problem> {
        let executable = Pin::open(&req.executable).map_err(|_| Problem::Binary)?;
        let repository = root(&req.repository).map_err(|_| Problem::Path)?;
        if matches!(
            req.action,
            Action::Backup { .. }
                | Action::Restore { .. }
                | Action::PoolPlan { .. }
                | Action::PoolSend { .. }
                | Action::PoolResume { .. }
        ) {
            crate::backup::transfer::outside_config(repository.path(), repository.path())
                .map_err(|_| Problem::Path)?;
        }
        let source = match &req.action {
            Action::Preview { source } | Action::Backup { source, .. } => {
                Some(root(source).map_err(|_| Problem::Path)?)
            }
            _ => None,
        };
        let secret = Pin::open(&req.password_file).map_err(|_| Problem::Password)?;
        if !(1..=4096).contains(&secret.size) {
            return Err(Problem::Password);
        }
        safe::owner_only(&secret.file, false).map_err(|_| Problem::Password)?;
        if identity(&executable.file).map_err(|_| Problem::Binary)?
            == identity(&secret.file).map_err(|_| Problem::Password)?
        {
            return Err(Problem::Password);
        }
        for tree in std::iter::once(&repository).chain(source.iter()) {
            if inside(&secret.path(), tree.path()) || inside(&executable.path(), tree.path()) {
                return Err(Problem::Path);
            }
        }
        if let Some(ref src) = source {
            if inside(src.path(), repository.path())
                || inside(repository.path(), src.path())
                || identity(src.directory()).map_err(|_| Problem::Path)?
                    == identity(repository.directory()).map_err(|_| Problem::Path)?
            {
                return Err(Problem::Path);
            }
        }
        let before = inventory::observe(&repository, cancel)?;
        executable.executable(&req.sha256, cancel)?;
        Ok(Self {
            executable,
            secret,
            repository,
            source,
            before,
        })
    }

    /// An isolated working directory; never create it inside either input.
    pub(super) fn scratch(&self) -> Result<PrivateDir, Problem> {
        let tmp = user_temp_dir()
            .and_then(|p| LocalRoot::open(&p))
            .map_err(|_| Problem::Path)?;
        if inside(tmp.path(), self.repository.path())
            || self
                .source
                .as_ref()
                .is_some_and(|s| inside(tmp.path(), s.path()))
        {
            return Err(Problem::Path);
        }
        tmp.private_dir().map_err(|_| Problem::Path)
    }

    /// Repository root held for this selection's lifetime.
    pub(super) fn repository(&self) -> &LocalRoot {
        &self.repository
    }

    /// Only preview and local backup own a source handle.
    pub(super) fn source(&self) -> Result<&LocalRoot, Problem> {
        self.source.as_ref().ok_or(Problem::Path)
    }

    /// Bind the user's approval to the generation and the actual selections,
    /// never to password bytes. The source content digest is added separately.
    pub(super) fn binding(&self, req: &Request) -> Result<blake3::Hasher, Problem> {
        let mut h = blake3::Hasher::new_derive_key("RPool restic local approval v1");
        h.update(self.before.as_bytes());
        h.update(req.sha256.to_ascii_lowercase().as_bytes());
        let source = self.source()?;
        let spelling = match &req.action {
            Action::Preview { source } | Action::Backup { source, .. } => source.as_path(),
            _ => return Err(Problem::Consent),
        };
        for (name, handle) in [
            (req.executable.as_path(), &self.executable.file),
            (req.password_file.as_path(), &self.secret.file),
            (req.repository.as_path(), self.repository.directory()),
            (spelling, source.directory()),
        ] {
            let (dev, ino) = identity(handle).map_err(|_| Problem::Path)?;
            h.update(&dev.to_le_bytes());
            h.update(&ino.to_le_bytes());
            h.update(name.as_os_str().as_encoded_bytes());
            h.update(&[0]);
        }
        Ok(h)
    }

    /// Reject a restoration into the repository or into an existing name.
    pub(super) fn unused_output(&self, to: &Path) -> Result<LocalRoot, Problem> {
        let parent = new_parent(to)?;
        if inside(parent.path(), self.repository.path())
            || inside(&self.secret.path(), to)
            || inside(&self.executable.path(), to)
        {
            return Err(Problem::Path);
        }
        Ok(parent)
    }

    /// Require the original metadata generation for all read-only steps.
    pub(super) fn unchanged(&self, cancel: &AtomicBool) -> Result<(), Problem> {
        if inventory::observe(&self.repository, cancel)? != self.before {
            return Err(Problem::Busy);
        }
        Ok(())
    }

    /// Use an already-opened, checked handle as stdin; never pass a credential path to restic.
    pub(super) fn password(&self) -> Result<File, Problem> {
        let file = self.secret.current().map_err(|_| Problem::Password)?;
        safe::owner_only(&file, false).map_err(|_| Problem::Password)?;
        Ok(file)
    }

    /// Verify that each original name still identifies its pinned input.
    pub(super) fn recheck(&self, req: &Request, cancel: &AtomicBool) -> Result<(), Problem> {
        checkpoint(cancel)?;
        self.repository.check_path().map_err(|_| Problem::Path)?;
        if let Some(root) = &self.source {
            root.check_path().map_err(|_| Problem::Path)?;
        }
        self.executable.executable(&req.sha256, cancel)?;
        inventory::idle(&self.repository)?;
        Ok(())
    }

    /// Reject observation results if the inspected generation might have changed.
    pub(super) fn finish(
        &self,
        req: &Request,
        data: &super::Data,
        cancel: &AtomicBool,
    ) -> Result<(), Problem> {
        if let super::Data::Snapshots { entries } = data {
            inventory::require_listing(&self.repository, entries, cancel)?;
        }
        self.unchanged(cancel)?;
        self.recheck(req, cancel)?;
        self.password()?;
        Ok(())
    }
}

/// Inspect but never create a requested final name. Installation is separately exclusive.
pub(super) fn new_parent(to: &Path) -> Result<LocalRoot, Problem> {
    safe::plain(to).map_err(|_| Problem::Path)?;
    let leaf = to
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(Problem::Path)?;
    crate::mount::namespace::valid_path(leaf).map_err(|_| Problem::Path)?;
    let dir = root(to.parent().ok_or(Problem::Path)?).map_err(|_| Problem::Path)?;
    // A restore must not turn the transfer-only copy or its wrapper into a
    // mutable workspace. Also reject a destination nested under its payload.
    if super::schedule::frozen(to)? || dir.path().ancestors().any(|p| {
        p.file_name().is_some_and(|name| name.eq_ignore_ascii_case("rpool-frozen-repo-v1"))
    }) {
        return Err(Problem::Path);
    }
    crate::backup::transfer::outside_config(&dir.path().join(leaf), dir.path())
        .map_err(|_| Problem::Path)?;
    if safe::metadata(to).map_err(|_| Problem::Path)?.is_some() {
        return Err(Problem::Path);
    }
    dir.check_path().map_err(|_| Problem::Path)?;
    Ok(dir)
}

/// A recovery destination does not yet exist; check all other inputs before
/// the first remote read and run the regular selection checks after recovery.
pub(super) fn preflight_recovery(req: &Request, cancel: &AtomicBool) -> Result<LocalRoot, Problem> {
    let parent = new_parent(&req.repository)?;
    let tool = Pin::open(&req.executable).map_err(|_| Problem::Binary)?;
    tool.executable(&req.sha256, cancel)?;
    let secret = Pin::open(&req.password_file).map_err(|_| Problem::Password)?;
    safe::owner_only(&secret.file, false).map_err(|_| Problem::Password)?;
    if !(1..=4096).contains(&secret.size) {
        return Err(Problem::Password);
    }
    let temporary = user_temp_dir()
        .and_then(|p| LocalRoot::open(&p))
        .map_err(|_| Problem::Path)?;
    #[cfg(target_os = "macos")]
    parent
        .check_staging_volume(&temporary)
        .map_err(|_| Problem::Path)?;
    let work = temporary.private_dir().map_err(|_| Problem::Path)?;
    let version = super::process::version(req, work.path(), cancel)?;
    super::report::version(&version.0)?;
    Ok(parent)
}
