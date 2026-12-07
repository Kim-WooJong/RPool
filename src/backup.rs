//! Manual file-level incremental backup of local folders into a named RPool pool.
mod archive;
mod local;
mod model;
#[cfg(test)]
mod tests;

use crate::drive_history::export_local::{LocalRoot, PrivateDir};
use crate::models::Manifest;
use anyhow::{bail, ensure, Context, Result};
use archive::{Catalog, Store};
use clap::{Args, Subcommand};
use model::{Blob, Entry, Snapshot, INDEX_LIMIT};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

/// Command line entry independent from drive versions and workspace backups.
#[derive(Args, Debug)]
pub(crate) struct BackupArgs {
    /// Destination (or recovery source) named pool.
    #[arg(long)]
    pool: String,
    /// Stable backup set name, unique per PC folder in this pool.
    #[arg(long)]
    name: String,
    #[command(subcommand)]
    /// One explicitly requested backup or recovery operation.
    command: BackupCommand,
}

/// No scheduled writes, expiry or deletion in v1.
#[derive(Subcommand, Debug)]
enum BackupCommand {
    /// Save a new snapshot, reusing unchanged file data from the previous one.
    Create {
        /// Local source folder (regular files and folders only).
        source: PathBuf,
    },
    /// List snapshot IDs discoverable from this pool, newest first.
    List,
    /// Restore the exact snapshot into a new folder, without replacing anything.
    Restore {
        /// Exact snapshot ID from 'backup list'.
        snapshot: String,
        /// Path to a new folder under an existing local parent.
        #[arg(long)]
        to: PathBuf,
    },
}

/// Identify the stable original name of a backup archive, including relocated copies.
pub(crate) fn is_backup_archive_name(name: &str) -> bool {
    model::blob_id(name)
        || name
            .strip_prefix("bki-v1-")
            .and_then(|rest| rest.rsplitn(3, '-').nth(2))
            .is_some_and(|job| model::check_job(job).is_ok() && model::snapshot_id(job, name))
}

/// Dispatch and print the observed result (an uncertain commit includes its id).
pub(crate) fn run(rclone: &str, args: BackupArgs) -> Result<()> {
    model::check_job(&args.name)?;
    let store = Store::new(rclone, &args.pool)?;
    match args.command {
        BackupCommand::Create { source } => create(&store, &args.name, &source),
        BackupCommand::List => {
            let catalog = store.catalog(&args.name, false)?;
            for id in catalog.indices.keys().rev() {
                println!("{id}");
            }
            Ok(())
        }
        BackupCommand::Restore { snapshot, to } => restore(&store, &args.name, &snapshot, &to),
    }
}

/// A scratch object has only known, operation-generated sidecars; don't recursively delete.
struct ScratchFile<'a> {
    /// Owner of the protected scratch directory.
    dir: &'a PrivateDir,
    /// Exact generated local filename.
    name: String,
}

impl<'a> ScratchFile<'a> {
    /// Create a cleanup guard for this filename (not an output at the source).
    fn new(dir: &'a PrivateDir, name: &str) -> Self {
        Self {
            dir,
            name: name.to_owned(),
        }
    }

    /// Path private to this invocation.
    fn path(&self) -> PathBuf {
        self.dir.path().join(&self.name)
    }
}

impl Drop for ScratchFile<'_> {
    fn drop(&mut self) {
        for suffix in [
            "",
            ".rpool.json",
            ".rpool.upload.json",
            ".rpool.upload.state.json",
            ".rpool.resume.json",
        ] {
            self.dir.remove_generated(&format!("{}{suffix}", self.name));
        }
    }
}

/// Like a full backup in the index, incremental only in physical file uploads.
fn create(store: &Store<'_>, name: &str, path: &Path) -> Result<()> {
    let root = local::source_root(path)?;
    store.check_destinations()?;
    let scratch = local::scratch()?;
    let catalog = store.catalog(name, true)?;
    let previous = catalog
        .indices
        .last_key_value()
        .map(|(id, copies)| load_index(store, &scratch, name, id, copies))
        .transpose()?;
    let mut known: BTreeMap<(u64, String), (String, bool)> = BTreeMap::new();
    if let Some(previous) = previous {
        for entry in previous.entries.into_values() {
            if let Entry::File(Blob {
                archive: Some(id),
                size,
                hash,
            }) = entry
            {
                known.insert((size, hash), (id, false));
            }
        }
    }
    let mut entries = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut uploaded = 0usize;
    let mut reused = 0usize;
    let mut index_estimate = 0usize;
    local::walk(&root, |relative, file| {
        model::check_path(relative)?;
        ensure!(
            seen.insert(relative.to_lowercase()),
            "case-colliding source path: {relative:?}"
        );
        // Bound scan memory even before the final serialized size check.
        index_estimate = index_estimate.saturating_add(relative.len() + 192);
        ensure!(
            index_estimate as u64 <= INDEX_LIMIT,
            "backup index would exceed its size limit"
        );
        let Some(file) = file else {
            entries.insert(relative.to_owned(), Entry::Directory);
            return Ok(());
        };
        let stage = ScratchFile::new(&scratch, "capture");
        let (size, hash) = local::capture(file, &stage.path())
            .with_context(|| format!("capture source file {relative:?}"))?;
        let archive = if size == 0 {
            None
        } else {
            let key = (size, hash.clone());
            let cached = known
                .get(&key)
                .map(|(id, verified)| -> Result<_> {
                    if *verified {
                        return Ok(Some(id.clone()));
                    }
                    let direct = store.direct_blob(id, size);
                    if let Ok(Some(manifest)) = &direct {
                        if store.reusable(manifest, &hash)? {
                            return Ok(Some(id.clone()));
                        }
                    }
                    for manifest in store.moved_blobs(&catalog, id, size) {
                        if store.reusable(manifest, &hash)? {
                            return Ok(Some(id.clone()));
                        }
                    }
                    // A missing object may be replaced with a fresh archive; an unknown read is not absence.
                    direct?;
                    Ok(None)
                })
                .transpose()?
                .flatten();
            let id = if let Some(id) = cached {
                reused += 1;
                id
            } else {
                let id = model::new_blob_id()?;
                let input = ScratchFile::new(&scratch, &id);
                fs::rename(stage.path(), input.path())?;
                store
                    .put(&input.path(), &id)
                    .with_context(|| format!("upload {relative:?}"))?;
                uploaded += 1;
                id
            };
            known.insert(key, (id.clone(), true));
            Some(id)
        };
        entries.insert(
            relative.to_owned(),
            Entry::File(Blob {
                archive,
                size,
                hash,
            }),
        );
        Ok(())
    })?;
    let id = model::new_snapshot_id(name)?;
    let snapshot = Snapshot {
        version: 1,
        job: name.to_owned(),
        id: id.clone(),
        entries,
    };
    model::validate(&snapshot, name, &id)?;
    let payload = serde_json::to_vec(&snapshot)?;
    ensure!(
        payload.len() as u64 <= INDEX_LIMIT,
        "backup index exceeds size limit"
    );
    let input = ScratchFile::new(&scratch, &id);
    File::create_new(input.path())?.write_all(&payload)?;
    // The index manifest is the only discoverability record, written after all file archives.
    if let Err(error) = store.put(&input.path(), &id) {
        return Err(error.context(format!(
            "snapshot publication not confirmed: {id}; inspect with backup list before retrying"
        )));
    }
    println!("snapshot={id} uploaded_files={uploaded} reused_files={reused}");
    Ok(())
}

/// Read/verify one complete encrypted snapshot, or fall back to a relocated copy.
fn load_index(
    store: &Store<'_>,
    scratch: &PrivateDir,
    name: &str,
    id: &str,
    copies: &[Manifest],
) -> Result<Snapshot> {
    let mut errors = Vec::new();
    for manifest in copies {
        let stage = ScratchFile::new(scratch, "index-download");
        let result = (|| -> Result<Snapshot> {
            store.get(manifest, &stage.path())?;
            let mut bytes = Vec::new();
            File::open(stage.path())?
                .take(INDEX_LIMIT + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() as u64 <= INDEX_LIMIT,
                "backup index exceeds size limit"
            );
            let snapshot = serde_json::from_slice(&bytes).context("invalid backup index")?;
            model::validate(&snapshot, name, id)?;
            Ok(snapshot)
        })();
        match result {
            Ok(snapshot) => return Ok(snapshot),
            Err(error) => errors.push(format!("{error:#}")),
        }
    }
    bail!("snapshot {id} cannot be read: {}", errors.join("; "))
}

/// Restore in parent-first order into a newly created tree; no content before validation.
fn restore(store: &Store<'_>, name: &str, id: &str, to: &Path) -> Result<()> {
    ensure!(
        model::snapshot_id(name, id),
        "invalid snapshot id for this backup NAME"
    );
    let scratch = local::scratch()?;
    let mut catalog = None;
    let direct = store.direct_index(id).and_then(|manifest| {
        let manifest = manifest.context("original index is absent")?;
        load_index(store, &scratch, name, id, std::slice::from_ref(&manifest))
    });
    let snapshot = match direct {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let found = store
                .catalog(name, false)
                .with_context(|| format!("direct snapshot lookup failed: {error:#}"))?;
            let copies = found
                .indices
                .get(id)
                .with_context(|| format!("snapshot {id} not accessible: {error:#}"))?;
            let snapshot = load_index(store, &scratch, name, id, copies)?;
            catalog = Some(found);
            snapshot
        }
    };
    let root = local::restore_root(to)?;
    restore_entries(store, &mut catalog, &scratch, &root, snapshot).with_context(|| {
        format!(
            "restore incomplete; only files verified so far may exist in {}",
            root.path().display()
        )
    })?;
    println!("restored_snapshot={id} to={}", root.path().display());
    Ok(())
}

/// Dispose of completed directory handles promptly; keep only the current ancestry anchored.
fn restore_entries(
    store: &Store<'_>,
    catalog: &mut Option<Catalog>,
    scratch: &PrivateDir,
    root: &LocalRoot,
    snapshot: Snapshot,
) -> Result<()> {
    // Sort component-wise, so a whole subtree is contiguous (unlike sorting slash strings).
    let mut entries: Vec<_> = snapshot.entries.into_iter().collect();
    entries.sort_by(|a, b| a.0.split('/').cmp(b.0.split('/')));
    let mut open: Vec<(String, LocalRoot)> = Vec::new();
    for (path, entry) in entries {
        let (parent, leaf) = path.rsplit_once('/').unwrap_or(("", &path));
        while open.last().is_some_and(|(path, _)| path != parent) {
            open.pop();
        }
        let target = if parent.is_empty() {
            root
        } else {
            &open.last().context("restore directory is not anchored")?.1
        };
        match entry {
            Entry::Directory => open.push((path.clone(), target.create_child(leaf)?)),
            Entry::File(blob) => {
                restore_file(store, &snapshot.job, catalog, scratch, target, leaf, &blob)
                    .with_context(|| format!("restore {path:?}"))?
            }
        }
    }
    Ok(())
}

/// Download and verify one private staged copy; failed candidates clean up their own staging.
fn verified_blob<'a>(
    store: &Store<'_>,
    scratch: &'a PrivateDir,
    manifest: &Manifest,
    blob: &Blob,
) -> Result<(ScratchFile<'a>, File)> {
    let stage = ScratchFile::new(scratch, "blob-download");
    store.get(manifest, &stage.path())?;
    ensure!(
        fs::metadata(stage.path())?.len() == blob.size
            && crate::utils::hash_file_range(&stage.path(), 0, blob.size)? == blob.hash,
        "backup file digest or size mismatch"
    );
    let file = File::open(stage.path())?;
    Ok((stage, file))
}

/// Exact blob reads never require a pool listing unless an original is unusable.
fn restore_file(
    store: &Store<'_>,
    name: &str,
    catalog: &mut Option<Catalog>,
    scratch: &PrivateDir,
    target: &LocalRoot,
    leaf: &str,
    blob: &Blob,
) -> Result<()> {
    let Some(id) = &blob.archive else {
        return target.install_new(leaf, |_| Ok(()));
    };
    let direct = store.direct_blob(id, blob.size).and_then(|manifest| {
        let manifest = manifest.context("original blob is absent")?;
        verified_blob(store, scratch, &manifest, blob)
    });
    let (_stage, mut file) = match direct {
        Ok(verified) => verified,
        Err(error) => {
            if catalog.is_none() {
                *catalog = Some(store.catalog(name, false)?);
            }
            let mut errors = vec![format!("{error:#}")];
            let mut verified = None;
            for manifest in
                store.moved_blobs(catalog.as_ref().expect("catalog was loaded"), id, blob.size)
            {
                match verified_blob(store, scratch, manifest, blob) {
                    Ok(result) => {
                        verified = Some(result);
                        break;
                    }
                    Err(error) => errors.push(format!("{error:#}")),
                }
            }
            verified
                .with_context(|| format!("backup blob {id} unavailable: {}", errors.join("; ")))?
        }
    };
    target.install_new(leaf, move |out| {
        ensure!(
            io::copy(&mut file, out)? == blob.size,
            "staged backup file changed"
        );
        Ok(())
    })
}
