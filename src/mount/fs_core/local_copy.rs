//! Create a new drive file from a complete, verified local image. In contrast
//! to an ordinary native write handle, no partial generation is ever visible.
use super::FsCore;
use crate::mount::namespace::{random_id, valid_path, FolderEvidence, Intent, Namespace};
use crate::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

fn inside(child: &str, parent: &str) -> bool {
    child
        .strip_prefix(parent)
        .is_some_and(|tail| tail.starts_with('/'))
}

fn collision(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    a == b || inside(&a, &b) || inside(&b, &a)
}

fn check_target(
    state: &Namespace,
    open: &BTreeMap<String, (super::FileId, u64, String)>,
    evidence: &FolderEvidence,
    folder: &str,
    path: &str,
) -> Result<bool> {
    let folded = path.to_lowercase();
    let clashes = |candidate: &str| {
        let candidate = candidate.to_lowercase();
        candidate == folded || inside(&candidate, &folded) || inside(&folded, &candidate)
    };
    if !state.simple_copy_target(evidence, folder, path)? {
        let files = state.visible_file_paths()?;
        anyhow::ensure!(
            evidence.matches(state, folder, |p| files.contains(p))?,
            "the selected drive folder changed; review it again"
        );
        anyhow::ensure!(
            folder.is_empty()
                || state.directories.contains(folder)
                || files.iter().any(|file| inside(file, folder)),
            "the selected drive folder no longer exists"
        );
        if files.iter().any(|file| clashes(file)) || state.directories.iter().any(|dir| {
            let dir = dir.to_lowercase();
            dir == folded || inside(&dir, &folded)
        }) {
            return Ok(true);
        }
    }
    Ok(open.keys().any(|file| clashes(file))
        // Concurrent creates may have only peer-named visible branches.
        // Their reserved logical path still occupies the name.
        || state.full_projection()?.conflicts.iter().any(|conflict| clashes(&conflict.path))
        || state
            .pending
            .iter()
            .any(|intent| clashes(&intent.path)))
}

impl FsCore {
    /// A folder record does not overwrite a peer's file event.
    pub(crate) fn explorer_mkdir(
        &self,
        evidence: &FolderEvidence,
        parent: &str,
        name: &str,
        stopped: &AtomicBool,
    ) -> Result<()> {
        valid_path(name)?;
        anyhow::ensure!(!name.contains('/'), "a folder name is one component");
        if !parent.is_empty() {
            valid_path(parent)?;
        }
        let path = if parent.is_empty() {
            name.into()
        } else {
            format!("{parent}/{name}")
        };
        let _core = self.exclusive().map_err(|e| anyhow!("{e}"))?;
        let open = self.unsealed().map_err(|e| anyhow!("{e}"))?;
        let logical = self.unsealed_write_paths().map_err(|e| anyhow!("{e}"))?;
        let mut state = self
            .drive
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        let established = parent.is_empty()
            || crate::mount::folders::heads(&state.folder_records, parent)
                .iter()
                .any(|id| state.folder_records[id].present);
        anyhow::ensure!(
            established,
            "open the root or an established folder before creating a folder"
        );
        let collides = check_target(&state, &open, evidence, parent, &path)?
            || logical.iter().any(|name| collision(name, &path))
            || state
                .pending
                .iter()
                .any(|intent| collision(&intent.event_path, &path))
            || crate::mount::folders::live_paths(&state.folder_records).any(|p| {
                let (p, path) = (p.to_lowercase(), path.to_lowercase());
                p == path || inside(&p, &path)
            });
        anyhow::ensure!(
            !collides,
            "the folder name is already in use; nothing changed"
        );
        anyhow::ensure!(!stopped.load(Ordering::Acquire), "the drive is stopping");
        let mut next = state.clone();
        next.add_folder(&path)?;
        if let Err(error) = next.save(&self.drive.root) {
            match Namespace::load_existing(&self.drive.root) {
                Ok(mut recovered) if recovered.device == state.device => {
                    recovered.worker.clone_from(&state.worker);
                    *state = recovered;
                    self.drive.publish.notify();
                }
                _ => {
                    state.fence_checkpoint_writes();
                    stopped.store(true, Ordering::Release);
                }
            }
            return Err(error
                .context("folder creation result is uncertain; check the drive before retrying"));
        }
        *state = next;
        self.drive.publish.notify();
        Ok(())
    }

    /// Returns true if a file was created, false for a name collision.
    /// The caller must serialize a request, and must not retry an uncertain
    /// durable result as a new request.
    pub(crate) fn copy_local_new(
        &self,
        evidence: &FolderEvidence,
        folder: &str,
        name: &str,
        source: &mut File,
        expected_len: u64,
        expected_hash: &str,
        stopped: &AtomicBool,
    ) -> Result<bool> {
        valid_path(name)?;
        anyhow::ensure!(!name.contains('/'), "copy requires one file name");
        let path = if folder.is_empty() {
            name.into()
        } else {
            valid_path(folder)?;
            format!("{folder}/{name}")
        };
        let check = || -> Result<bool> {
            let _core = self.exclusive().map_err(|e| anyhow!("{e}"))?;
            let open = self.unsealed().map_err(|e| anyhow!("{e}"))?;
            let state = self
                .drive
                .state
                .lock()
                .map_err(|_| anyhow!("namespace lock poisoned"))?;
            check_target(&state, &open, evidence, folder, &path)
        };
        if check()? {
            return Ok(false);
        }
        let id = random_id()?;
        let mut intent = Intent {
            id: id.clone(),
            path: path.clone(),
            event_path: path.clone(),
            parents: Vec::new(),
            spool: Some(id.clone()),
            size: expected_len,
            hash: expected_hash.into(),
            depends_on: None,
        };
        let _lease = self.drive.local_lease(&id);
        fs::create_dir(self.drive.root.join("spool").join(&id))?;
        let mut durability_started = false;
        let result = (|| {
            let mut output = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(self.drive.spool_path(&intent))?;
            let mut hash = blake3::Hasher::new();
            // Keep one byte for the trailing EOF check of an empty file.
            let mut buffer = vec![0; expected_len.clamp(1, 1 << 20) as usize];
            let mut left = expected_len;
            while left != 0 {
                anyhow::ensure!(!stopped.load(Ordering::Acquire), "the drive is stopping");
                let n = buffer.len().min(left.try_into().unwrap_or(usize::MAX));
                source.read_exact(&mut buffer[..n])?;
                self.drive.write_spool_bytes(&mut output, &buffer[..n])?;
                hash.update(&buffer[..n]);
                left -= n as u64;
            }
            anyhow::ensure!(
                source.read(&mut buffer[..1])? == 0
                    && hash.finalize().to_hex().as_str() == expected_hash,
                "local copy bytes changed before import"
            );
            output.sync_all()?;
            drop(output);
            let _core = self.exclusive().map_err(|e| anyhow!("{e}"))?;
            let open = self.unsealed().map_err(|e| anyhow!("{e}"))?;
            let mut state = self
                .drive
                .state
                .lock()
                .map_err(|_| anyhow!("namespace lock poisoned"))?;
            anyhow::ensure!(!stopped.load(Ordering::Acquire), "the drive is stopping");
            if check_target(&state, &open, evidence, folder, &path)? {
                return Ok(false);
            }
            let mut next = state.clone();
            intent.parents = state.heads_at(&path)?;
            // A fresh create can follow a deletion, never resolve live heads.
            if intent
                .parents
                .iter()
                .any(|id| state.events[id].content.is_some())
            {
                return Ok(false);
            }
            if let Some(parent) = intent.parents.first().and_then(|id| next.events.get(id)) {
                intent.event_path = parent.path.clone();
            }
            durability_started = true;
            self.drive
                .record_intent(&intent)
                .context("copy result uncertain: recording the local intent")?;
            next.pending.push(intent.clone());
            next.save(&self.drive.root)
                .context("copy result uncertain: saving the drive namespace")?;
            *state = next;
            self.drive.upload.notify();
            Ok(true)
        })();
        if !durability_started {
            self.drive.discard_unsealed(&intent)?;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::fs_core::Access;
    use crate::mount::virtual_drive::{fixture, fixture_reopen};

    fn source(bytes: &[u8]) -> File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.rewind().unwrap();
        file
    }

    fn evidence(core: &FsCore, folder: &str) -> FolderEvidence {
        FolderEvidence::observe(&core.drive.state.lock().unwrap(), folder).unwrap()
    }

    fn copy(
        core: &FsCore,
        evidence: &FolderEvidence,
        folder: &str,
        name: &str,
        bytes: &[u8],
        expected: &[u8],
    ) -> Result<bool> {
        core.copy_local_new(
            evidence,
            folder,
            name,
            &mut source(bytes),
            expected.len() as u64,
            blake3::hash(expected).to_hex().as_str(),
            &AtomicBool::new(false),
        )
    }

    #[test]
    fn local_copy_publishes_verified_bytes_only_and_never_replaces() {
        let root = tempfile::tempdir().unwrap();
        let core = FsCore::new(Arc::new(fixture(root.path()))).unwrap();
        core.drive.create_directory("docs").unwrap();
        let token = evidence(&core, "docs");
        assert!(copy(&core, &token, "docs", "short", b"bad", b"longer").is_err());
        assert!(copy(&core, &token, "docs", "corrupt", b"bad", b"non").is_err());
        assert!(core.lookup("docs/short").is_err());
        assert!(core.lookup("docs/corrupt").is_err());
        assert_eq!(fs::read_dir(root.path().join("spool")).unwrap().count(), 0);
        assert!(copy(&core, &token, "docs", "Paper", b"original", b"original").unwrap());
        core.drive.create_directory("unrelated").unwrap();
        assert!(copy(&core, &token, "docs", "Next", b"new", b"new").unwrap());
        assert!(!copy(&core, &token, "docs", "paper", b"other", b"other").unwrap());
        drop(core);
        let reopened = FsCore::new(Arc::new(fixture_reopen(root.path()))).unwrap();
        let handle = reopened
            .open("docs/Paper", Access::Read, false, false)
            .unwrap();
        assert_eq!(reopened.read_at(handle, 0, 20).unwrap(), b"original");
        assert!(reopened.lookup("docs/Next").is_ok());
    }

    #[test]
    fn local_copy_does_not_take_an_unsealed_native_name_or_recreate_a_folder() {
        let root = tempfile::tempdir().unwrap();
        let core = FsCore::new(Arc::new(fixture(root.path()))).unwrap();
        let handle = core
            .open(
                "File",
                Access::Write {
                    truncate: true,
                    append: false,
                },
                true,
                true,
            )
            .unwrap();
        core.write_at(handle, 0, b"writer").unwrap();
        let root_evidence = evidence(&core, "");
        assert!(!copy(&core, &root_evidence, "", "file", b"drop", b"drop").unwrap());
        core.drive.create_directory("docs").unwrap();
        let stale = evidence(&core, "docs");
        assert!(core.drive.remove_directory("docs").unwrap());
        core.drive.create_directory("docs").unwrap();
        assert!(copy(&core, &stale, "docs", "child", b"drop", b"drop").is_err());
        assert_eq!(core.read_at(handle, 0, 20).unwrap(), b"writer");
        core.release(handle).unwrap();
    }

    #[test]
    fn local_copy_recreating_a_name_follows_the_tombstone_not_a_stale_read() {
        use crate::mount::{shared_model::Event, virtual_tests::content};
        let root = tempfile::tempdir().unwrap();
        let core = FsCore::new(Arc::new(fixture(root.path()))).unwrap();
        let path = "same.txt";
        let old = Event {
            moved: None,
            version: 1,
            device: "other".into(),
            worker: "peer".into(),
            path: path.into(),
            parents: vec![],
            content: Some(content(b"")),
        };
        let old_id = old.id().unwrap();
        let removed = Event {
            parents: vec![old_id.clone()],
            content: None,
            ..old.clone()
        };
        let removed_id = removed.id().unwrap();
        {
            let mut state = core.drive.state.lock().unwrap();
            state.version = 6;
            state.events.insert(old_id.clone(), old);
            state.events.insert(removed_id.clone(), removed);
            state.bases.insert(path.into(), vec![old_id]);
        }
        assert!(copy(&core, &FolderEvidence::Root, "", path, b"fresh", b"fresh").unwrap());
        let state = core.drive.state.lock().unwrap();
        assert_eq!(state.pending.last().unwrap().parents, [removed_id]);
    }

    #[test]
    fn explorer_shared_move_cannot_assume_peer_destination_is_empty() {
        use crate::mount::{
            shared_model::{reduce, Event},
            virtual_tests::content,
        };
        let event = |device: &str, path: &str| Event {
            moved: None,
            version: 1,
            device: device.into(),
            worker: device.into(),
            path: path.into(),
            parents: vec![],
            content: Some(content(b"")),
        };
        let moved = event("a", "dst");
        let moved_id = moved.id().unwrap();
        for remote in ["DST", "dst/child"] {
            let other = event("b", remote);
            let other_id = other.id().unwrap();
            assert!(reduce(&BTreeMap::from([(moved_id.clone(), moved.clone())])).is_ok());
            assert!(reduce(&BTreeMap::from([(other_id.clone(), other.clone())])).is_ok());
            assert!(reduce(&BTreeMap::from([
                (moved_id.clone(), moved.clone()),
                (other_id, other)
            ]))
            .is_err());
        }
    }

    #[test]
    fn explorer_mkdir_does_not_replace_existing_names_or_stale_parent() {
        let root = tempfile::tempdir().unwrap();
        let core = FsCore::new(Arc::new(fixture(root.path()))).unwrap();
        let stop = AtomicBool::new(false);
        core.explorer_mkdir(&FolderEvidence::Root, "", "Docs", &stop)
            .unwrap();
        assert!(core
            .explorer_mkdir(&FolderEvidence::Root, "", "docs", &stop)
            .is_err());
        let parent = evidence(&core, "Docs");
        assert!(core.drive.remove_directory("Docs").unwrap());
        core.explorer_mkdir(&FolderEvidence::Root, "", "Docs", &stop)
            .unwrap();
        assert!(core
            .explorer_mkdir(&parent, "Docs", "child", &stop)
            .is_err());
        assert!(core.lookup("Docs/child").is_err());
        let parent = evidence(&core, "Docs");
        core.explorer_mkdir(&parent, "Docs", "child", &stop)
            .unwrap();
        assert!(core.lookup("Docs/child").unwrap().directory);
    }

    #[test]
    fn local_copy_does_not_resolve_hidden_concurrent_creates() {
        use crate::mount::{shared_model::Event, virtual_tests::content};
        let root = tempfile::tempdir().unwrap();
        let core = FsCore::new(Arc::new(fixture(root.path()))).unwrap();
        let path = "same.txt";
        {
            let mut state = core.drive.state.lock().unwrap();
            state.version = 6;
            for peer in ["alice", "bob"] {
                let event = Event {
                    moved: None,
                    version: 1,
                    device: format!("{peer}-device"),
                    worker: peer.into(),
                    path: path.into(),
                    parents: vec![],
                    content: Some(content(b"")),
                };
                state.events.insert(event.id().unwrap(), event);
            }
            let projected = state.full_projection().unwrap();
            assert!(!projected.files.contains_key(path));
            assert_eq!(projected.files.len(), 2);
            assert_eq!(projected.conflicts[0].path, path);
        }
        for name in [path, "SAME.TXT"] {
            assert!(!copy(&core, &FolderEvidence::Root, "", name, b"new", b"new").unwrap());
        }
        let state = core.drive.state.lock().unwrap();
        assert!(state.pending.is_empty());
        let projected = state.full_projection().unwrap();
        assert_eq!(projected.files.len(), 2);
        assert_eq!(projected.conflicts[0].branches.len(), 2);
        assert_eq!(fs::read_dir(root.path().join("spool")).unwrap().count(), 0);
    }
}
