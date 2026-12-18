//! Transfer confirmed OS files to the one writable native mount that owns
//! the shown namespace. Never use the mountpoint path, a scratch drive or
//! the archive upload queue for this operation.
use super::export_local::{user_temp_dir, LocalRoot, PrivateDir};
use super::ops::Op;
use crate::monitor::{model::MountEntry, registry};
use crate::mount::namespace::{valid_path, FolderEvidence, Namespace};
use crate::prelude::*;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const MAX_FILES: usize = 128;

pub(crate) fn ready_file(root: &Path, id: &str) -> PathBuf {
    super::request::root(root).join(format!("copy-ready-{id}.json"))
}

pub(crate) struct Ready(PathBuf);
impl Ready {
    pub(crate) fn register(root: &Path, id: &str) -> Result<Self> {
        let path = ready_file(root, id);
        fs::create_dir_all(path.parent().context("missing request directory")?)?;
        crate::mount::namespace::durable_json(&path, &id)?;
        Ok(Self(path))
    }
}
impl Drop for Ready {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Debug)]
pub(crate) struct Target {
    pub(crate) mount: MountEntry,
    pub(crate) folder: String,
    evidence: FolderEvidence,
}

pub(super) fn mounted(pool: &str) -> Result<MountEntry> {
    let mut entries = super::app_session::owners(pool)?.into_iter();
    let mount = entries
        .next()
        .context("open the pool workspace with write access first")?;
    anyhow::ensure!(
        entries.next().is_none(),
        "more than one mount for this pool; no files were copied"
    );
    let root = &super::app_session::channel(&mount)?;
    anyhow::ensure!(
        matches!(mount.frontend.as_str(), "fuse" | "winfsp" | "explorer")
            && crate::utils::read_json::<String>(&ready_file(root, &mount.id))
                .is_ok_and(|id| id == mount.id),
        "a current writable RPool workspace is required"
    );
    Ok(mount)
}

impl Target {
    pub(crate) fn observed(
        pool: &str,
        folder: &str,
        stamp: &crate::pool::browse_local::MountedStamp,
    ) -> Result<Self> {
        if !folder.is_empty() {
            valid_path(folder)?;
        }
        let mount = mounted(pool)?;
        anyhow::ensure!(
            stamp.matches(&mount),
            "the shown drive changed; refresh and drop the files again"
        );
        let state = Namespace::load_existing(Path::new(&mount.workspace))?;
        anyhow::ensure!(
            stamp.matches(&mount),
            "the shown drive changed; refresh and drop the files again"
        );
        Ok(Self {
            mount,
            folder: folder.into(),
            evidence: FolderEvidence::observe(&state, folder)?,
        })
    }

    fn recheck(&self) -> Result<()> {
        anyhow::ensure!(
            mounted(&self.mount.pool)? == self.mount,
            "the chosen mount session has changed; nothing was copied"
        );
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct Source {
    pub(crate) name: String,
    file: File,
}

#[derive(Debug)]
pub(crate) enum ExclusionReason {
    InvalidName,
    Folder,
    Link,
    CannotOpen(String),
}

#[derive(Debug)]
pub(crate) struct Exclusion {
    pub(crate) name: String,
    pub(crate) reason: ExclusionReason,
}

pub(crate) fn sources(paths: Vec<PathBuf>) -> Result<(Vec<Source>, Vec<Exclusion>)> {
    anyhow::ensure!(paths.len() <= MAX_FILES, "drop at most 128 files at a time");
    let (mut files, mut excluded) = (Vec::new(), Vec::new());
    for path in paths {
        let name = path
            .file_name()
            .unwrap_or_else(|| path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let open = || -> std::result::Result<File, ExclusionReason> {
            if path.file_name().and_then(|s| s.to_str()).is_none() || valid_path(&name).is_err() {
                return Err(ExclusionReason::InvalidName);
            }
            // Only an explanation. The handle opener still performs the
            // security checks again and never follows links.
            if let Ok(meta) = fs::symlink_metadata(&path) {
                if meta.is_symlink() {
                    return Err(ExclusionReason::Link);
                }
                if meta.is_dir() {
                    return Err(ExclusionReason::Folder);
                }
            }
            super::local_input::open_regular(&path)
                .map_err(|error| ExclusionReason::CannotOpen(error.to_string()))
        };
        match open() {
            Ok(file) => files.push(Source { name, file }),
            Err(reason) => excluded.push(Exclusion { name, reason }),
        }
    }
    Ok((files, excluded))
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct CopyRequest {
    pub(crate) mount_id: String,
    folder: String,
    evidence: FolderEvidence,
    bundle: String,
    files: Vec<Staged>,
}
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Staged {
    name: String,
    size: u64,
    hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct MkdirRequest {
    pub(crate) mount_id: String,
    pub(crate) parent: String,
    pub(crate) name: String,
    pub(crate) evidence: FolderEvidence,
}

pub(crate) fn mkdir(target: Target, name: String) -> Result<()> {
    valid_path(&name)?;
    anyhow::ensure!(!name.contains('/'), "a folder name is one component");
    target.recheck()?;
    let mount = target.mount;
    let workspace = &super::app_session::channel(&mount)?;
    let op = Op::ExplorerMkdir(MkdirRequest {
        mount_id: mount.id.clone(),
        parent: target.folder,
        name,
        evidence: target.evidence,
    });
    let id = super::request::send(workspace, &mount.pool, &op)?;
    match super::request::wait_for_receipt(workspace, &id, Duration::from_secs(300), mount.frontend == "explorer", || {
        let alive = registry::pid_alive(mount.pid);
        (alive && ready_file(workspace, &mount.id).is_file(), alive)
    }) {
        super::request::CopyWait::Answer(answer) if answer.ok => Ok(()),
        super::request::CopyWait::Answer(answer) => bail!(
            "{}",
            answer
                .error
                .unwrap_or_else(|| "folder creation failed".into())
        ),
        super::request::CopyWait::Withdrawn => {
            bail!("the mount did not accept the request; nothing changed")
        }
        super::request::CopyWait::Unknown { .. } => {
            bail!("folder request {id} has no confirmed result; refresh before retrying")
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct Report {
    pub(crate) copied: Vec<String>,
    pub(crate) collisions: Vec<String>,
    pub(crate) stopped_at: Option<(String, String)>,
    pub(crate) not_attempted: usize,
    #[serde(default)]
    pub(crate) remaining_names: Vec<String>,
}

struct Bundle {
    dir: PrivateDir,
    count: usize,
    retain: bool,
}
impl Drop for Bundle {
    fn drop(&mut self) {
        if !self.retain {
            for index in 0..self.count {
                self.dir.remove_generated(&index.to_string());
            }
        }
    }
}

pub(crate) fn send(target: Target, sources: Vec<Source>) -> Result<Report> {
    target.recheck()?;
    let temp = LocalRoot::open(&user_temp_dir()?)?;
    let mut bundle = Bundle {
        dir: temp.private_dir()?,
        count: 0,
        retain: false,
    };
    let stage = LocalRoot::open(bundle.dir.path())?;
    let mut files = Vec::new();
    for (index, mut source) in sources.into_iter().enumerate() {
        let before = source.file.metadata()?;
        let mut hash = blake3::Hasher::new();
        bundle.count += 1;
        stage.install_new(&index.to_string(), |output| {
            let mut buffer = vec![0; before.len().min(1 << 20) as usize];
            let mut left = before.len();
            while left != 0 {
                let n = buffer.len().min(left.try_into().unwrap_or(usize::MAX));
                source.file.read_exact(&mut buffer[..n])?;
                output.write_all(&buffer[..n])?;
                hash.update(&buffer[..n]);
                left -= n as u64;
            }
            let after = source.file.metadata()?;
            anyhow::ensure!(
                after.len() == before.len() && after.modified()? == before.modified()?,
                "local file changed during copy; nothing was sent"
            );
            Ok(())
        })?;
        files.push(Staged {
            name: source.name,
            size: before.len(),
            hash: hash.finalize().to_hex().to_string(),
        });
    }
    drop(stage);
    target.recheck()?;
    let workspace = &super::app_session::channel(&target.mount)?;
    let op = Op::CopyLocal(CopyRequest {
        mount_id: target.mount.id.clone(),
        folder: target.folder,
        evidence: target.evidence,
        bundle: bundle
            .dir
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid private transfer directory")?
            .to_owned(),
        files,
    });
    let id = super::request::send(workspace, &target.mount.pool, &op)?;
    // If the response is lost, the mount could still be reading the bundle.
    // Keep it protected and never resubmit under a new request id.
    bundle.retain = true;
    let response = match super::request::wait_for_receipt(
        workspace,
        &id,
        Duration::from_secs(6 * 3600),
        target.mount.frontend == "explorer",
        || {
            let alive = registry::pid_alive(target.mount.pid);
            let active = alive && ready_file(workspace, &target.mount.id).is_file();
            (active, alive)
        },
    ) {
        super::request::CopyWait::Answer(response) => response,
        super::request::CopyWait::Withdrawn => {
            bundle.retain = false;
            bail!("the mount did not accept the request; no files were copied");
        }
        super::request::CopyWait::Unknown {
            may_read_staging,
            answer,
        } => {
            bundle.retain = may_read_staging;
            bail!("copy request {id} has no confirmed result; check the drive before retrying. Receipt: {}", answer.display());
        }
    };
    bundle.retain = false;
    anyhow::ensure!(
        response.ok,
        "{}",
        response
            .error
            .unwrap_or_else(|| "drive copy failed".to_owned())
    );
    Ok(serde_json::from_value(response.value)?)
}

fn valid_bundle(name: &str) -> bool {
    name.strip_prefix("rpool-version-").is_some_and(|tail| {
        (20..=32).contains(&tail.len()) && tail.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

pub(crate) fn receive(
    core: &crate::mount::fs_core::FsCore,
    request: &CopyRequest,
    stopped: &AtomicBool,
) -> Result<Report> {
    anyhow::ensure!(
        valid_bundle(&request.bundle) && (1..=MAX_FILES).contains(&request.files.len()),
        "invalid local copy transfer"
    );
    let temp = LocalRoot::open(&user_temp_dir()?)?;
    let dir = temp.path().join(&request.bundle);
    let mut report = Report::default();
    for (index, staged) in request.files.iter().enumerate() {
        let copy = (|| {
            let mut file = super::local_input::open_regular(&dir.join(index.to_string()))?;
            anyhow::ensure!(
                file.metadata()?.len() == staged.size,
                "local copy staging is incomplete"
            );
            core.copy_local_new(
                &request.evidence,
                &request.folder,
                &staged.name,
                &mut file,
                staged.size,
                &staged.hash,
                stopped,
            )
        })();
        match copy {
            Ok(true) => report.copied.push(staged.name.clone()),
            Ok(false) => report.collisions.push(staged.name.clone()),
            Err(error) => {
                report.stopped_at = Some((staged.name.clone(), format!("{error:#}")));
                report.not_attempted = request.files.len() - index - 1;
                report.remaining_names = request.files[index + 1..]
                    .iter()
                    .map(|item| item.name.clone())
                    .collect();
                break;
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::{fs_core::FsCore, virtual_drive::fixture};

    #[test]
    fn explorer_drop_keeps_excluded_file_names_and_reasons() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let folder = base.join("folder");
        let missing = base.join("missing.txt");
        fs::create_dir(&folder).unwrap();
        let (files, excluded) = sources(vec![folder, missing]).unwrap();
        assert!(files.is_empty());
        assert_eq!(excluded[0].name, "folder");
        assert!(matches!(excluded[0].reason, ExclusionReason::Folder));
        assert_eq!(excluded[1].name, "missing.txt");
        assert!(matches!(excluded[1].reason, ExclusionReason::CannotOpen(_)));
    }

    #[test]
    fn local_copy_ipc_only_accepts_the_confirmed_native_session() {
        let root = tempfile::tempdir().unwrap();
        let drive = Arc::new(fixture(root.path()));
        let core = Arc::new(FsCore::new(drive.clone()).unwrap());
        drive.create_directory("docs").unwrap();
        let temp = LocalRoot::open(&user_temp_dir().unwrap()).unwrap();
        let mut bundle = Bundle {
            dir: temp.private_dir().unwrap(),
            count: 2,
            retain: false,
        };
        let directory = LocalRoot::open(bundle.dir.path()).unwrap();
        directory
            .install_new("0", |output| Ok(output.write_all(b"verified")?))
            .unwrap();
        directory
            .install_new("1", |output| Ok(output.write_all(b"unexpected")?))
            .unwrap();
        let files = vec![
            Staged {
                name: "first.txt".into(),
                size: 8,
                hash: blake3::hash(b"verified").to_hex().to_string(),
            },
            Staged {
                name: "second.txt".into(),
                size: 10,
                hash: blake3::hash(b"expected!!").to_hex().to_string(),
            },
        ];
        let evidence = FolderEvidence::observe(&drive.state.lock().unwrap(), "docs").unwrap();
        let op = Op::CopyLocal(CopyRequest {
            mount_id: "correct".into(),
            folder: "docs".into(),
            evidence,
            bundle: bundle
                .dir
                .path()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .into(),
            files,
        });
        let cancelled = AtomicBool::new(false);
        let submit = |session: Option<&(Arc<FsCore>, String)>| {
            let id = super::super::request::send(root.path(), &drive.pool, &op).unwrap();
            super::super::dispatch::serve_mount_with_copy(&drive, session, &cancelled).unwrap();
            super::super::request::wait(root.path(), &id, Duration::ZERO, Duration::ZERO).unwrap()
        };
        assert!(!submit(None).ok);
        assert!(!submit(Some(&(core.clone(), "wrong".to_owned()))).ok);
        assert!(core.lookup("docs/first.txt").is_err());
        let receipt = submit(Some(&(core.clone(), "correct".to_owned())));
        assert!(receipt.ok);
        let report: Report = serde_json::from_value(receipt.value).unwrap();
        assert_eq!(report.copied, ["first.txt"]);
        assert_eq!(report.stopped_at.as_ref().unwrap().0, "second.txt");
        assert!(core.lookup("docs/second.txt").is_err());
        assert_eq!(core.lookup("docs/first.txt").unwrap().size, 8);
        drop(directory);
        bundle.retain = false;
    }
}
