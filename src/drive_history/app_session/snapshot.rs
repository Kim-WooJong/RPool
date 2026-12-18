//! Stage data only. No IPC message can ask a worker to execute anything.
use super::{channel, current, owners, session_id, user_temp_dir, LocalRoot, PrivateDir};
use crate::drive_history::{export_local::identity, launch, open_copy, ops::Op, request};
use anyhow::{bail, ensure, Context, Result};
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[cfg(test)]
mod tests;

/// Own cleanup before sending anything. No path from a response is used.
/// Release the anchor before PrivateDir tries to remove the empty folder on Windows.
struct Slot {
    // Prevent inode recycling during review, but close before directory removal.
    pin: Option<File>,
    anchor: LocalRoot,
    directory: PrivateDir,
    name: String,
    gate: Option<File>,
    installed: Option<open_copy::Identity>,
    dispatched: bool,
}

impl Slot {
    fn new(parent: &LocalRoot, name: &str) -> Result<Self> {
        launch::classify(name)?;
        let directory = parent.private_dir()?;
        let anchor = LocalRoot::open(directory.path())?;
        Ok(Self {
            pin: None,
            anchor,
            directory,
            name: name.into(),
            gate: None,
            installed: None,
            dispatched: false,
        })
    }

    fn arm(&mut self) -> Result<()> {
        self.anchor.check_path()?;
        let gate = File::create_new(self.anchor.path().join(open_copy::GATE))?;
        self.gate.insert(gate).set_len(1)?;
        Ok(())
    }

    fn remove_if_same(&self, name: &str, expected: open_copy::Identity) {
        if let Ok(file) = open_copy::regular(&self.anchor, name) {
            if identity(&file).ok() == Some(expected) {
                self.directory.remove_generated(name);
            }
        }
    }

    /// Background thread only. Either the worker finished publication under
    /// this lock, or its last check will see a revoked gate (even if it opened
    /// the gate before cancellation and retained a handle after unlink).
    fn close_gate(&mut self) -> Result<open_copy::Receipt> {
        let gate = self.gate.take().context("missing Explorer copy gate")?;
        let id = identity(&gate)?;
        let closed = gate.lock().and_then(|()| gate.set_len(0));
        self.remove_if_same(open_copy::GATE, id);
        closed?;
        let record = open_copy::regular(&self.anchor, open_copy::PROOF)?;
        ensure!(
            record.metadata()?.len() <= 1024,
            "invalid Explorer copy proof"
        );
        let proof: open_copy::Proof = serde_json::from_reader((&record).take(1025))?;
        ensure!(proof.gate == id, "Explorer copy slot changed");
        self.installed = Some(proof.file);
        self.remove_if_same(open_copy::PROOF, identity(&record)?);
        Ok(proof.receipt)
    }

    fn confirm(&mut self, response: request::CopyWait) -> Result<open_copy::Receipt> {
        // Revoke and recover the generated inode even on an error, missing
        // response or invalid JSON. A local proof alone never authorizes use.
        let proof = self.close_gate();
        match response {
            request::CopyWait::Answer(answer) if answer.ok && answer.error.is_none() => {
                let receipt: open_copy::Receipt = serde_json::from_value(answer.value)?;
                ensure!(proof? == receipt, "Explorer copy receipt mismatch");
                Ok(receipt)
            }
            request::CopyWait::Answer(answer) => bail!(
                "{}",
                answer
                    .error
                    .unwrap_or_else(|| "unable to verify this file".into())
            ),
            _ => bail!("file preparation was not confirmed; nothing was launched"),
        }
    }

    fn pin(&self) -> Result<File> {
        let file = open_copy::regular(&self.anchor, &self.name)?;
        ensure!(
            Some(identity(&file)?) == self.installed,
            "Explorer copy changed"
        );
        Ok(file)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if self.gate.is_some() {
            let _ = self.close_gate();
        }
        if !self.dispatched {
            if let Some(id) = self.installed {
                self.remove_if_same(&self.name, id);
            }
        }
    }
}

pub(crate) struct Prepared {
    slot: Slot,
    pub(crate) receipt: open_copy::Receipt,
    /// Test builds can never reach the real OS opener; only this fake.
    #[cfg(test)]
    opener: Option<TestOpener>,
}

#[cfg(test)]
type TestOpener = std::sync::Arc<
    dyn Fn(&std::path::Path, &str, &str, u64, launch::Kind) -> Result<()> + Send + Sync,
>;

#[cfg(test)]
impl Prepared {
    pub(crate) fn for_test(
        parent: &std::path::Path,
        name: &str,
        bytes: &[u8],
        opener: impl Fn(&std::path::Path, &str, &str, u64, launch::Kind) -> Result<()>
            + Send
            + Sync
            + 'static,
    ) -> Result<Self> {
        use std::io::Write;
        let mut slot = Slot::new(&LocalRoot::open(parent)?, name)?;
        let mut file = File::create_new(slot.anchor.path().join(name))?;
        slot.installed = Some(identity(&file)?);
        file.write_all(bytes)?;
        let receipt = open_copy::Receipt {
            hash: blake3::hash(bytes).to_hex().to_string(),
            size: bytes.len() as u64,
        };
        slot.pin = Some(file);
        Ok(Self {
            slot,
            receipt,
            opener: Some(std::sync::Arc::new(opener)),
        })
    }

    pub(crate) fn staged_path(&self) -> std::path::PathBuf {
        self.slot.anchor.path().join(&self.slot.name)
    }
}

impl Prepared {
    pub(crate) fn hand_off(mut self, kind: launch::Kind) -> Result<()> {
        let slot = &mut self.slot;
        slot.pin()?;
        #[cfg(test)]
        {
            let open = self
                .opener
                .as_ref()
                .context("test build: no fake opener; the real OS opener is compiled out")?;
            slot.dispatched = true;
            open(
                slot.anchor.path(),
                &slot.name,
                &self.receipt.hash,
                self.receipt.size,
                kind,
            )
        }
        #[cfg(not(test))]
        {
            launch::launch_tracked(
                slot.anchor.path(),
                &slot.name,
                &self.receipt.hash,
                self.receipt.size,
                kind,
                slot.installed.context("missing approved file identity")?,
                &mut slot.dispatched,
            )
        }
    }
}

pub(crate) fn prepare_cancellable(
    rclone: &str,
    pool: &str,
    path: &str,
    revision: &str,
    session: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Prepared> {
    open_copy::check_cancel(cancel)?;
    crate::mount::namespace::valid_path(path)?;
    let name = path.rsplit('/').next().context("missing file name")?;
    let kind = launch::classify(name)?;
    let entries = owners(pool)?;
    ensure!(entries.len() <= 1, "ambiguous workspace");
    ensure!(
        session_id(pool).as_deref() == session,
        "workspace session changed"
    );
    let (mut slot, receipt) = if let Some(id) = session {
        let entry = entries
            .first()
            .filter(|e| e.frontend == "explorer" && e.id == id)
            .context("workspace is not ready")?;
        let endpoint = current()
            .filter(|e| e.entry == *entry)
            .context("workspace changed")?;
        let control = channel(entry)?;
        let mut slot = Slot::new(&endpoint.control, name)?;
        slot.arm()?;
        let leaf = slot
            .directory
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid staging slot")?;
        let op = Op::ExplorerOpen(open_copy::Request {
            session: id.into(),
            path: path.into(),
            revision: revision.into(),
            slot: leaf.into(),
        });
        open_copy::check_cancel(cancel)?;
        let ticket = request::send(&control, pool, &op)?;
        let root = request::root(&control);
        let answer = root.join("responses").join(format!("{ticket}.json"));
        let pending = root.join("requests").join(format!("{ticket}.json"));
        let working = pending.with_extension("working");
        let response =
            request::wait_for_receipt(&control, &ticket, Duration::from_secs(3600), true, || {
                let alive = crate::monitor::registry::pid_alive(entry.pid);
                // An atomically published but unreadable/mismatched answer is not
                // going to improve. wait_copy rechecks it once before returning.
                let active = alive
                    && !cancel.load(Ordering::Acquire)
                    && session_id(pool).as_deref() == Some(id)
                    && !answer.exists()
                    && (pending.exists() || working.exists());
                (active, alive)
            });
        let receipt = slot.confirm(response)?;
        (slot, receipt)
    } else {
        let _lease = crate::config_sync::location_use::acquire(false)?;
        let mut slot = Slot::new(&LocalRoot::open(&user_temp_dir()?)?, name)?;
        let (receipt, id) =
            open_copy::prepare_cloud(rclone, pool, path, revision, slot.anchor.path(), cancel)?;
        slot.installed = Some(id);
        (slot, receipt)
    };
    open_copy::check_cancel(cancel)?;
    let pin = slot.pin()?;
    ensure!(
        launch::valid_size(kind, receipt.size) && pin.metadata()?.len() == receipt.size,
        "invalid Explorer copy size"
    );
    ensure!(
        session_id(pool).as_deref() == session,
        "workspace changed while preparing the file"
    );
    slot.pin = Some(pin);
    Ok(Prepared {
        slot,
        receipt,
        #[cfg(test)]
        opener: None,
    })
}
