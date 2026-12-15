//! `fuser::Filesystem` over `FsCore`. Paths come from the inode table; every
//! data operation goes through a core handle.
#[cfg(target_os = "macos")]
use super::bounded::Bounded;
use super::detached::Detached;
use super::errno::errno;
use super::inodes::Inodes;
use crate::mount::file_times::TimeChange;
use crate::mount::fs_core::{Access, Attr, FsCore, HandleId};
use crate::prelude::*;
use fuser::{
    Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo, LockOwner,
    OpenAccMode, OpenFlags, RenameFlags, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory,
    ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request, TimeOrNow, WriteFlags,
};
use std::ffi::OsStr;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, SystemTime};

/// Attribute and entry cache lifetime given to the kernel.
const TTL: Duration = Duration::from_secs(1);
/// Preferred I/O block size reported in attributes.
const BLOCK: u32 = 4096;
// `renameat2` flags on Linux; macFUSE forwards `renamex_np` flags instead.
#[cfg(target_os = "linux")]
/// Linux `renameat2` exchange flag.
const RENAME_EXCHANGE: u32 = libc::RENAME_EXCHANGE;
#[cfg(target_os = "linux")]
/// Linux `renameat2` no-replace flag.
const RENAME_NOREPLACE: u32 = libc::RENAME_NOREPLACE;
#[cfg(target_os = "macos")]
/// macOS `renamex_np` swap flag (exchange).
const RENAME_EXCHANGE: u32 = libc::RENAME_SWAP;
#[cfg(target_os = "macos")]
/// macOS `renamex_np` exclusive flag (no-replace).
const RENAME_NOREPLACE: u32 = libc::RENAME_EXCL;

/// The `fuser::Filesystem` implementation; created by `fuse::session` per mount.
pub(super) struct RpoolFs {
    /// State shared with requests answered off the session thread.
    shared: Arc<Shared>,
    /// Seals (`release`, `fsync`) replying off the request loop.
    seals: Detached,
    /// Reads, writes and resizes, which may wait for a cloud download,
    /// answered off the session thread within macFUSE's limit (`bounded`).
    #[cfg(target_os = "macos")]
    slow: Bounded,
}

/// The parts of [`RpoolFs`] every request needs.
pub(super) struct Shared {
    /// Shared filesystem core every operation goes through.
    core: Arc<FsCore>,
    /// Inode ↔ path table.
    inodes: Arc<Mutex<Inodes>>,
    /// Mounted read-only: mutations return `EROFS` and permissions drop write bits.
    read_only: bool,
    /// Owner uid reported for every entry (the mountpoint's owner).
    uid: u32,
    /// Owner gid reported for every entry (the mountpoint's owner).
    gid: u32,
    /// Mount start time: the timestamps of directories and of files whose
    /// version has no stored time (see `mount::file_times`).
    started: SystemTime,
}

impl std::ops::Deref for RpoolFs {
    type Target = Shared;
    fn deref(&self) -> &Shared {
        &self.shared
    }
}

/// `parent/name` drive path; rejects non-UTF-8, empty, `.`, `..` and names with `/`.
fn join(parent: &str, name: &OsStr) -> Result<String, Errno> {
    let name = name.to_str().ok_or(Errno::EINVAL)?;
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err(Errno::EINVAL);
    }
    Ok(if parent.is_empty() {
        name.into()
    } else {
        format!("{parent}/{name}")
    })
}
/// Core handle id of a FUSE file handle.
fn handle(fh: FileHandle) -> HandleId {
    HandleId(fh.0)
}

impl RpoolFs {
    /// Creates the filesystem; owner ids are taken from `mountpoint`.
    pub(super) fn new(core: Arc<FsCore>, mountpoint: &Path, read_only: bool) -> Result<Self> {
        let owner = fs::metadata(mountpoint).context("mountpoint must exist")?;
        let inodes = Arc::new(Mutex::new(Inodes::new()));
        let moved_inodes = inodes.clone();
        core.observe_path_moves(move |from, to, external| {
            let mut inodes = moved_inodes.lock().unwrap_or_else(|p| p.into_inner());
            if external {
                // The kernel didn't issue this rename. An old cached dentry
                // must not open the file at its new path until the TTL expires.
                inodes.forget_path(from);
                inodes.forget_path(to);
            } else {
                inodes.rename(from, to);
            }
        });
        Ok(Self {
            shared: Arc::new(Shared {
                core,
                inodes,
                read_only,
                uid: owner.uid(),
                gid: owner.gid(),
                started: SystemTime::now(),
            }),
            seals: Detached::default(),
            #[cfg(target_os = "macos")]
            slow: Bounded::default(),
        })
    }
    /// Answers a request that may wait for a cloud download: on macOS from a
    /// worker, with `expire` at the answer deadline (`bounded`); elsewhere
    /// inline on the session's threads.
    fn run_slow<R, T>(
        &self,
        reply: R,
        expire: impl FnOnce(R) + Send + 'static,
        work: impl FnOnce() -> T + Send + 'static,
        finish: impl FnOnce(R, T) + Send + 'static,
    ) where
        R: Send + 'static,
        T: 'static,
    {
        #[cfg(target_os = "macos")]
        self.slow.run(reply, expire, work, finish);
        #[cfg(not(target_os = "macos"))]
        {
            let _ = expire;
            finish(reply, work());
        }
    }
}

impl Shared {
    /// Locks the inode table, ignoring poisoning.
    fn inodes(&self) -> std::sync::MutexGuard<'_, Inodes> {
        self.inodes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    /// Drive path of `ino`, `ENOENT` if unknown.
    fn path(&self, ino: INodeNo) -> Result<String, Errno> {
        self.inodes().path(ino.0).ok_or(Errno::ENOENT)
    }
    /// Drive path of `name` inside directory inode `parent`.
    fn child(&self, parent: INodeNo, name: &OsStr) -> Result<String, Errno> {
        join(&self.path(parent)?, name)
    }
    /// `EROFS` on a read-only mount.
    fn writable(&self) -> Result<(), Errno> {
        if self.read_only {
            return Err(Errno::EROFS);
        }
        Ok(())
    }
    /// FUSE attributes for `attr` (fixed modes 0755/0644). Every timestamp
    /// is the version's time when it has one, else the mount start time.
    /// Access, change and creation times are not stored separately.
    fn attr(&self, ino: u64, attr: &Attr) -> FileAttr {
        let (kind, perm, nlink) = if attr.directory {
            (FileType::Directory, 0o755, 2)
        } else {
            (FileType::RegularFile, 0o644, 1)
        };
        let time = attr.modified.unwrap_or(self.started);
        FileAttr {
            ino: INodeNo(ino),
            size: attr.size,
            blocks: attr.size.div_ceil(512),
            atime: time,
            mtime: time,
            ctime: time,
            crtime: time,
            kind,
            perm: if self.read_only { perm & 0o555 } else { perm },
            nlink,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: BLOCK,
            flags: 0,
        }
    }
    /// Look up `path` and return its attributes with a (possibly new) inode.
    fn entry(&self, path: &str) -> Result<FileAttr, Errno> {
        let attr = self.core.lookup(path).map_err(errno)?;
        let ino = self.inodes().ino(path);
        Ok(self.attr(ino, &attr))
    }
    /// Pin a handle under the path gate before doing I/O that can block. The
    /// open core handle fences Explorer moves without stalling other lookups.
    /// `mtime` is applied through the same handle after the resize, before
    /// a temporary handle's release seals it, so it is kept with the version.
    fn truncate_inode(
        &self,
        ino: INodeNo,
        fh: Option<FileHandle>,
        size: u64,
        mtime: Option<SystemTime>,
    ) -> Result<FileAttr, Errno> {
        let (handle, temporary) = {
            let _identity = self.core.native_identity_guard();
            let path = self.path(ino)?;
            if let Some(fh) = fh {
                (handle(fh), false)
            } else {
                (
                    self.core
                        .open(
                            &path,
                            Access::Write {
                                truncate: false,
                                append: false,
                            },
                            false,
                            false,
                        )
                        .map_err(errno)?,
                    true,
                )
            }
        };
        let result = self
            .core
            .truncate(handle, size)
            .and_then(|()| match mtime {
                Some(time) => self.core.change_modified(
                    handle,
                    TimeChange::Set {
                        time,
                        sticky: false,
                    },
                ),
                None => Ok(()),
            })
            .map_err(errno)
            .and_then(|()| {
                let _identity = self.core.native_identity_guard();
                self.path(ino).and_then(|path| self.entry(&path))
            });
        if temporary {
            let released = self.core.release(handle).map_err(errno);
            result.and_then(|attr| released.map(|()| attr))
        } else {
            result
        }
    }
}

impl Filesystem for RpoolFs {
    fn destroy(&mut self) {
        // Every sealing reply is sent before the session ends; slow requests
        // get a bounded wait.
        self.seals.wait_idle();
        #[cfg(target_os = "macos")]
        self.slow.wait_idle();
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let result = {
            let _identity = self.core.native_identity_guard();
            self.child(parent, name).and_then(|p| self.entry(&p))
        };
        match result {
            Ok(attr) => reply.entry(&TTL, &attr, Generation(0)),
            Err(e) => reply.error(e),
        }
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        let result = {
            let _identity = self.core.native_identity_guard();
            self.path(ino).and_then(|p| self.entry(&p))
        };
        match result {
            Ok(attr) => reply.attr(&TTL, &attr),
            Err(e) => reply.error(e),
        }
    }

    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        _mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<fuser::BsdFileFlags>,
        reply: ReplyAttr,
    ) {
        // Mode, owner and access/change/creation times are not stored. A
        // modification time is kept per version (`mount::file_times`); a
        // read-only mount ignores it, as it ignored every time before.
        let mtime = mtime
            .filter(|_| !self.read_only)
            .map(|time| match time {
                TimeOrNow::SpecificTime(time) => time,
                TimeOrNow::Now => SystemTime::now(),
            });
        let Some(size) = size else {
            let result = {
                let _identity = self.core.native_identity_guard();
                self.path(ino).and_then(|p| {
                    if let Some(time) = mtime {
                        let change = TimeChange::Set {
                            time,
                            sticky: false,
                        };
                        match fh {
                            Some(fh) => self.core.change_modified(handle(fh), change),
                            None => self.core.set_modified_at(&p, time),
                        }
                        .map_err(errno)?;
                    }
                    self.entry(&p)
                })
            };
            return match result {
                Ok(attr) => reply.attr(&TTL, &attr),
                Err(e) => reply.error(e),
            };
        };
        if let Err(e) = self.writable() {
            return reply.error(e);
        }
        // A resize that keeps bytes copies the file first (maybe a download).
        let shared = self.shared.clone();
        self.run_slow(
            reply,
            |reply: ReplyAttr| reply.error(Errno::ETIMEDOUT),
            move || shared.truncate_inode(ino, fh, size, mtime),
            |reply, result| match result {
                Ok(attr) => reply.attr(&TTL, &attr),
                Err(e) => reply.error(e),
            },
        );
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        reply: ReplyEntry,
    ) {
        let result = (|| {
            let _identity = self.core.native_identity_guard();
            self.writable()?;
            let path = self.child(parent, name)?;
            self.core.mkdir(&path).map_err(errno)?;
            self.entry(&path)
        })();
        match result {
            Ok(attr) => reply.entry(&TTL, &attr, Generation(0)),
            Err(e) => reply.error(e),
        }
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let result = (|| {
            let _identity = self.core.native_identity_guard();
            self.writable()?;
            let path = self.child(parent, name)?;
            self.core.delete(&path).map_err(errno)?;
            self.inodes().forget_path(&path);
            Ok(())
        })();
        match result {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let result = (|| {
            let _identity = self.core.native_identity_guard();
            self.writable()?;
            let path = self.child(parent, name)?;
            self.core.rmdir(&path).map_err(errno)?;
            self.inodes().forget_path(&path);
            Ok(())
        })();
        match result {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        reply: ReplyEmpty,
    ) {
        let result = (|| {
            let _identity = self.core.native_identity_guard();
            self.writable()?;
            if flags.bits() & RENAME_EXCHANGE != 0 {
                return Err(Errno::EINVAL);
            }
            let from = self.child(parent, name)?;
            let to = self.child(newparent, newname)?;
            if flags.bits() & RENAME_NOREPLACE != 0 && self.core.lookup(&to).is_ok() {
                return Err(Errno::EEXIST);
            }
            self.core.rename(&from, &to).map_err(errno)?;
            Ok(())
        })();
        match result {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }

    fn open(&self, _req: &Request, ino: INodeNo, flags: OpenFlags, reply: ReplyOpen) {
        let result = (|| {
            let _identity = self.core.native_identity_guard();
            let path = self.path(ino)?;
            let access = match flags.acc_mode() {
                OpenAccMode::O_RDONLY => Access::Read,
                _ => {
                    self.writable()?;
                    Access::Write {
                        truncate: flags.0 & libc::O_TRUNC != 0,
                        append: flags.0 & libc::O_APPEND != 0,
                    }
                }
            };
            self.core.open(&path, access, false, false).map_err(errno)
        })();
        match result {
            Ok(h) => reply.opened(FileHandle(h.0), FopenFlags::empty()),
            Err(e) => reply.error(e),
        }
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        flags: i32,
        reply: ReplyCreate,
    ) {
        let result = (|| {
            let _identity = self.core.native_identity_guard();
            self.writable()?;
            let path = self.child(parent, name)?;
            let access = Access::Write {
                truncate: flags & libc::O_TRUNC != 0,
                append: flags & libc::O_APPEND != 0,
            };
            let h = self
                .core
                .open(&path, access, true, flags & libc::O_EXCL != 0)
                .map_err(errno)?;
            match self.entry(&path) {
                Ok(attr) => Ok((h, attr)),
                Err(e) => {
                    let _ = self.core.release(h);
                    Err(e)
                }
            }
        })();
        match result {
            Ok((h, attr)) => reply.created(
                &TTL,
                &attr,
                Generation(0),
                FileHandle(h.0),
                FopenFlags::empty(),
            ),
            Err(e) => reply.error(e),
        }
    }

    fn read(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        // A file that is not cached waits for its cloud download.
        let (core, fh) = (self.core.clone(), handle(fh));
        self.run_slow(
            reply,
            |reply: ReplyData| reply.error(Errno::ETIMEDOUT),
            move || core.read_at(fh, offset, size as usize),
            |reply, result| match result {
                Ok(bytes) => reply.data(&bytes),
                Err(e) => reply.error(errno(e)),
            },
        );
    }

    fn write(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        if self.read_only {
            return reply.error(Errno::EROFS);
        }
        // The first write into an existing file copies it (maybe a download).
        let (core, fh, data) = (self.core.clone(), handle(fh), data.to_vec());
        self.run_slow(
            reply,
            |reply: ReplyWrite| reply.error(Errno::ETIMEDOUT),
            move || core.write_at(fh, offset, &data),
            |reply, result| match result {
                Ok(n) => reply.written(n as u32),
                Err(e) => reply.error(errno(e)),
            },
        );
    }

    fn flush(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _lock_owner: LockOwner,
        reply: ReplyEmpty,
    ) {
        // `flush` runs on every close(2) of every duplicate descriptor, so a
        // shell's `open; dup2; close` would seal an empty file before the
        // write. Seal on `release` (last close) and `fsync` instead.
        match self.core.stat(handle(fh)) {
            Ok(_) => reply.ok(),
            Err(e) => reply.error(errno(e)),
        }
    }

    fn release(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        let (core, fh) = (self.core.clone(), handle(fh));
        let release = move || match core.release(fh) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(errno(e)),
        };
        // Only a write handle's last close seals; others reply inline.
        if self.core.writes(fh) {
            self.seals.run(release);
        } else {
            release();
        }
    }

    fn fsync(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        let (core, fh) = (self.core.clone(), handle(fh));
        self.seals.run(move || match core.fsync(fh) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(errno(e)),
        });
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let result = (|| {
            let _identity = self.core.native_identity_guard();
            let path = self.path(ino)?;
            let entries = self.core.readdir(&path).map_err(errno)?;
            let mut listing = vec![
                (ino.0, FileType::Directory, ".".to_string()),
                (ino.0, FileType::Directory, "..".to_string()),
            ];
            let mut inodes = self.inodes();
            for (name, attr) in entries {
                let child = join(&path, OsStr::new(&name))?;
                let kind = if attr.directory {
                    FileType::Directory
                } else {
                    FileType::RegularFile
                };
                listing.push((inodes.ino(&child), kind, name));
            }
            Ok(listing)
        })();
        match result {
            Ok(listing) => {
                for (index, (ino, kind, name)) in
                    listing.into_iter().enumerate().skip(offset as usize)
                {
                    if reply.add(INodeNo(ino), index as u64 + 1, kind, name) {
                        break;
                    }
                }
                reply.ok();
            }
            Err(e) => reply.error(e),
        }
    }

    // macOS (Finder, Spotlight, quarantine) probes extended attributes on
    // every file. RPool stores none: answer "no such attribute" / "not
    // supported" instead of ENOSYS, which would make macFUSE fall back to
    // AppleDouble `._*` files. Linux keeps fuser's defaults.
    #[cfg(target_os = "macos")]
    fn getxattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        _name: &OsStr,
        _size: u32,
        reply: fuser::ReplyXattr,
    ) {
        match self.path(ino) {
            Ok(_) => reply.error(Errno::NO_XATTR),
            Err(e) => reply.error(e),
        }
    }

    #[cfg(target_os = "macos")]
    fn listxattr(&self, _req: &Request, ino: INodeNo, size: u32, reply: fuser::ReplyXattr) {
        match self.path(ino) {
            Ok(_) if size == 0 => reply.size(0),
            Ok(_) => reply.data(&[]),
            Err(e) => reply.error(e),
        }
    }

    #[cfg(target_os = "macos")]
    fn setxattr(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _name: &OsStr,
        _value: &[u8],
        _flags: i32,
        _position: u32,
        reply: ReplyEmpty,
    ) {
        reply.error(Errno::ENOTSUP);
    }

    #[cfg(target_os = "macos")]
    fn removexattr(&self, _req: &Request, ino: INodeNo, _name: &OsStr, reply: ReplyEmpty) {
        match self.path(ino) {
            Ok(_) => reply.error(Errno::NO_XATTR),
            Err(e) => reply.error(e),
        }
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        let (used, total) = match self.core.statfs() {
            Some((used, Some(total))) => (used, total.max(used)),
            // Unverified capacity: report usage and no additional free space.
            _ => (0, 0),
        };
        let blocks = total.div_ceil(u64::from(BLOCK));
        let free = (total - used) / u64::from(BLOCK);
        reply.statfs(blocks, free, free, 0, 0, BLOCK, 255, BLOCK);
    }
}
