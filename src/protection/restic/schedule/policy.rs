//! A standing grant binds physical inputs, not a mutable named configuration.
use super::super::{inventory, paths, Action, Request};
use super::{journal::DIRECTORY, scope::Scope, Inputs};
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Device and file number from an opened local handle.
type Id = (u64, u64);

/// Inputs that must survive every slot; source contents intentionally vary.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pins {
    /// Local RPool profile that owns the grant and any transfer journal.
    profile: Id,
    /// Physical local repository root.
    repository: Id,
    /// Physical source root.
    source: Id,
    /// Repository config and advisory lock inode.
    config: Id,
    /// Detect even in-place config changes.
    config_digest: String,
    /// Native binary identity in addition to the approved SHA-256.
    executable: Id,
    /// Credential identity, never its content or a hash of the password.
    password_file: Id,
}

impl Pins {
    /// A matching path or unchanged config inode alone is insufficient.
    fn require_same(&self, observed: &Self) -> Result<()> {
        ensure!(self == observed, "physical policy drift");
        Ok(())
    }
}

/// Fixed for the lifetime of one dedicated job.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    /// Refuse incompatible records rather than applying defaults.
    format: u8,
    /// Exact repository spelling used for every R2 call.
    pub repo: PathBuf,
    /// Approved invocation and cadence.
    pub inputs: Inputs,
    /// Commitment to the kernel session at enrolment.
    pub boot: String,
    /// Enrolled physical handles represented by durable identities.
    pins: Pins,
    /// R9 bounds, only with format 2. Omitted when absent, so an unscoped
    /// policy keeps its exact v1 bytes, binding key and checkpoint checksum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
}

/// Resolve a plain local leaf without following links.
fn input(path: &Path) -> Result<File> {
    safe::plain(path)?;
    let parent = safe::directory(path.parent().context("parent")?)?;
    let leaf = path.file_name().and_then(|s| s.to_str()).context("leaf")?;
    safe::file(&parent, leaf)?.context("missing input")
}

/// A single fixed sibling per private parent avoids user-selected alternate
/// journal names. Status can still read this sibling if the repo goes missing.
pub(super) fn parent(repo: &Path) -> Result<LocalRoot> {
    safe::plain(repo)?;
    let parent = safe::directory(repo.parent().context("parent")?)?;
    safe::owner_only(parent.directory(), true)?;
    crate::backup::transfer::outside_config(&parent.path().join(DIRECTORY), parent.path())?;
    Ok(parent)
}

/// Recompute physical pins and enforce separation from scheduler state.
fn measure(repo: &Path, inputs: &Inputs) -> Result<(Pins, LocalRoot)> {
    let base = parent(repo)?;
    let leaf = repo.file_name().and_then(|n| n.to_str()).context("repo")?;
    let root = safe::child(&base, leaf)?;
    safe::plain(&inputs.source)?;
    let source = safe::directory(&inputs.source)?;
    let job = base.path().join(DIRECTORY);
    ensure!(
        !paths::inside(&job, source.path())
            && !paths::inside(source.path(), &job)
            && !paths::inside(root.path(), &job)
            && !paths::inside(&inputs.password_file, &job)
            && !paths::inside(&inputs.executable, &job),
        "job overlap"
    );
    for path in [root.path(), source.path()] {
        crate::backup::transfer::outside_config(path, path)?;
    }
    let password = input(&inputs.password_file)?;
    safe::owner_only(&password, false)?;
    let config = safe::file(&root, "config")?.context("config")?;
    let mut bytes = Vec::new();
    (&config).take(1_048_577).read_to_end(&mut bytes)?;
    ensure!((1..=1_048_576).contains(&bytes.len()), "config size");
    let pins = Pins {
        profile: super::profile()?,
        repository: identity(root.directory())?,
        source: identity(source.directory())?,
        config: identity(&config)?,
        config_digest: blake3::hash(&bytes).to_hex().to_string(),
        executable: identity(&input(&inputs.executable)?)?,
        password_file: identity(&password)?,
    };
    Ok((pins, root))
}

impl Policy {
    /// Compared again under the repository lock and configuration location lease.
    pub fn profile(&self) -> Id {
        self.pins.profile
    }

    /// Bind the grant before authenticating the enrolment preview.
    /// A scope selects format 2, which v1 readers reject as unknown.
    pub fn new(repo: PathBuf, inputs: Inputs, scope: Option<Scope>) -> Result<Self> {
        ensure!(
            !super::frozen(&repo)?,
            "a frozen generation cannot be enrolled"
        );
        let (pins, _) = measure(&repo, &inputs)?;
        Ok(Self {
            format: if scope.is_some() { 2 } else { 1 },
            repo,
            inputs,
            boot: boot()?,
            pins,
            scope,
        })
    }

    /// Validate persisted selections before clock arithmetic or dispatch.
    pub fn validate(&self, selected: &Path) -> Result<()> {
        let shape = match &self.scope {
            None => self.format == 1,
            Some(scope) => self.format == 2 && scope.valid(),
        };
        ensure!(
            shape
                && self.repo.as_os_str() == selected.as_os_str()
                && (60..=31_536_000).contains(&self.inputs.interval_seconds)
                && self.inputs.sha256.len() == 64
                && self.inputs.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid policy"
        );
        Ok(())
    }

    /// R2 additionally checks the native executable digest before launching it
    /// and reopens the exact password handle without persisting password bytes.
    pub fn generation(&self) -> Result<String> {
        let (current, root) = measure(&self.repo, &self.inputs)?;
        self.pins.require_same(&current)?;
        Ok(inventory::observe(&root, &AtomicBool::new(false))?
            .to_hex()
            .to_string())
    }

    /// Build a typed local-only preview, never a persisted arbitrary action.
    pub fn preview(&self) -> Request {
        Request {
            executable: self.inputs.executable.clone(),
            sha256: self.inputs.sha256.clone(),
            password_file: self.inputs.password_file.clone(),
            repository: self.repo.clone(),
            action: Action::Preview {
                source: self.inputs.source.clone(),
            },
        }
    }
}

/// Kernel boot-session identifiers, not a wall-clock estimate of uptime.
/// No fallback to a constant or the current process ID on probe failure.
pub(super) fn boot() -> Result<String> {
    #[cfg(target_os = "linux")]
    let bytes = {
        let mut bytes = Vec::new();
        File::open("/proc/sys/kernel/random/boot_id")?
            .take(65)
            .read_to_end(&mut bytes)?;
        bytes
    };
    #[cfg(target_os = "macos")]
    let bytes = {
        let mut bytes = vec![0u8; 64];
        let mut n = bytes.len();
        // SAFETY: fixed terminated name, writable buffer and length; no new value.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                bytes.as_mut_ptr().cast(),
                &mut n,
                std::ptr::null_mut(),
                0,
            )
        };
        ensure!(rc == 0 && n <= bytes.len(), "boot identity");
        bytes.truncate(n);
        bytes
    };
    let uuid = std::str::from_utf8(&bytes)?.trim_end_matches(['\0', '\n']);
    ensure!(
        uuid.len() == 36
            && uuid.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            }),
        "boot identity"
    );
    Ok(blake3::hash(uuid.as_bytes()).to_hex().to_string())
}

#[cfg(test)]
mod scope_tests;

#[cfg(test)]
mod tests {
    use super::Pins;

    #[test]
    fn physical_policy_rejects_replacements_and_in_place_config_change() {
        let original = Pins {
            profile: (1, 1),
            repository: (1, 2),
            source: (1, 3),
            config: (1, 4),
            config_digest: "original".into(),
            executable: (1, 5),
            password_file: (1, 6),
        };
        let encoded = serde_json::to_value(&original).unwrap();
        for field in [
            "profile",
            "repository",
            "source",
            "config",
            "executable",
            "password_file",
        ] {
            let mut changed = encoded.clone();
            changed[field] = serde_json::json!([1, 99]);
            let observed = serde_json::from_value(changed).unwrap();
            assert!(original.require_same(&observed).is_err());
        }
        let mut observed: Pins = serde_json::from_value(encoded).unwrap();
        assert!(original.require_same(&observed).is_ok());
        observed.config_digest = "changed".into();
        assert!(original.require_same(&observed).is_err());
    }
}
