//! Read-only private recovery inputs shared by readiness and the operator.
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use anyhow::{ensure, Context};
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Keep both original handles live until the entire selection has been checked.
/// Filesystem identity prevents aliases and inode reuse, not device impersonation.
pub(super) struct Input<'a> {
    /// Original spelling, re-walked rather than trusting a canonicalized parent.
    path: &'a Path,
    /// Pinned private directory.
    parent: LocalRoot,
    /// Pinned private file, opened without following links.
    file: File,
    /// State before either input is read.
    before: Metadata,
}

impl<'a> Input<'a> {
    /// Pin the named private file outside configuration, without reading its contents.
    pub(super) fn open(path: &'a Path) -> anyhow::Result<Self> {
        safe::plain(path)?;
        // Path::file_name would silently treat a directory spelling as a file.
        ensure!(!path.as_os_str().as_encoded_bytes().ends_with(b"/"), "invalid leaf");
        let parent = safe::directory(path.parent().context("missing parent")?)?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("missing leaf")?;
        safe::owner_only(parent.directory(), true)?;
        crate::backup::transfer::outside_config(&parent.path().join(name), parent.path())?;
        let file = safe::file(&parent, name)?.context("missing input")?;
        safe::owner_only(&file, false)?;
        let before = file.metadata()?;
        ensure!(before.nlink() == 1, "linked input");
        Ok(Self {
            path,
            parent,
            file,
            before,
        })
    }

    /// Compare physical files, including case and Unicode aliases on macOS.
    pub(super) fn same_file(&self, other: &Self) -> bool {
        self.before.dev() == other.before.dev() && self.before.ino() == other.before.ino()
    }

    /// Repeat path, privacy and link checks after both reads. Include ctime to
    /// catch same-length edits even when the original mtime was restored.
    pub(super) fn recheck(&self) -> anyhow::Result<()> {
        let current = Self::open(self.path)?;
        let after = &current.before;
        ensure!(
            identity(self.parent.directory())? == identity(current.parent.directory())?
                && self.same_file(&current)
                && self.before.len() == after.len()
                && self.before.modified()? == after.modified()?
                && self.before.ctime() == after.ctime()
                && self.before.ctime_nsec() == after.ctime_nsec(),
            "input changed"
        );
        self.parent.check_path()
    }

    /// Never exceed the original length or the caller's bounded buffer.
    pub(super) fn read(&mut self, buf: &mut [u8]) -> anyhow::Result<usize> {
        let size = usize::try_from(self.before.len())?;
        ensure!(size > 0 && size <= buf.len(), "invalid input length");
        self.file.read_exact(&mut buf[..size])?;
        Ok(size)
    }
}
