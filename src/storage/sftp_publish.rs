//! Conditional publication of opaque bytes over an already authenticated, pinned SFTP stream.
//!
//! The caller owns transport startup, stderr drainage, deadlines/cancellation for both
//! directions (including flush), and teardown. In particular, use a hard operation deadline
//! even if the peer keeps making progress; blocking `Read`/`Write` alone cannot enforce one.
//! The canonical root and its private .rpool-stage must be provisioned on a filesystem
//! with atomic non-replacing hardlinks. Missing destination parents can be created below
//! that root. Trust the server and sole writable publishing account: SFTP v3 cannot
//! verify ACLs or make LSTAT/REALPATH checks race-proof.
//! We fsync the file, not the containing directory; this is not a crash-durability guarantee
//! for the final directory entry. Staged entries are left in place, on success or failure.

use anyhow::{anyhow, bail, ensure, Context, Result};
use std::collections::BTreeSet;
use std::fmt;
use std::io::{self, Read, Write};

const INIT: u8 = 1;
const VERSION: u8 = 2;
const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const WRITE: u8 = 6;
const LSTAT: u8 = 7;
const OPENDIR: u8 = 11;
const READDIR: u8 = 12;
const MKDIR: u8 = 14;
const REALPATH: u8 = 16;
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRS: u8 = 105;
const EXTENDED: u8 = 200;
const EXTENDED_REPLY: u8 = 201;

const FX_OK: u32 = 0;
const FX_EOF: u32 = 1;
const FX_NO_SUCH_FILE: u32 = 2;
const FX_FAILURE: u32 = 4;
const FX_OP_UNSUPPORTED: u32 = 8;
const FXF_READ: u32 = 0x01;
const FXF_WRITE: u32 = 0x02;
const FXF_CREAT: u32 = 0x08;
const FXF_EXCL: u32 = 0x20;
const ATTR_UIDGID: u32 = 0x02;
const ATTR_PERMISSIONS: u32 = 0x04;
const MODE_KIND: u32 = 0o170000;
const MODE_DIR: u32 = 0o040000;
const MODE_BITS: u32 = 0o7777;
const MAX_PACKET: usize = 256 * 1024;
const MAX_PATH: usize = 4096;
const MAX_LIST_ENTRIES: usize = 100_000;
const MAX_LIST_NAME_BYTES: usize = 8 * 1024 * 1024;
const CHUNK: usize = 32 * 1024;
const STAGE: &str = ".rpool-stage";
const FSYNC: &[u8] = b"fsync@openssh.com";
const HARDLINK: &[u8] = b"hardlink@openssh.com";
const STATVFS: &[u8] = b"statvfs@openssh.com";

/// Context on errors from `publish` (obtainable with `anyhow::Error::downcast_ref`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PublishError {
    /// The final hardlink request was not attempted; a staging entry may exist.
    NotDispatched,
    /// The hardlink was attempted without a successful acknowledgment. Even a
    /// valid generic failure may mean an existing destination: verify, never replay blindly.
    FinalUnknown,
}

impl fmt::Display for PublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotDispatched => "SFTP final link not dispatched",
            Self::FinalUnknown => "SFTP final outcome unconfirmed; verify without replacement",
        })
    }
}

/// An anchored parent or final entry was absent on its initial LSTAT.
#[derive(Debug)]
pub(crate) struct MissingFinal;

impl fmt::Display for MissingFinal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SFTP final object does not exist")
    }
}

impl std::error::Error for MissingFinal {}

/// Quota is optional independently of the required publish extensions.
#[derive(Debug)]
pub(crate) struct StatvfsUnavailable;

impl fmt::Display for StatvfsUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SFTP statvfs version 2 unavailable")
    }
}

impl std::error::Error for StatvfsUnavailable {}

pub(crate) struct Session<R: Read, W: Write> {
    read: R,
    write: W,
    root: String,
    owner: u32,
    statvfs_v2: bool,
    next_id: u32,
    usable: bool,
}

impl<R: Read, W: Write> Session<R, W> {
    pub(crate) fn open(mut read: R, mut write: W, root: &str) -> Result<Self> {
        validate_root(root)?;
        send_packet(&mut write, &[INIT, 0, 0, 0, 3]).context("send SFTP init")?;
        let packet = recv_packet(&mut read).context("receive SFTP version")?;
        let mut version = Decode(&packet);
        ensure!(
            version.take(1)? == [VERSION] && version.u32()? == 3,
            "expected SFTP v3"
        );
        let (mut hardlink, mut fsync) = (false, false);
        let mut statvfs_v2 = None;
        while !version.0.is_empty() {
            let name = version.string()?;
            let value = version.string()?;
            let seen = match name {
                HARDLINK => &mut hardlink,
                FSYNC => &mut fsync,
                STATVFS => {
                    // Only an unambiguous v2 advertisement enables this optional request.
                    statvfs_v2 = Some(statvfs_v2.is_none() && value == b"2");
                    continue;
                }
                _ => continue,
            };
            ensure!(
                !*seen && value == b"1",
                "ambiguous or unsupported SFTP extension version"
            );
            *seen = true;
        }
        ensure!(
            hardlink && fsync,
            "required SFTP hardlink/fsync extensions unavailable"
        );
        let mut this = Self {
            read,
            write,
            root: root.into(),
            owner: 0,
            statvfs_v2: statvfs_v2 == Some(true),
            next_id: 1,
            usable: true,
        };
        this.owner = this.check_root(root).context("validate SFTP root")?;
        Ok(this)
    }

    /// Read physical filesystem bytes for the canonical root validated by open.
    pub(crate) fn root_quota(&mut self) -> Result<(u64, u64)> {
        ensure!(self.statvfs_v2, StatvfsUnavailable);
        let mut args = strings(&[STATVFS, self.root.as_bytes()]);
        match self.call(EXTENDED, &mut args, EXTENDED_REPLY)? {
            Reply::Quota { total, free } => Ok((total, free)),
            Reply::Status(FX_OP_UNSUPPORTED) => Err(StatvfsUnavailable.into()),
            Reply::Status(code) => bail!("SFTP statvfs failed (status {code})"),
            _ => bail!("expected SFTP statvfs reply"),
        }
    }

    #[cfg(test)]
    pub(crate) fn publish(&mut self, final_key: &str, source: &mut dyn Read) -> Result<u64> {
        self.publish_prepared(final_key, source, &mut || Ok(()))
    }

    pub(crate) fn publish_prepared(
        &mut self,
        final_key: &str,
        source: &mut dyn Read,
        before_publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<u64> {
        let (size, request) = (|| -> Result<(u64, Request)> {
            let final_path = self.final_path(final_key)?;
            self.check_stage()?;
            self.walk_parents(final_key, true)?;
            let stage_dir = join(&self.root, STAGE)?;
            let mut random = [0u8; 16];
            getrandom::fill(&mut random).map_err(|e| anyhow!("SFTP staging randomness: {e}"))?;
            let name = data_encoding::HEXLOWER.encode(&random);
            let stage_path = join(&stage_dir, &name)?;
            let (size, want) = self
                .stage(&stage_path, source)
                .context("write SFTP stage")?;
            let mut actual = blake3::Hasher::new();
            let read_size = self
                .read_file(&stage_path, false, |len, bytes| {
                    ensure!(len <= size, "SFTP stage exceeds written length");
                    actual.update(bytes);
                    Ok(())
                })
                .context("read back SFTP stage")?;
            ensure!(
                read_size == size && actual.finalize() == want,
                "SFTP stage length or hash mismatch"
            );

            let mut args = strings(&[HARDLINK, stage_path.as_bytes(), final_path.as_bytes()]);
            Ok((size, self.prepare(EXTENDED, &mut args)?))
        })()
        .context(PublishError::NotDispatched)?;
        before_publish().context(PublishError::NotDispatched)?;
        // link(2) is the no-replace check. No separate existence probe may authorize
        // this write, and no failure can trigger rename, overwrite or cleanup here.
        self.exchange(request, STATUS)
            .and_then(Reply::ok)
            .context(PublishError::FinalUnknown)?;
        Ok(size)
    }

    /// Streams the opaque final bytes. The caller owns flushing the output and
    /// must discard partial output if this returns an error.
    pub(crate) fn read_final(&mut self, key: &str, out: &mut dyn Write) -> Result<u64> {
        let path = self.final_path(key)?;
        self.walk_parents(key, false)?;
        self.read_file(&path, true, |_, bytes| Ok(out.write_all(bytes)?))
    }

    /// First-level directory names only. READDIR does not authorize traversal:
    /// any later read/write independently validates the parent chain.
    pub(crate) fn list_root_dirs(&mut self) -> Result<Vec<String>> {
        let mut args = strings(&[self.root.as_bytes()]);
        let handle = self.call(OPENDIR, &mut args, HANDLE)?.bytes()?;
        let result = (|| {
            let mut dirs = BTreeSet::new();
            let (mut entries, mut name_bytes) = (0, 0);
            loop {
                match self.call(READDIR, &mut strings(&[&handle]), NAME)? {
                    Reply::Status(FX_EOF) => return Ok(dirs.into_iter().collect()),
                    Reply::DirectoryNames { seen, names } => {
                        entries += seen;
                        ensure!(entries <= MAX_LIST_ENTRIES, "too many SFTP root entries");
                        for name in names {
                            name_bytes += name.len();
                            ensure!(
                                name_bytes <= MAX_LIST_NAME_BYTES,
                                "SFTP root names exceed bounds"
                            );
                            dirs.insert(name);
                        }
                    }
                    Reply::Status(code) => bail!("SFTP READDIR failed (status {code})"),
                    _ => bail!("expected SFTP directory entries"),
                }
            }
        })();
        let close = self
            .call(CLOSE, &mut strings(&[&handle]), STATUS)
            .and_then(Reply::ok);
        let dirs = result?;
        close.context("close SFTP directory")?;
        Ok(dirs)
    }

    fn final_path(&self, key: &str) -> Result<String> {
        ensure!(
            key.len() <= MAX_PATH && clean_components(key),
            "ambiguous SFTP key"
        );
        ensure!(
            !key.split('/')
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(STAGE)),
            "reserved SFTP staging key"
        );
        join(&self.root, key)
    }

    fn check_root(&mut self, root: &str) -> Result<u32> {
        // A protected root is not enough if an earlier component can be replaced.
        let mut ancestors = vec![self.required_directory("/")?.0];
        for (end, _) in root.match_indices('/').skip(1) {
            ancestors.push(self.required_directory(&root[..end])?.0);
        }
        let (owner, _) = self.required_directory(root)?;
        ensure!(
            ancestors.into_iter().all(|uid| uid == 0 || uid == owner),
            "untrusted owner above SFTP root"
        );
        Ok(owner)
    }

    pub(crate) fn check_stage(&mut self) -> Result<()> {
        let stage = join(&self.root, STAGE)?;
        let (owner, mode) = self
            .required_directory(&stage)
            .context("validate SFTP staging directory")?;
        ensure!(
            owner == self.owner && mode == 0o700,
            "SFTP stage must be private and owned by root owner"
        );
        Ok(())
    }

    fn walk_parents(&mut self, key: &str, create: bool) -> Result<()> {
        let mut path = self.root.clone();
        let Some((parents, _)) = key.rsplit_once('/') else {
            return Ok(());
        };
        for part in parents.split('/') {
            path = join(&path, part)?;
            let (owner, _) = match self.directory(&path)? {
                Some(entry) => entry,
                None if !create => return Err(MissingFinal.into()),
                None => {
                    let mut args = strings(&[path.as_bytes()]);
                    args.extend(ATTR_PERMISSIONS.to_be_bytes());
                    args.extend(0o700u32.to_be_bytes());
                    let reply = self.call(MKDIR, &mut args, STATUS)?;
                    // OpenSSH v3 may report EEXIST as generic FAILURE. Accept it
                    // only if a fresh LSTAT+REALPATH proves an eligible directory.
                    if !matches!(reply, Reply::Status(FX_FAILURE)) {
                        reply.ok().context("create SFTP parent")?;
                    }
                    let entry = self.required_directory(&path)?;
                    ensure!(entry.1 == 0o700, "new SFTP parent is not private");
                    entry
                }
            };
            ensure!(owner == self.owner, "SFTP parent has a different owner");
        }
        Ok(())
    }

    fn required_directory(&mut self, path: &str) -> Result<(u32, u32)> {
        self.directory(path)?
            .context("required SFTP directory is missing")
    }

    fn directory(&mut self, path: &str) -> Result<Option<(u32, u32)>> {
        let reply = self.call(LSTAT, &mut strings(&[path.as_bytes()]), ATTRS)?;
        let attrs = match reply {
            Reply::Attrs(attrs) => attrs,
            Reply::Status(FX_NO_SUCH_FILE) => return Ok(None),
            _ => bail!("SFTP directory LSTAT failed"),
        };
        let owner = attrs.uid.context("missing SFTP directory owner")?;
        let mode = attrs.mode.context("missing SFTP directory mode")?;
        ensure!(mode & MODE_KIND == MODE_DIR, "SFTP path is not a directory");
        ensure!(mode & 0o022 == 0, "SFTP directory is group/world writable");
        self.check_canonical(path)?;
        Ok(Some((owner, mode & MODE_BITS)))
    }

    fn check_canonical(&mut self, path: &str) -> Result<()> {
        let mut args = strings(&[path.as_bytes()]);
        let received = self.call(REALPATH, &mut args, NAME)?.bytes()?;
        ensure!(received == path.as_bytes(), "noncanonical SFTP path");
        Ok(())
    }

    fn stage(&mut self, path: &str, source: &mut dyn Read) -> Result<(u64, blake3::Hash)> {
        self.with_file(
            path,
            FXF_WRITE | FXF_CREAT | FXF_EXCL,
            false,
            |this, handle| {
                let mut hash = blake3::Hasher::new();
                let mut total = 0u64;
                let mut buf = [0; CHUNK];
                loop {
                    let n = match source.read(&mut buf) {
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        result => result.context("read SFTP upload source")?,
                    };
                    if n == 0 {
                        break;
                    }
                    let chunk = buf.get(..n).context("invalid upload source read count")?;
                    let next = total
                        .checked_add(n as u64)
                        .context("SFTP length overflow")?;
                    let mut args = strings(&[handle]);
                    args.extend(total.to_be_bytes());
                    push_string(&mut args, chunk);
                    this.call(WRITE, &mut args, STATUS)?.ok()?;
                    hash.update(chunk);
                    total = next;
                }
                this.call(EXTENDED, &mut strings(&[FSYNC, handle]), STATUS)?
                    .ok()?;
                Ok((total, hash.finalize()))
            },
        )
    }

    fn read_file(
        &mut self,
        path: &str,
        final_read: bool,
        mut consume: impl FnMut(u64, &[u8]) -> Result<()>,
    ) -> Result<u64> {
        self.with_file(path, FXF_READ, final_read, |this, handle| {
            let mut offset = 0u64;
            loop {
                let mut args = strings(&[handle]);
                args.extend(offset.to_be_bytes());
                args.extend((CHUNK as u32).to_be_bytes());
                match this.call(READ, &mut args, DATA)? {
                    Reply::Status(FX_EOF) => return Ok(offset),
                    reply => {
                        let bytes = reply.bytes()?;
                        offset = offset
                            .checked_add(bytes.len() as u64)
                            .context("SFTP length overflow")?;
                        consume(offset, &bytes)?;
                    }
                }
            }
        })
    }

    fn with_file<T>(
        &mut self,
        path: &str,
        flags: u32,
        final_read: bool,
        work: impl FnOnce(&mut Self, &[u8]) -> Result<T>,
    ) -> Result<T> {
        let mut args = strings(&[path.as_bytes()]);
        args.extend(flags.to_be_bytes());
        if flags & FXF_CREAT != 0 {
            args.extend(ATTR_PERMISSIONS.to_be_bytes());
            args.extend(0o600u32.to_be_bytes());
        } else {
            args.extend(0u32.to_be_bytes());
        }
        if final_read {
            let entry = self.call(LSTAT, &mut strings(&[path.as_bytes()]), ATTRS)?;
            let attrs = match entry {
                Reply::Attrs(attrs) => attrs,
                Reply::Status(FX_NO_SUCH_FILE) => return Err(MissingFinal.into()),
                _ => bail!("SFTP final entry cannot be checked"),
            };
            let mode = attrs.mode.context("missing SFTP final file mode")?;
            ensure!(
                attrs.uid == Some(self.owner) && mode & MODE_KIND == 0o100000 && mode & 0o022 == 0,
                "SFTP final entry is not a protected regular file"
            );
            self.check_canonical(path)
                .context("validate SFTP final path")?;
        }
        // After seeing an entry, an OPEN failure is uncertain, not absence.
        let handle = self
            .call(OPEN, &mut args, HANDLE)?
            .bytes()
            .context("open SFTP file")?;
        let result = work(self, &handle);
        // Try CLOSE on e.g. local read/write failures, never on a desynchronized stream.
        let close = self
            .call(CLOSE, &mut strings(&[&handle]), STATUS)
            .and_then(Reply::ok);
        let value = result?;
        close.context("close SFTP file")?;
        Ok(value)
    }

    fn call(&mut self, kind: u8, args: &mut Vec<u8>, expected: u8) -> Result<Reply> {
        let request = self.prepare(kind, args)?;
        self.exchange(request, expected)
    }

    fn prepare(&mut self, kind: u8, args: &mut Vec<u8>) -> Result<Request> {
        ensure!(self.usable, "SFTP stream no longer synchronized");
        ensure!(args.len() <= MAX_PACKET - 5, "SFTP request too large");
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .context("SFTP request identifiers exhausted")?;
        let mut packet = Vec::with_capacity(5 + args.len());
        packet.push(kind);
        packet.extend(id.to_be_bytes());
        packet.append(args);
        Ok(Request { id, packet })
    }

    fn exchange(&mut self, request: Request, expected: u8) -> Result<Reply> {
        // After any stream or framing failure, including wrong id, the caller must
        // discard the stream. Status failures with valid framing leave it usable.
        self.usable = false;
        send_packet(&mut self.write, &request.packet).context("send SFTP request")?;
        let packet = recv_packet(&mut self.read).context("receive SFTP response")?;
        let mut body = Decode(&packet);
        let kind = body.take(1)?[0];
        ensure!(body.u32()? == request.id, "unexpected SFTP response id");
        let reply = match kind {
            STATUS => {
                let code = body.u32()?;
                body.string()?; // Do not surface untrusted server status text.
                body.string()?;
                ensure!(
                    matches!(code, 0..=5 | FX_OP_UNSUPPORTED)
                        && (code != FX_OK || expected == STATUS),
                    "unexpected SFTP status code"
                );
                Reply::Status(code)
            }
            HANDLE if expected == HANDLE => {
                let handle = body.string()?;
                ensure!(
                    !handle.is_empty() && handle.len() <= 256,
                    "invalid SFTP handle length"
                );
                Reply::Bytes(handle.to_vec())
            }
            DATA if expected == DATA => {
                let data = body.string()?;
                ensure!(
                    !data.is_empty() && data.len() <= CHUNK,
                    "invalid SFTP data length"
                );
                Reply::Bytes(data.to_vec())
            }
            ATTRS if expected == ATTRS => Reply::Attrs(body.attrs()?),
            EXTENDED_REPLY if expected == EXTENDED_REPLY => body.statvfs()?,
            NAME if expected == NAME && request.packet[0] == READDIR => body.directory_names()?,
            NAME if expected == NAME => {
                ensure!(body.u32()? == 1, "expected one SFTP canonical name");
                let path = body.string()?;
                body.string()?; // longname
                body.attrs()?;
                Reply::Bytes(path.to_vec())
            }
            _ => bail!("unexpected SFTP response type"),
        };
        ensure!(body.0.is_empty(), "trailing bytes in SFTP response");
        self.usable = true;
        Ok(reply)
    }
}

fn validate_root(root: &str) -> Result<()> {
    ensure!(
        root.len() <= MAX_PATH && root.strip_prefix('/').is_some_and(clean_components),
        "expected absolute, unambiguous SFTP root"
    );
    Ok(())
}

fn clean_components(path: &str) -> bool {
    !path.chars().any(|c| c == '\\' || c.is_control())
        && path.split('/').all(|p| !matches!(p, "" | "." | ".."))
}

fn join(parent: &str, child: &str) -> Result<String> {
    let parent = parent.trim_end_matches('/');
    ensure!(
        parent.len() + 1 + child.len() <= MAX_PATH,
        "SFTP path too long"
    );
    Ok(format!("{parent}/{child}"))
}

struct Request {
    id: u32,
    packet: Vec<u8>,
}

enum Reply {
    Status(u32),
    Bytes(Vec<u8>),
    Attrs(Attributes),
    Quota { total: u64, free: u64 },
    DirectoryNames { seen: usize, names: Vec<String> },
}

struct Attributes {
    uid: Option<u32>,
    mode: Option<u32>,
}

impl Reply {
    fn ok(self) -> Result<()> {
        match self {
            Self::Status(FX_OK) => Ok(()),
            Self::Status(code) => bail!("SFTP operation failed (status {code})"),
            _ => bail!("expected SFTP status"),
        }
    }

    fn bytes(self) -> Result<Vec<u8>> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            Self::Status(code) => bail!("SFTP operation failed (status {code})"),
            _ => bail!("expected SFTP bytes"),
        }
    }
}

fn send_packet(out: &mut impl Write, packet: &[u8]) -> Result<()> {
    out.write_all(&(packet.len() as u32).to_be_bytes())?;
    out.write_all(packet)?;
    out.flush()?;
    Ok(())
}

fn recv_packet(input: &mut impl Read) -> Result<Vec<u8>> {
    let mut length = [0u8; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    ensure!(
        (1..=MAX_PACKET).contains(&length),
        "invalid SFTP packet length"
    );
    let mut packet = vec![0u8; length];
    input.read_exact(&mut packet)?;
    Ok(packet)
}

fn strings(values: &[&[u8]]) -> Vec<u8> {
    let mut args = Vec::new();
    for value in values {
        push_string(&mut args, value);
    }
    args
}

fn push_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u32).to_be_bytes());
    out.extend(bytes);
}

struct Decode<'a>(&'a [u8]);

impl<'a> Decode<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (part, rest) = self
            .0
            .split_at_checked(n)
            .context("truncated SFTP response")?;
        self.0 = rest;
        Ok(part)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into()?))
    }

    fn statvfs(&mut self) -> Result<Reply> {
        // OpenSSH v2: eleven uint64 fields, after the type and request ID.
        ensure!(self.0.len() == 11 * 8, "invalid SFTP statvfs reply length");
        let _bsize = self.u64()?;
        let frsize = self.u64()?;
        let blocks = self.u64()?;
        let bfree = self.u64()?;
        let bavail = self.u64()?;
        let files = self.u64()?;
        let ffree = self.u64()?;
        let favail = self.u64()?;
        let _fsid = self.u64()?;
        let _flag = self.u64()?;
        let _namemax = self.u64()?;
        ensure!(frsize != 0 && blocks != 0, "zero SFTP statvfs quota");
        ensure!(
            bavail <= bfree && bfree <= blocks && favail <= ffree && ffree <= files,
            "inconsistent SFTP statvfs counters"
        );
        // Match rclone SFTP About: fragment size, and all free blocks (not Bavail).
        let total = frsize
            .checked_mul(blocks)
            .context("SFTP statvfs total overflow")?;
        let free = frsize
            .checked_mul(bfree)
            .context("SFTP statvfs free overflow")?;
        Ok(Reply::Quota { total, free })
    }

    fn string(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }

    fn attrs(&mut self) -> Result<Attributes> {
        let flags = self.u32()?;
        ensure!(flags & !0x8000_000f == 0, "unknown SFTP v3 attribute flags");
        if flags & 1 != 0 {
            self.take(8)?; // size
        }
        let uid = if flags & ATTR_UIDGID != 0 {
            let uid = self.u32()?;
            self.u32()?; // gid
            Some(uid)
        } else {
            None
        };
        let mode = if flags & ATTR_PERMISSIONS != 0 {
            Some(self.u32()?)
        } else {
            None
        };
        if flags & 8 != 0 {
            self.take(8)?; // atime and mtime
        }
        if flags & 0x8000_0000 != 0 {
            let count = self.u32()? as usize;
            ensure!(
                count <= self.0.len() / 8,
                "truncated SFTP extended attributes"
            );
            for _ in 0..count {
                self.string()?;
                self.string()?;
            }
        }
        Ok(Attributes { uid, mode })
    }

    fn directory_names(&mut self) -> Result<Reply> {
        let seen = self.u32()? as usize;
        // Every entry needs at least two string lengths and one attribute flag word.
        ensure!(
            seen > 0 && seen <= self.0.len() / 12,
            "invalid SFTP NAME entry count"
        );
        let mut names = Vec::new();
        for _ in 0..seen {
            let name = self.string()?;
            self.string()?; // longname is not authoritative metadata.
            let attrs = self.attrs()?;
            ensure!(
                !name.is_empty()
                    && name.len() <= MAX_PATH
                    && !name.contains(&b'/')
                    && !name.contains(&0),
                "invalid SFTP directory entry name"
            );
            let mode = attrs.mode.context("missing SFTP directory entry mode")?;
            let kind = mode & MODE_KIND;
            ensure!(kind != 0, "missing SFTP directory entry type");
            if kind != MODE_DIR
                || matches!(name, b"." | b"..")
                || name.eq_ignore_ascii_case(STAGE.as_bytes())
            {
                continue;
            }
            let name = std::str::from_utf8(name).context("non-UTF-8 SFTP directory name")?;
            ensure!(clean_components(name), "ambiguous SFTP directory name");
            names.push(name.to_owned());
        }
        Ok(Reply::DirectoryNames { seen, names })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    type Script = Session<Cursor<Vec<u8>>, Vec<u8>>;

    fn version(ext: &[&[u8]]) -> Vec<u8> {
        let mut packet = vec![VERSION, 0, 0, 0, 3];
        packet.extend(strings(ext));
        let mut stream = Vec::new();
        send_packet(&mut stream, &packet).unwrap();
        stream
    }

    fn reply(stream: &mut Vec<u8>, kind: u8, id: u32, body: &[u8]) {
        let mut packet = vec![kind];
        packet.extend(id.to_be_bytes());
        packet.extend(body);
        send_packet(stream, &packet).unwrap();
    }

    fn name(stream: &mut Vec<u8>, id: u32, path: &[u8]) {
        let mut body = 1u32.to_be_bytes().to_vec();
        body.extend(strings(&[path, b""]));
        body.extend([0; 4]);
        reply(stream, NAME, id, &body);
    }

    fn status(stream: &mut Vec<u8>, id: u32, code: u32) {
        let mut body = code.to_be_bytes().to_vec();
        body.extend([0; 8]);
        reply(stream, STATUS, id, &body);
    }

    const FIXTURE_UID: u32 = 501;

    fn attributes(uid: u32, mode: u32) -> Vec<u8> {
        [ATTR_UIDGID | ATTR_PERMISSIONS, uid, 0, mode]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect()
    }

    fn directory(stream: &mut Vec<u8>, id: u32, path: &[u8], uid: u32, mode: u32) {
        reply(stream, ATTRS, id, &attributes(uid, MODE_DIR | mode));
        name(stream, id + 1, path);
    }

    fn handshake() -> Vec<u8> {
        handshake_with(&[])
    }

    fn handshake_with(extensions: &[&[u8]]) -> Vec<u8> {
        let mut all: Vec<&[u8]> = vec![HARDLINK, b"1", FSYNC, b"1"];
        all.extend_from_slice(extensions);
        let mut wire = version(&all);
        directory(&mut wire, 1, b"/", 0, 0o755);
        directory(&mut wire, 3, b"/root", FIXTURE_UID, 0o755);
        wire
    }

    fn open(wire: Vec<u8>) -> Script {
        Session::open(Cursor::new(wire), Vec::new(), "/root").unwrap()
    }

    fn requests(session: &Script) -> Vec<Vec<u8>> {
        let mut wire = Cursor::new(&session.write);
        let mut packets = Vec::new();
        while wire.position() < session.write.len() as u64 {
            packets.push(recv_packet(&mut wire).unwrap());
        }
        packets
    }

    // Deliberately distinct block sizes and free/available counts.
    const QUOTA_FIELDS: [u64; 11] = [8192, 4096, 20, 7, 2, 40, 30, 29, 42, 1, 255];

    fn quota_body(fields: [u64; 11]) -> Vec<u8> {
        fields.into_iter().flat_map(u64::to_be_bytes).collect()
    }

    #[test]
    fn quota_uses_validated_root_and_rclone_block_fields() {
        let mut expected = vec![EXTENDED, 0, 0, 0, 5];
        expected.extend(strings(&[STATVFS, b"/root"]));
        // Bavail may be zero even if the filesystem still has reserved free space.
        for bavail in [2, 0] {
            let mut fields = QUOTA_FIELDS;
            fields[4] = bavail;
            let mut wire = handshake_with(&[STATVFS, b"2"]);
            reply(&mut wire, EXTENDED_REPLY, 5, &quota_body(fields));
            let mut session = open(wire);
            assert_eq!(session.root_quota().unwrap(), (4096 * 20, 4096 * 7));
            let sent = requests(&session);
            assert_eq!(sent.len(), 6);
            assert_eq!(sent[5], expected);
        }
    }

    #[test]
    fn unusable_statvfs_advertisement_does_not_prevent_listing() {
        let advertisements: &[&[&[u8]]] = &[
            &[],
            &[STATVFS, b"1"],
            &[STATVFS, b"2", STATVFS, b"2"],
            &[STATVFS, b"1", STATVFS, b"2"],
        ];
        for &extensions in advertisements {
            let mut wire = handshake_with(extensions);
            reply(&mut wire, HANDLE, 5, &strings(&[b"dir"]));
            status(&mut wire, 6, FX_EOF);
            status(&mut wire, 7, FX_OK);
            let mut session = open(wire);
            assert!(session.root_quota().unwrap_err().is::<StatvfsUnavailable>());
            assert!(session.list_root_dirs().unwrap().is_empty());
            let kinds: Vec<_> = requests(&session).iter().map(|p| p[0]).collect();
            assert_eq!(
                kinds,
                [INIT, LSTAT, REALPATH, LSTAT, REALPATH, OPENDIR, READDIR, CLOSE]
            );
        }
    }

    #[test]
    fn quota_rejects_malformed_frames_and_status_failures() {
        let exact = quota_body(QUOTA_FIELDS);
        let mut long = exact.clone();
        long.push(0);
        for (kind, id, body, expected) in [
            (
                EXTENDED_REPLY,
                5,
                &exact[..87],
                "invalid SFTP statvfs reply length",
            ),
            (
                EXTENDED_REPLY,
                5,
                long.as_slice(),
                "invalid SFTP statvfs reply length",
            ),
            (
                EXTENDED_REPLY,
                6,
                exact.as_slice(),
                "unexpected SFTP response id",
            ),
            (DATA, 5, exact.as_slice(), "unexpected SFTP response type"),
        ] {
            let mut wire = handshake_with(&[STATVFS, b"2"]);
            reply(&mut wire, kind, id, body);
            let mut session = open(wire);
            assert_eq!(session.root_quota().unwrap_err().to_string(), expected);
            assert!(!session.usable);
        }
        for (code, expected) in [
            (FX_OK, "unexpected SFTP status code"),
            (FX_FAILURE, "SFTP statvfs failed (status 4)"),
            (FX_OP_UNSUPPORTED, "SFTP statvfs version 2 unavailable"),
        ] {
            let mut wire = handshake_with(&[STATVFS, b"2"]);
            status(&mut wire, 5, code);
            let mut session = open(wire);
            let error = session.root_quota().unwrap_err();
            assert_eq!(error.to_string(), expected);
            assert_eq!(error.is::<StatvfsUnavailable>(), code == FX_OP_UNSUPPORTED);
        }
    }

    #[test]
    fn quota_keeps_a_full_volume_as_a_valid_zero_budget() {
        let mut fields = QUOTA_FIELDS;
        fields[3] = 0;
        fields[4] = 0;
        let mut wire = handshake_with(&[STATVFS, b"2"]);
        reply(&mut wire, EXTENDED_REPLY, 5, &quota_body(fields));
        assert_eq!(open(wire).root_quota().unwrap(), (4096 * 20, 0));
    }

    #[test]
    fn quota_rejects_unusable_counters() {
        for (index, value, expected) in [
            (1, 0, "zero SFTP statvfs quota"),
            (2, 0, "zero SFTP statvfs quota"),
            (1, u64::MAX, "SFTP statvfs total overflow"),
            (3, 21, "inconsistent SFTP statvfs counters"),
            (4, 8, "inconsistent SFTP statvfs counters"),
            (6, 41, "inconsistent SFTP statvfs counters"),
            (7, 31, "inconsistent SFTP statvfs counters"),
        ] {
            let mut fields = QUOTA_FIELDS;
            fields[index] = value;
            let mut wire = handshake_with(&[STATVFS, b"2"]);
            reply(&mut wire, EXTENDED_REPLY, 5, &quota_body(fields));
            assert_eq!(open(wire).root_quota().unwrap_err().to_string(), expected);
        }
    }

    #[test]
    fn stage_is_verified_before_one_no_replace_link() {
        for (readback, ack) in [
            (b"abc", Some(FX_OK)),
            (b"abc", Some(4)),
            (b"abc", None),
            (b"abd", None),
        ] {
            let mut wire = handshake();
            directory(&mut wire, 5, b"/root/.rpool-stage", FIXTURE_UID, 0o700);
            directory(&mut wire, 7, b"/root/objects", FIXTURE_UID, 0o755);
            reply(&mut wire, HANDLE, 9, &strings(&[b"w"]));
            for id in 10..=12 {
                status(&mut wire, id, FX_OK);
            }
            reply(&mut wire, HANDLE, 13, &strings(&[b"r"]));
            reply(&mut wire, DATA, 14, &strings(&[readback]));
            status(&mut wire, 15, FX_EOF);
            status(&mut wire, 16, FX_OK);
            if let Some(ack) = ack {
                status(&mut wire, 17, ack);
            }
            let mut session = open(wire);
            let result = session.publish("objects/final", &mut &b"abc"[..]);
            let packets = requests(&session);
            let mut kinds = vec![
                INIT, LSTAT, REALPATH, LSTAT, REALPATH, LSTAT, REALPATH, LSTAT, REALPATH, OPEN,
                WRITE, EXTENDED, CLOSE, OPEN, READ, READ, CLOSE,
            ];
            if readback == b"abc" {
                kinds.push(EXTENDED);
                let mut args = Decode(&packets[17][5..]);
                assert_eq!(args.string().unwrap(), HARDLINK);
                let stage = args.string().unwrap();
                assert_eq!(args.string().unwrap(), b"/root/objects/final");
                assert!(args.0.is_empty());
                assert!(stage.starts_with(b"/root/.rpool-stage/"));
                let mut open = Decode(&packets[9][5..]);
                assert_eq!(open.string().unwrap(), stage);
                assert_eq!(open.u32().unwrap(), FXF_WRITE | FXF_CREAT | FXF_EXCL);
                assert_eq!(Decode(&packets[11][5..]).string().unwrap(), FSYNC);
                if ack == Some(FX_OK) {
                    assert_eq!(result.unwrap(), 3);
                } else {
                    assert_eq!(
                        result.unwrap_err().downcast_ref::<PublishError>(),
                        Some(&PublishError::FinalUnknown)
                    );
                }
            } else {
                assert_eq!(
                    result.unwrap_err().downcast_ref::<PublishError>(),
                    Some(&PublishError::NotDispatched)
                );
            }
            assert_eq!(packets.iter().map(|p| p[0]).collect::<Vec<_>>(), kinds);
        }
    }

    #[test]
    fn failed_journal_hook_sends_no_final_link() {
        let mut wire = handshake();
        directory(&mut wire, 5, b"/root/.rpool-stage", FIXTURE_UID, 0o700);
        directory(&mut wire, 7, b"/root/objects", FIXTURE_UID, 0o700);
        reply(&mut wire, HANDLE, 9, &strings(&[b"w"]));
        for id in 10..=12 {
            status(&mut wire, id, FX_OK);
        }
        reply(&mut wire, HANDLE, 13, &strings(&[b"r"]));
        reply(&mut wire, DATA, 14, &strings(&[b"abc"]));
        status(&mut wire, 15, FX_EOF);
        status(&mut wire, 16, FX_OK);
        let mut session = open(wire);
        let err = session
            .publish_prepared("objects/final", &mut &b"abc"[..], &mut || {
                bail!("fixture journal flush failed")
            })
            .unwrap_err();
        assert_eq!(
            err.downcast_ref::<PublishError>(),
            Some(&PublishError::NotDispatched)
        );
        let packets = requests(&session);
        assert_eq!(packets.len(), 17);
        assert_eq!(packets[16][0], CLOSE);
    }

    #[test]
    fn only_confirmed_final_absence_is_typed_missing() {
        for lstat in [None, Some(FX_NO_SUCH_FILE), Some(3), Some(FX_OK)] {
            let mut wire = handshake();
            directory(&mut wire, 5, b"/root/objects", FIXTURE_UID, 0o755);
            match lstat {
                Some(FX_OK) => {
                    reply(&mut wire, ATTRS, 7, &attributes(FIXTURE_UID, 0o100600));
                    name(&mut wire, 8, b"/root/objects/final");
                    status(&mut wire, 9, FX_NO_SUCH_FILE);
                }
                Some(code) => status(&mut wire, 7, code),
                None => reply(&mut wire, ATTRS, 7, &attributes(FIXTURE_UID, 0o120777)),
            }
            let mut session = open(wire);
            let e = session
                .read_final("objects/final", &mut io::sink())
                .unwrap_err();
            assert_eq!(e.is::<MissingFinal>(), lstat == Some(FX_NO_SUCH_FILE));
            assert_eq!(
                requests(&session).iter().any(|p| p[0] == OPEN),
                lstat == Some(FX_OK)
            );
        }
    }

    #[test]
    fn missing_parent_is_read_only_not_found() {
        let mut wire = handshake();
        directory(&mut wire, 5, b"/root/archive", FIXTURE_UID, 0o755);
        status(&mut wire, 7, FX_NO_SUCH_FILE);
        let mut session = open(wire);
        let err = session
            .read_final("archive/shards/final", &mut io::sink())
            .unwrap_err();
        assert!(err.is::<MissingFinal>());
        let packets = requests(&session);
        assert_eq!(packets.len(), 8);
        assert_eq!(packets[7][0], LSTAT);
        assert_eq!(
            Decode(&packets[7][5..]).string().unwrap(),
            b"/root/archive/shards"
        );
    }

    #[test]
    fn missing_parent_walk_uses_private_mkdir_and_rechecks_each_component() {
        let mut wire = handshake();
        status(&mut wire, 5, FX_NO_SUCH_FILE);
        status(&mut wire, 6, FX_OK);
        directory(&mut wire, 7, b"/root/archive", FIXTURE_UID, 0o700);
        status(&mut wire, 9, FX_NO_SUCH_FILE);
        status(&mut wire, 10, FX_FAILURE); // Another trusted publisher won MKDIR.
        directory(&mut wire, 11, b"/root/archive/shards", FIXTURE_UID, 0o700);
        let mut session = open(wire);
        session.walk_parents("archive/shards/final", true).unwrap();
        let packets = requests(&session);
        assert_eq!(
            packets[5..].iter().map(|p| p[0]).collect::<Vec<_>>(),
            [LSTAT, MKDIR, LSTAT, REALPATH, LSTAT, MKDIR, LSTAT, REALPATH]
        );
        for (id, path) in [
            (6, &b"/root/archive"[..]),
            (10, &b"/root/archive/shards"[..]),
        ] {
            let mut args = Decode(&packets[id][5..]);
            assert_eq!(args.string().unwrap(), path);
            assert_eq!(args.u32().unwrap(), ATTR_PERMISSIONS);
            assert_eq!(args.u32().unwrap(), 0o700);
            assert!(args.0.is_empty());
        }
    }

    #[test]
    fn unsafe_directories_and_missing_stage_do_not_authorize_publication() {
        for entry in [
            None,
            Some((FIXTURE_UID, MODE_DIR | 0o755)),
            Some((0, MODE_DIR | 0o700)),
        ] {
            let mut wire = handshake();
            match entry {
                None => status(&mut wire, 5, FX_NO_SUCH_FILE),
                Some((uid, mode)) => {
                    reply(&mut wire, ATTRS, 5, &attributes(uid, mode));
                    name(&mut wire, 6, b"/root/.rpool-stage");
                }
            }
            let mut session = open(wire);
            let err = session
                .publish("archive/shards/final", &mut io::empty())
                .unwrap_err();
            assert_eq!(
                err.downcast_ref::<PublishError>(),
                Some(&PublishError::NotDispatched)
            );
            assert!(requests(&session)
                .iter()
                .all(|p| matches!(p[0], INIT | LSTAT | REALPATH)));
        }
        for (uid, mode, realpath) in [
            (FIXTURE_UID, 0o120777, &b"/root/archive"[..]),
            (FIXTURE_UID, MODE_DIR | 0o775, &b"/root/archive"[..]),
            (0, MODE_DIR | 0o700, &b"/root/archive"[..]),
            (FIXTURE_UID, MODE_DIR | 0o700, &b"/elsewhere"[..]),
        ] {
            let mut wire = handshake();
            reply(&mut wire, ATTRS, 5, &attributes(uid, mode));
            name(&mut wire, 6, realpath);
            let mut session = open(wire);
            let err = session
                .read_final("archive/final", &mut io::sink())
                .unwrap_err();
            assert!(!err.is::<MissingFinal>());
            assert!(requests(&session)
                .iter()
                .all(|p| matches!(p[0], INIT | LSTAT | REALPATH)));
        }
    }

    #[test]
    fn protected_root_rejects_unsafe_ancestors() {
        for (uid, mode) in [(0, 0o777), (FIXTURE_UID + 1, 0o755)] {
            let mut wire = version(&[HARDLINK, b"1", FSYNC, b"1"]);
            directory(&mut wire, 1, b"/", 0, 0o755);
            directory(&mut wire, 3, b"/parent", uid, mode);
            directory(&mut wire, 5, b"/parent/root", FIXTURE_UID, 0o755);
            assert!(Session::open(Cursor::new(wire), Vec::new(), "/parent/root").is_err());
        }
    }

    fn directory_names(entries: &[(&[u8], u32)]) -> Vec<u8> {
        let mut body = (entries.len() as u32).to_be_bytes().to_vec();
        for &(filename, mode) in entries {
            body.extend(strings(&[filename, b"untrusted longname"]));
            body.extend(attributes(FIXTURE_UID, mode));
        }
        body
    }

    #[test]
    fn root_list_is_first_level_directories_only_and_closes() {
        let mut wire = handshake();
        reply(&mut wire, HANDLE, 5, &strings(&[b"d"]));
        let dirs = MODE_DIR | 0o700;
        let body = directory_names(&[
            (b".", dirs),
            (b"..", dirs),
            (STAGE.as_bytes(), dirs),
            (b"file", 0o100600),
            (b"symlink", 0o120777),
            (b"archive-b", dirs),
        ]);
        reply(&mut wire, NAME, 6, &body);
        let body = directory_names(&[(b"archive-a", dirs)]);
        reply(&mut wire, NAME, 7, &body);
        status(&mut wire, 8, FX_EOF);
        status(&mut wire, 9, FX_OK);
        let mut session = open(wire);
        assert_eq!(
            session.list_root_dirs().unwrap(),
            ["archive-a", "archive-b"]
        );
        let packets = requests(&session);
        assert_eq!(
            packets[5..].iter().map(|p| p[0]).collect::<Vec<_>>(),
            [OPENDIR, READDIR, READDIR, READDIR, CLOSE]
        );
        assert_eq!(Decode(&packets[5][5..]).string().unwrap(), b"/root");
        for packet in &packets[6..] {
            assert_eq!(Decode(&packet[5..]).string().unwrap(), b"d");
        }
    }

    #[test]
    fn malformed_directory_frames_are_not_partial_listings() {
        let body = directory_names(&[(b"ok", MODE_DIR | 0o700)]);
        let mut trailing = body.clone();
        trailing.push(0);
        let mut missing_mode = 1u32.to_be_bytes().to_vec();
        missing_mode.extend(strings(&[b"ok", b""]));
        missing_mode.extend([0; 4]);
        for bad in [
            0u32.to_be_bytes().to_vec(),
            u32::MAX.to_be_bytes().to_vec(),
            directory_names(&[(b"sub/dir", MODE_DIR | 0o700)]),
            directory_names(&[(b"untyped", 0o700)]),
            body[..body.len() - 1].to_vec(),
            trailing,
            missing_mode,
        ] {
            let mut wire = handshake();
            reply(&mut wire, HANDLE, 5, &strings(&[b"d"]));
            reply(&mut wire, NAME, 6, &bad);
            let mut session = open(wire);
            assert!(session.list_root_dirs().is_err());
            assert_eq!(requests(&session).last().unwrap()[0], READDIR);
        }
    }

    #[test]
    fn strict_frames_reject_oversize_wrong_ids_and_missing_extension() {
        assert!(recv_packet(&mut &((MAX_PACKET + 1) as u32).to_be_bytes()[..]).is_err());
        let mut wire = version(&[HARDLINK, b"1", FSYNC, b"1"]);
        name(&mut wire, 2, b"/root");
        for wire in [wire, version(&[HARDLINK, b"1"])] {
            assert!(Session::open(Cursor::new(wire), Vec::new(), "/root").is_err());
        }
    }
}
