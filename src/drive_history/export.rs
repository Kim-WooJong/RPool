//! Explicit local export of one immutable revision. Never writes a pool or
//! reopens the live path being edited. Only verified bytes reach the output.
use super::graph::{History, Payload};
use crate::prelude::*;
use anyhow::ensure;
use std::io::{Read, Seek, SeekFrom, Write};

pub(super) fn payload<'a>(history: &'a History, id: &str) -> Result<&'a Payload> {
    if history
        .purged
        .iter()
        .any(|deleted| history.last_content(deleted).as_deref() == Some(id))
    {
        bail!("this revision was purged");
    }
    history
        .payloads
        .get(id)
        .context("revision is not available in this pool")
}

#[cfg(test)]
pub(super) fn save_in(
    rclone: &str,
    pool: &str,
    id: &str,
    name: &str,
    base: &Path,
) -> Result<PathBuf> {
    validate_name(name)?;
    let local = super::export_local::LocalRoot::open(base)?;
    let output = local.private_dir()?;
    let pin = super::export_local::LocalRoot::open(output.path())?;
    let path = output.path().join(name);
    with_archive(rclone, pool, id, &pin, |archive, payload| {
        let staged = verified_output(archive, payload, output.path())?;
        pin.check_path()?;
        install(staged, &path)
    })?;
    Ok(output.keep().join(name))
}

/// Writes a selected immutable revision into a validated local destination.
/// The archive stays in app-owned temporary storage. The candidate file is
/// protected before a same-volume, no-overwrite publication.
pub(crate) fn save_to_folder(
    rclone: &str,
    pool: &str,
    id: &str,
    name: &str,
    directory: &Path,
) -> Result<PathBuf> {
    validate_name(name)?;
    let local = super::export_local::LocalRoot::open(directory)?;
    let output = local.path().join(name);
    match fs::symlink_metadata(&output) {
        Ok(_) => bail!("a file or folder with this name already exists; nothing was replaced"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let download = super::export_local::LocalRoot::open(&super::export_local::user_temp_dir()?)?;
    with_archive(rclone, pool, id, &download, |archive, payload| {
        local.install_new(name, |staged| write_verified(archive, payload, staged))
    })?;
    Ok(output)
}

#[cfg(windows)]
pub(crate) struct ShellCopy {
    output: super::export_local::PrivateDir,
    name: String,
}

#[cfg(windows)]
impl ShellCopy {
    pub(crate) fn path(&self) -> PathBuf {
        self.output.path().join(&self.name)
    }
}

#[cfg(windows)]
impl Drop for ShellCopy {
    fn drop(&mut self) {
        self.output.remove_generated(&self.name);
    }
}

/// Prepare an exact verified revision privately, before entering the OLE drag loop.
#[cfg(windows)]
pub(crate) fn prepare_shell_copy(
    rclone: &str,
    pool: &str,
    id: &str,
    name: &str,
) -> Result<ShellCopy> {
    validate_name(name)?;
    let temp = super::export_local::LocalRoot::open(&super::export_local::user_temp_dir()?)?;
    let copy = ShellCopy {
        output: temp.private_dir()?,
        name: name.into(),
    };
    let local = super::export_local::LocalRoot::open(copy.output.path())?;
    with_archive(rclone, pool, id, &temp, |archive, payload| {
        local.install_new(name, |file| write_verified(archive, payload, file))
    })?;
    Ok(copy)
}

fn validate_name(name: &str) -> Result<()> {
    crate::mount::history_bridge::valid_path(name)?;
    ensure!(!name.contains('/'), "export name must be a file name");
    Ok(())
}

pub(crate) enum BatchOutcome {
    Saved(PathBuf),
    Exists,
    Duplicate,
    Failed(String),
    Cancelled,
}

/// Keep the chosen directory pinned for the whole batch. Each exact
/// version is verified independently; no copy replaces an existing name.
pub(crate) fn save_batch(
    rclone: &str,
    pool: &str,
    files: &[(String, String)],
    folder: &Path,
    stop: &std::sync::atomic::AtomicBool,
    mut record: impl FnMut(&str, BatchOutcome),
) -> Result<()> {
    use std::sync::atomic::Ordering;
    let local = super::export_local::LocalRoot::open(folder)?;
    let temp = super::export_local::LocalRoot::open(&super::export_local::user_temp_dir()?)?;
    #[cfg(any(windows, target_os = "macos"))]
    local.check_staging_volume(&temp)?;
    let mut names = BTreeSet::new();
    for (path, id) in files {
        if stop.load(Ordering::Acquire) {
            record(path, BatchOutcome::Cancelled);
            continue;
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        let output = local.path().join(name);
        let result = (|| -> Result<BatchOutcome> {
            validate_name(name)?;
            if !names.insert(name.to_lowercase()) {
                return Ok(BatchOutcome::Duplicate);
            }
            local.check_path()?;
            match fs::symlink_metadata(&output) {
                Ok(_) => return Ok(BatchOutcome::Exists),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
            with_archive(rclone, pool, id, &temp, |archive, payload| {
                if stop.load(Ordering::Acquire) {
                    return Ok(BatchOutcome::Cancelled);
                }
                let mut cancelled = false;
                let copied = local.install_new(name, |file| {
                    write_verified(archive, payload, file)?;
                    cancelled = stop.load(Ordering::Acquire);
                    anyhow::ensure!(!cancelled, "copy cancelled");
                    Ok(())
                });
                match copied {
                    Ok(()) => Ok(BatchOutcome::Saved(output.clone())),
                    Err(_) if cancelled => Ok(BatchOutcome::Cancelled),
                    Err(error)
                        if error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists) =>
                    {
                        Ok(BatchOutcome::Exists)
                    }
                    Err(error) => Err(error),
                }
            })
        })();
        record(
            path,
            result.unwrap_or_else(|e| BatchOutcome::Failed(format!("{e:#}"))),
        );
    }
    Ok(())
}

fn with_archive<T>(
    rclone: &str,
    pool: &str,
    id: &str,
    root: &super::export_local::LocalRoot,
    action: impl FnOnce(&Path, &Payload) -> Result<T>,
) -> Result<T> {
    let loaded = super::load::from_cloud(rclone, pool, crate::utils::now_unix())?;
    ensure!(
        loaded.marks_verified,
        "could not verify the pool's purge and cleanup records"
    );
    let payload = payload(&loaded.history, id)?;
    let policy = super::load::pool_definition(pool)?;
    with_payload_archive(rclone, &policy, root, payload, |archive| {
        action(archive, payload)
    })
}

/// Use fresh protected downloads; a previous cache hit does not prove the
/// selected version is still available. Download a shared pack only once.
pub(super) fn checkpoint_payloads(
    rclone: &str,
    policy: &PoolDefinition,
    payloads: &BTreeMap<String, Payload>,
    mut consume: impl FnMut(&str, &Payload, &mut dyn FnMut(&mut dyn Write) -> Result<()>) -> Result<()>,
) -> Result<()> {
    let root = super::export_local::LocalRoot::open(&super::export_local::user_temp_dir()?)?;
    let mut groups = BTreeMap::<Vec<u8>, Vec<(&str, &Payload)>>::new();
    for (id, payload) in payloads {
        let key = serde_json::to_vec(&payload.manifest)?;
        groups.entry(key).or_default().push((id, payload));
    }
    for group in groups.values() {
        let manifest = group[0].1;
        with_payload_archive(rclone, policy, &root, manifest, |archive| {
            for (id, payload) in group {
                consume(id, payload, &mut |output| {
                    write_verified(archive, payload, output)
                })?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// Read the verified bytes of a bounded, already authorized collection entry.
/// Downloads use the same protected scratch and exact hash checks as export.
pub(crate) fn read_collection_preview(
    rclone: &str,
    policy: &PoolDefinition,
    payload: &Payload,
) -> Result<Vec<u8>> {
    ensure!(
        payload.size <= 256 * 1024 && payload.manifest.original_size <= 16 * 1024 * 1024,
        "collection preview size limit exceeded"
    );
    let root = super::export_local::LocalRoot::open(&super::export_local::user_temp_dir()?)?;
    with_payload_archive(rclone, policy, &root, payload, |archive| {
        let mut bytes = Vec::with_capacity(payload.size as usize);
        write_verified(archive, payload, &mut bytes)?;
        Ok(bytes)
    })
}

pub(super) fn with_payload_archive<T>(
    rclone: &str,
    policy: &PoolDefinition,
    root: &super::export_local::LocalRoot,
    payload: &Payload,
    action: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    let scratch = root.private_dir()?;
    let manifest = scratch.path().join("manifest.json");
    let archive = scratch.path().join("archive.bin");
    let result = (|| {
        fs::write(&manifest, serde_json::to_vec(&payload.manifest)?)?;
        let manifest_name = manifest.to_str().context("manifest path is not UTF-8")?;
        crate::commands::get(
            rclone,
            manifest_name,
            &archive,
            policy.workers,
            policy.retries,
        )?;
        action(&archive)
    })();
    for file in [
        "archive.bin",
        "archive.bin.rpool.resume.json",
        "manifest.json",
    ] {
        scratch.remove_generated(file);
    }
    result
}

#[cfg(test)]
fn verified_output(
    archive: &Path,
    payload: &Payload,
    private: &Path,
) -> Result<tempfile::NamedTempFile> {
    let mut staged = tempfile::NamedTempFile::new_in(private)?;
    write_verified(archive, payload, staged.as_file_mut())?;
    staged.as_file().sync_all()?;
    Ok(staged)
}

pub(super) fn write_verified(archive: &Path, payload: &Payload, staged: &mut dyn Write) -> Result<()> {
    let mut source = File::open(archive)?;
    let end = payload
        .offset()
        .checked_add(payload.size)
        .context("invalid revision byte range")?;
    if end > source.metadata()?.len() {
        bail!("incomplete revision archive");
    }
    // Packed revisions share an archive. Export only this revision's slice.
    source.seek(SeekFrom::Start(payload.offset()))?;
    let mut hash = blake3::Hasher::new();
    let mut left = payload.size;
    let mut buffer = vec![0_u8; 1 << 20];
    while left != 0 {
        let n = left.min(buffer.len() as u64) as usize;
        source.read_exact(&mut buffer[..n])?;
        hash.update(&buffer[..n]);
        staged.write_all(&buffer[..n])?;
        left -= n as u64;
    }
    if hash.finalize().to_hex().as_str() != payload.hash {
        bail!("revision bytes do not match their expected hash");
    }
    Ok(())
}

#[cfg(test)]
fn install(staged: tempfile::NamedTempFile, output: &Path) -> Result<()> {
    staged
        .persist_noclobber(output)
        .map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
fn install_verified(archive: &Path, payload: &Payload, output: &Path) -> Result<()> {
    let temp = verified_output(archive, payload, output.parent().unwrap())?;
    install(temp, output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_batch_never_replaces_an_existing_name() {
        use std::sync::atomic::AtomicBool;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        fs::write(path.join("a.txt"), b"existing").unwrap();
        let files = [
            ("one/a.txt".into(), "a".repeat(64)),
            ("two/a.txt".into(), "b".repeat(64)),
        ];
        let mut outcomes = Vec::new();
        save_batch(
            "unused",
            "not-loaded",
            &files,
            &path,
            &AtomicBool::new(false),
            |name, result| {
                assert!(matches!(
                    (name, result),
                    ("one/a.txt", BatchOutcome::Exists) | ("two/a.txt", BatchOutcome::Duplicate)
                ));
                outcomes.push(name.to_owned());
            },
        )
        .unwrap();
        assert_eq!(outcomes, ["one/a.txt", "two/a.txt"]);
        assert_eq!(fs::read(path.join("a.txt")).unwrap(), b"existing");
    }

    #[test]
    fn version_export_checks_exact_slice_and_never_clobbers() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("archive");
        let output = root.path().join("copy");
        let mut payload =
            super::super::source_v6::fixture::event("pc", "file", &[], Some("revision"))
                .content
                .unwrap();
        payload.pack = Some(serde_json::from_value(serde_json::json!({"offset": 5})).unwrap());
        fs::write(&source, b"priorrevisionnext").unwrap();
        install_verified(&source, &payload, &output).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"revision");
        fs::write(&output, b"my editor's copy").unwrap();
        assert!(install_verified(&source, &payload, &output).is_err());
        assert_eq!(fs::read(&output).unwrap(), b"my editor's copy");
        let corrupt = root.path().join("corrupt");
        payload.hash = "0".repeat(64);
        assert!(install_verified(&source, &payload, &corrupt).is_err());
        assert!(!corrupt.exists());
    }
}
