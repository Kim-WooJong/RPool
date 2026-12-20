//! Pinned restic operation shared by the command line and the desktop card.
use super::{
    checkpoint, inventory, paths::Selection, process, report, Action, Data, Problem, Request,
};
use crate::drive_history::export_local::PrivateDir;
use crate::models::sensitive::SensitiveBytes;
use crate::mount::offline::inspection as safe;
use std::fs::File;
use std::sync::atomic::AtomicBool;

/// Private scratch and input handles stay live until all subprocesses finish.
pub(super) struct Session<'a> {
    /// Immutable selections for one operation.
    pub req: &'a Request,
    /// Cooperative cancellation signal from the calling worker.
    pub cancel: &'a AtomicBool,
    /// Checked executable, credential handle and physical roots.
    pub selection: Selection,
    /// Isolated working directory, independent of both inputs.
    work: PrivateDir,
}

impl<'a> Session<'a> {
    /// Probe the pinned executable before handing it any credentials.
    pub fn open(req: &'a Request, cancel: &'a AtomicBool) -> Result<Self, Problem> {
        checkpoint(cancel)?;
        let selection = Selection::open(req, cancel)?;
        let work = selection.scratch()?;
        let version = process::version(req, work.path(), cancel)?;
        super::report::version(&version.0)?;
        Ok(Self {
            req,
            cancel,
            selection,
            work,
        })
    }

    /// Serialize cooperating RPool operations by the local config inode.
    /// This advisory lock is not a distributed or restic writer fence.
    pub fn exclusive(&self) -> Result<File, Problem> {
        let root = self.selection.repository();
        let file = safe::file(root, "config")
            .map_err(|_| Problem::Path)?
            .ok_or(Problem::Path)?;
        file.try_lock().map_err(|_| Problem::Busy)?;
        inventory::idle(root)?;
        Ok(file)
    }

    /// Verify both the physical inputs and the original repository generation.
    pub fn stable(&self) -> Result<(), Problem> {
        self.selection.recheck(self.req, self.cancel)?;
        self.selection.unchanged(self.cancel)
    }

    /// A read-only inspection cannot be a mutation receipt.
    pub fn read(&self, action: &Action) -> Result<Data, Problem> {
        self.selection.recheck(self.req, self.cancel)?;
        let bytes = process::observe(
            self.req,
            action,
            self.selection.password()?,
            self.work.path(),
            self.cancel,
        )?;
        let data = report::decode(action, &bytes.0)?;
        self.selection.finish(self.req, &data, self.cancel)?;
        checkpoint(self.cancel)?;
        Ok(data)
    }

    /// Complete list checked against physical snapshot objects.
    pub fn ids(&self) -> Result<Vec<String>, Problem> {
        let Data::Snapshots { entries } = self.read(&Action::Snapshots)? else {
            return Err(Problem::Output);
        };
        Ok(entries.into_iter().map(|s| s.id).collect())
    }

    /// After a mutation the caller must open a new selection for independent verification.
    pub fn step(&self, op: process::Step<'_>) -> Result<SensitiveBytes, Problem> {
        self.stable()?;
        process::operation(
            self.req,
            op,
            self.selection.password()?,
            self.work.path(),
            self.cancel,
        )
    }
}
