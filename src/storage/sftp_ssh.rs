//! Config-free OpenSSH launcher for one pinned SFTP route.
//!
//! Every connection runs exactly one explicit `ssh` executable with `-F none`,
//! one explicit identity file, one explicit known-hosts file, strict host-key
//! checking and batch mode, and no agent, proxy, control socket, forwarding,
//! TTY or shell: the remote side only receives the `sftp` subsystem request.
//!
//! Inputs are validated syntactically so that nothing reaches `ssh` that it
//! could expand (`%`, `~`, `${}`), split (whitespace, quotes, `#`) or
//! reinterpret (`user@host`, `host:port`, wildcards, shorthand IPv4). The three
//! local files are pinned by metadata at construction and re-checked before
//! every spawn. This module only inspects identity metadata, never key bytes.
//!
//! Each [`SshChannel`] owns its child process. A cancellable watchdog thread
//! enforces a hard session deadline by terminating that child (and only that
//! child), which unblocks protocol reads and writes on its pipes. Dropping the
//! channel cancels the watchdog, terminates the child if still running and
//! reaps it.

use anyhow::{anyhow, bail, ensure, Context, Result};
use std::ffi::OsString;
use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

#[cfg(windows)]
mod windows;

/// Read one protected local NTFS route file through its checked handle.
#[cfg(windows)]
pub(crate) fn read_windows_route_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    windows::read_route(path, limit)
}

/// A dedicated, trusted rclone is the local configuration reader only. Do not
/// resolve it on PATH or release either input handle before parsing finishes.
#[cfg(all(windows, feature="windows-strict-backup"))]
pub(crate) fn with_windows_config<T>(exe: &Path, config: &Path, read: impl FnOnce() -> Result<T>) -> Result<(T, blake3::Hash)> {
    windows::with_config(exe, config, read)
}

/// Default hard limit of one SSH session, from spawn to forced termination.
pub(crate) const DEFAULT_SESSION_DEADLINE: Duration = Duration::from_secs(30 * 60);
/// Shortest accepted session limit.
pub(crate) const MIN_SESSION_DEADLINE: Duration = Duration::from_secs(1);
/// Longest accepted session limit; no protocol session can block beyond it.
pub(crate) const MAX_SESSION_DEADLINE: Duration = Duration::from_secs(12 * 60 * 60);
/// Upper bound of the graceful exit wait in [`SshChannel::finish`].
const MAX_FINISH_GRACE: Duration = Duration::from_secs(10);
/// Poll interval while [`SshChannel::finish`] waits for a graceful exit.
const FINISH_POLL: Duration = Duration::from_millis(10);
/// TCP connect plus SSH banner timeout passed to `ssh`.
const CONNECT_TIMEOUT_SECS: u32 = 15;
/// Retained prefix of `ssh` stderr for diagnostics.
const STDERR_LIMIT: usize = 4096;
/// Longest accepted local path (UTF-8 bytes).
const MAX_PATH_BYTES: usize = 1024;

/// Fixed `-o` options. With `-F none` most of these are already defaults; they
/// are repeated so the trust and authentication policy is explicit in argv.
/// Only options with values accepted by OpenSSH 7.3+ (incl. Win32-OpenSSH 8.1)
/// are listed, so an older client does not reject the command line.
const FIXED_OPTIONS: &[&str] = &[
    "BatchMode=yes",
    "StrictHostKeyChecking=yes",
    "UpdateHostKeys=no",
    "CheckHostIP=no",
    "VerifyHostKeyDNS=no",
    "CanonicalizeHostname=no",
    "ProxyCommand=none",
    "ControlMaster=no",
    "ControlPath=none",
    "IdentitiesOnly=yes",
    "IdentityAgent=none",
    "CertificateFile=none",
    "AddKeysToAgent=no",
    "PreferredAuthentications=publickey",
    "PubkeyAuthentication=yes",
    "PasswordAuthentication=no",
    "KbdInteractiveAuthentication=no",
    "HostbasedAuthentication=no",
    "GSSAPIAuthentication=no",
    "ForwardAgent=no",
    "ForwardX11=no",
    "ClearAllForwardings=yes",
    "PermitLocalCommand=no",
    "Tunnel=no",
    "RequestTTY=no",
    "EscapeChar=none",
    "ConnectionAttempts=1",
    "ServerAliveInterval=15",
    "ServerAliveCountMax=3",
    "LogLevel=ERROR",
];

/// Environment variables passed through to `ssh`; everything else is cleared
/// (notably `SSH_AUTH_SOCK`, `SSH_ASKPASS*`, `DISPLAY`, `HOME`, `PATH`).
/// Winsock needs `SystemRoot` on Windows.
#[cfg(windows)]
const INHERITED_VARIABLES: &[&str] = &["SystemRoot", "windir"];
#[cfg(not(windows))]
const INHERITED_VARIABLES: &[&str] = &[];

/// Role of a pinned local file; selects the metadata policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Executable,
    Identity,
    KnownHosts,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Role::Executable => "ssh executable",
            Role::Identity => "SSH identity file",
            Role::KnownHosts => "SSH known-hosts file",
        }
    }

    /// Plausibility bound on the file size (metadata only).
    fn max_len(self) -> u64 {
        match self {
            Role::Executable => 256 << 20,
            Role::Identity => 64 << 10,
            Role::KnownHosts => 4 << 20,
        }
    }
}

/// Metadata snapshot of a pinned file; contents are never read.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(windows)]
    physical: windows::Physical,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    mode: u32,
    #[cfg(unix)]
    owner: u32,
    #[cfg(unix)]
    changed: (i64, i64),
}

/// One exact local file plus the metadata observed when it was pinned.
#[derive(Clone, Debug)]
struct PinnedFile {
    role: Role,
    path: PathBuf,
    stamp: FileStamp,
}

impl PinnedFile {
    fn pin(path: &Path, role: Role) -> Result<Self> {
        check_path_syntax(path, role.label())?;
        match role {
            Role::Executable => check_executable_name(path)?,
            Role::Identity => ensure!(
                path.extension().is_none_or(|e| e != "pub"),
                "SSH identity must be the private key file, not a .pub file"
            ),
            Role::KnownHosts => {}
        }
        let stamp = observe(path, role)?;
        Ok(Self {
            role,
            path: path.to_path_buf(),
            stamp,
        })
    }

    /// Per-run check: still the same exact regular file with the same metadata.
    fn verify(&self) -> Result<()> {
        let now = observe(&self.path, self.role)?;
        ensure!(
            now == self.stamp,
            "{} changed since this SSH route was pinned",
            self.role.label()
        );
        Ok(())
    }
}

// Do not follow a junction or probe a network redirector even during the
// initial metadata-only pin, before the caller requests a backup fingerprint.
#[cfg(windows)]
fn observe(path: &Path, role: Role) -> Result<FileStamp> {
    windows::observe(path, role)
}

/// Metadata policy plus exact-canonical-path check for one file.
#[cfg(not(windows))]
fn observe(path: &Path, role: Role) -> Result<FileStamp> {
    let label = role.label();
    let meta =
        std::fs::symlink_metadata(path).with_context(|| format!("{label} is not accessible"))?;
    ensure!(
        meta.file_type().is_file(),
        "{label} must be a regular file, not a link, directory or device"
    );
    ensure!(
        meta.len() > 0 && meta.len() <= role.max_len(),
        "{label} has an implausible size"
    );
    let stamp = platform_stamp(&meta, role)?;
    let canonical =
        std::fs::canonicalize(path).with_context(|| format!("{label} cannot be resolved"))?;
    ensure!(
        same_path(&canonical, path),
        "{label} must be given as its exact canonical path (no links in any component)"
    );
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    check_local_parents(path)?;
    #[cfg(target_os = "macos")]
    check_local_acl(path, &meta)?;
    Ok(stamp)
}

/// Every component is controlled by root/the invoking user. A sticky parent
/// cannot let another user replace the protected child owned by either one.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn check_local_parents(path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no arguments or preconditions.
    let user = unsafe { libc::geteuid() };
    for parent in path
        .ancestors()
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let meta = std::fs::symlink_metadata(parent).context("inspect SFTP trust path parent")?;
        ensure!(
            meta.is_dir()
                && (meta.uid() == 0 || meta.uid() == user)
                && (meta.mode() & 0o022 == 0 || meta.mode() & 0o1000 != 0),
            "SFTP trust path requires protected non-symlink parents"
        );
        #[cfg(target_os = "macos")]
        check_local_acl(parent, &meta)?;
    }
    Ok(())
}

/// Darwin extended ACLs can grant rights not reflected by POSIX mode bits.
/// Ignore deny-only entries, but reject any grant (including inherited grants).
#[cfg(target_os = "macos")]
pub(crate) fn check_local_acl(path: &Path, observed: &std::fs::Metadata) -> Result<()> {
    use std::ffi::c_void;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::ptr::null_mut;
    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> *mut c_void;
        fn acl_get_entry(
            acl: *mut c_void,
            index: libc::c_int,
            entry: *mut *mut c_void,
        ) -> libc::c_int;
        fn acl_get_tag_type(entry: *mut c_void, tag: *mut libc::c_int) -> libc::c_int;
        fn acl_free(acl: *mut c_void) -> libc::c_int;
    }
    struct Acl(*mut c_void);
    impl Drop for Acl {
        fn drop(&mut self) {
            // SAFETY: this wrapper owns exactly one non-null ACL allocation.
            unsafe { acl_free(self.0) };
        }
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_EVTONLY | libc::O_NONBLOCK)
        .open(path)
        .context("open SFTP trust metadata handle")?;
    let exact = |meta: &std::fs::Metadata| {
        (
            meta.dev(),
            meta.ino(),
            meta.mode(),
            meta.uid(),
            meta.ctime(),
            meta.ctime_nsec(),
        )
    };
    ensure!(
        exact(&file.metadata()?) == exact(observed),
        "SFTP trust path changed during inspection"
    );
    // SAFETY: live metadata descriptor, Darwin ACL_TYPE_EXTENDED.
    let raw = unsafe { acl_get_fd_np(file.as_raw_fd(), 0x100) };
    if raw.is_null() {
        let error = std::io::Error::last_os_error();
        ensure!(
            matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ENOATTR)),
            "cannot verify SFTP trust path ACL"
        );
    } else {
        let acl = Acl(raw);
        let mut index = 0; // ACL_FIRST_ENTRY
        loop {
            let mut entry = null_mut();
            // SAFETY: live ACL and writable out parameters.
            if unsafe { acl_get_entry(acl.0, index, &mut entry) } != 0 {
                ensure!(
                    std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL),
                    "cannot enumerate SFTP trust path ACL"
                );
                break;
            }
            let mut tag = 0;
            ensure!(
                unsafe { acl_get_tag_type(entry, &mut tag) } == 0 && tag == 2,
                "SFTP trust path has a grant in an extended ACL"
            );
            index = -1; // ACL_NEXT_ENTRY
        }
    }
    ensure!(
        exact(&file.metadata()?) == exact(observed),
        "SFTP trust path changed during ACL inspection"
    );
    Ok(())
}

#[cfg(unix)]
fn platform_stamp(meta: &std::fs::Metadata, role: Role) -> Result<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    let label = role.label();
    let mode = meta.mode() & 0o7777;
    match role {
        Role::Executable => ensure!(
            mode & 0o111 != 0 && mode & 0o022 == 0 && mode & 0o6000 == 0,
            "{label} must be executable, not setuid/setgid and not group/other writable"
        ),
        Role::Identity => ensure!(
            mode & 0o077 == 0,
            "{label} must not be accessible by group or others"
        ),
        Role::KnownHosts => ensure!(
            mode & 0o022 == 0,
            "{label} must not be group/other writable"
        ),
    }
    check_owner(meta.uid(), role)?;
    Ok(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        device: meta.dev(),
        inode: meta.ino(),
        mode,
        owner: meta.uid(),
        changed: (meta.ctime(), meta.ctime_nsec()),
    })
}

#[cfg(not(any(unix, windows)))]
fn platform_stamp(meta: &std::fs::Metadata, _role: Role) -> Result<FileStamp> {
    Ok(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

/// Trust files belong to the current user; the executable to it or root.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_owner(owner: u32, role: Role) -> Result<()> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    let allowed = owner == me || (role == Role::Executable && owner == 0);
    ensure!(
        allowed,
        "{} must be owned by the current user{}",
        role.label(),
        if role == Role::Executable {
            " or root"
        } else {
            ""
        }
    );
    Ok(())
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn check_owner(_owner: u32, _role: Role) -> Result<()> {
    Ok(())
}

/// Characters `ssh` passes through literally in `-i` and `-o ...=` values.
fn path_char_allowed(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '/' | '.' | '_' | '-' | '+' | '@')
        || (cfg!(windows) && matches!(c, '\\' | ':'))
}

/// Absolute, normalized, Unicode, no expandable or splitting characters.
fn check_path_syntax(path: &Path, label: &str) -> Result<()> {
    let text = path
        .to_str()
        .ok_or_else(|| anyhow!("{label} path must be valid Unicode"))?;
    ensure!(
        !text.is_empty() && text.len() <= MAX_PATH_BYTES,
        "{label} path is empty or too long"
    );
    ensure!(
        text.chars().all(path_char_allowed),
        "{label} path contains characters SSH could expand, quote or split"
    );
    ensure!(path.is_absolute(), "{label} path must be absolute");
    ensure!(
        path.components()
            .all(|c| !matches!(c, Component::CurDir | Component::ParentDir)),
        "{label} path must not contain . or .. components"
    );
    let normalized: PathBuf = path.components().collect();
    ensure!(
        normalized.as_os_str() == path.as_os_str(),
        "{label} path must be normalized (no repeated, mixed or trailing separators)"
    );
    check_platform_path(path, text, label)
}

#[cfg(windows)]
fn check_platform_path(path: &Path, text: &str, label: &str) -> Result<()> {
    use std::path::Prefix;
    let local_drive = matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    );
    ensure!(
        local_drive,
        "{label} path must start with a local drive letter (no UNC, verbatim or device paths)"
    );
    ensure!(
        !text[2..].contains(':'),
        "{label} path must not name an alternate data stream"
    );
    Ok(())
}

#[cfg(not(windows))]
fn check_platform_path(_path: &Path, _text: &str, _label: &str) -> Result<()> {
    Ok(())
}

#[cfg(not(windows))]
fn same_path(canonical: &Path, given: &Path) -> bool {
    canonical.as_os_str() == given.as_os_str()
}

/// Only an OpenSSH client binary name; rejects shells and wrappers.
fn check_executable_name(path: &Path) -> Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let matches = if cfg!(windows) {
        name.eq_ignore_ascii_case("ssh.exe")
    } else {
        name == "ssh"
    };
    ensure!(
        matches,
        "ssh executable must be the OpenSSH client binary named {}",
        if cfg!(windows) { "ssh.exe" } else { "ssh" }
    );
    Ok(())
}

/// A lowercase DNS name, canonical dotted-quad IPv4 or canonical IPv6 literal.
/// Rejects tokens, wildcards, `user@`, `:port`, brackets, zone ids, trailing
/// dots and numeric shorthand that resolvers would reinterpret.
fn check_host(host: &str) -> Result<()> {
    ensure!(
        !host.is_empty() && host.len() <= 253,
        "SSH host must be 1..=253 characters"
    );
    if host.contains(':') {
        let addr: Ipv6Addr = host
            .parse()
            .map_err(|_| anyhow!("SSH host must be a plain DNS name or IP address literal"))?;
        ensure!(
            addr.to_string() == host,
            "IPv6 SSH host must be written in canonical lowercase form"
        );
        ensure!(
            !addr.is_unspecified() && !addr.is_multicast(),
            "SSH host must be a unicast address"
        );
        return Ok(());
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels
        .iter()
        .all(|label| label.as_bytes().first().is_some_and(u8::is_ascii_digit))
    {
        let addr: Ipv4Addr = host
            .parse()
            .map_err(|_| anyhow!("numeric SSH host must be a dotted-quad IPv4 address"))?;
        ensure!(
            addr.to_string() == host,
            "IPv4 SSH host must be written in canonical dotted-quad form"
        );
        ensure!(
            !addr.is_unspecified() && !addr.is_broadcast() && !addr.is_multicast(),
            "SSH host must be a unicast address"
        );
        return Ok(());
    }
    for label in labels {
        ensure!(
            !label.is_empty() && label.len() <= 63,
            "SSH host has an empty or overlong DNS label"
        );
        ensure!(
            label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "SSH host must be a lowercase DNS name without wildcards, tokens or ports"
        );
        ensure!(
            !label.starts_with('-') && !label.ends_with('-'),
            "SSH host DNS labels must not start or end with '-'"
        );
    }
    Ok(())
}

/// Portable account name; nothing `ssh` could expand or split.
fn check_user(user: &str) -> Result<()> {
    ensure!(
        !user.is_empty() && user.len() <= 64,
        "SSH user must be 1..=64 characters"
    );
    let first = user.as_bytes()[0];
    ensure!(
        first.is_ascii_alphanumeric() || first == b'_',
        "SSH user must start with an ASCII letter, digit or '_'"
    );
    ensure!(
        user.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')),
        "SSH user may only contain ASCII letters, digits, '_', '.' and '-'"
    );
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Printable copy of retained `ssh` stderr (control characters blanked).
fn sanitize(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .map(|c| if c == '\n' || !c.is_control() { c } else { ' ' })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Config-free SSH arguments tied to one host, port, user, identity and trust
/// file. Cheap to clone; holds paths and metadata only, never key material.
#[derive(Clone, Debug)]
pub(crate) struct PinnedSsh {
    executable: PinnedFile,
    host: String,
    port: u16,
    user: String,
    identity: PinnedFile,
    known_hosts: PinnedFile,
    session_deadline: Duration,
    // Only backup callers request this policy. A clone cannot opt back out.
    #[cfg(windows)]
    backup: Arc<Mutex<windows::Policy>>,
}

impl PinnedSsh {
    /// Validate and pin one explicit route. All three paths must be absolute,
    /// normalized, canonical (no symlink anywhere) regular files.
    pub(crate) fn new(
        executable: &Path,
        host: &str,
        port: u16,
        user: &str,
        identity: &Path,
        known_hosts: &Path,
    ) -> Result<Self> {
        check_host(host)?;
        ensure!(port != 0, "SSH port must be 1..=65535");
        check_user(user)?;
        let executable = PinnedFile::pin(executable, Role::Executable)?;
        let identity = PinnedFile::pin(identity, Role::Identity)?;
        let known_hosts = PinnedFile::pin(known_hosts, Role::KnownHosts)?;
        ensure!(
            identity.path != known_hosts.path
                && identity.path != executable.path
                && known_hosts.path != executable.path
                && identity.stamp != known_hosts.stamp,
            "ssh executable, identity and known-hosts must be distinct files"
        );
        Ok(Self {
            executable,
            host: host.to_owned(),
            port,
            user: user.to_owned(),
            identity,
            known_hosts,
            session_deadline: DEFAULT_SESSION_DEADLINE,
            #[cfg(windows)]
            backup: Arc::default(),
        })
    }

    /// Replace the hard per-session deadline (bounded).
    pub(crate) fn with_session_deadline(mut self, limit: Duration) -> Result<Self> {
        ensure!(
            (MIN_SESSION_DEADLINE..=MAX_SESSION_DEADLINE).contains(&limit),
            "SSH session deadline must be between {MIN_SESSION_DEADLINE:?} and {MAX_SESSION_DEADLINE:?}"
        );
        self.session_deadline = limit;
        Ok(self)
    }

    pub(crate) fn session_deadline(&self) -> Duration {
        self.session_deadline
    }

    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn user(&self) -> &str {
        &self.user
    }

    /// Used only for source overlap checks, never for display or serialization.
    pub(crate) fn trust_inputs(&self) -> [&Path; 3] {
        [&self.executable.path, &self.identity.path, &self.known_hosts.path]
    }

    /// Stable id of the route parameters (host, port, user and the three
    /// exact paths) for route binding. Derived from parameters only, never
    /// from key contents; per-run file identity is checked by [`Self::connect`].
    pub(crate) fn route_id(&self) -> String {
        let port = self.port.to_be_bytes();
        let fields: [&[u8]; 7] = [
            b"rpool-sftp-ssh-route-v1",
            self.host.as_bytes(),
            &port,
            self.user.as_bytes(),
            self.executable.path.to_str().unwrap_or("").as_bytes(),
            self.identity.path.to_str().unwrap_or("").as_bytes(),
            self.known_hosts.path.to_str().unwrap_or("").as_bytes(),
        ];
        let mut hasher = blake3::Hasher::new();
        for field in fields {
            hasher.update(&(field.len() as u64).to_le_bytes());
            hasher.update(field);
        }
        hasher.finalize().to_hex().to_string()
    }

    /// Bind the backup policy to the exact SSH route, trust contents, and
    /// executable/identity metadata. The private key is never opened.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn backup_policy_fingerprint(&self) -> Result<blake3::Hash> {
        use std::fs::{self, Metadata, OpenOptions};
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

        fn snapshot(meta: &Metadata) -> [u64; 10] {
            [
                meta.dev(),
                meta.ino(),
                meta.len(),
                u64::from(meta.mode()),
                u64::from(meta.uid()),
                u64::from(meta.gid()),
                meta.mtime() as u64,
                meta.mtime_nsec() as u64,
                meta.ctime() as u64,
                meta.ctime_nsec() as u64,
            ]
        }

        fn checked_metadata(pin: &PinnedFile, meta: &Metadata) -> Result<[u64; 10]> {
            ensure!(
                meta.is_file() && platform_stamp(meta, pin.role)? == pin.stamp,
                "{} changed since this SSH route was pinned",
                pin.role.label()
            );
            Ok(snapshot(meta))
        }

        fn path_snapshot(pin: &PinnedFile) -> Result<[u64; 10]> {
            pin.verify()?;
            checked_metadata(pin, &fs::symlink_metadata(&pin.path)?)
        }

        let executable = path_snapshot(&self.executable)?;
        let identity = path_snapshot(&self.identity)?;
        let trust = &self.known_hosts;
        let trust_before = path_snapshot(trust)?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&trust.path)
            .context("could not open pinned SSH known-hosts file")?;
        ensure!(
            checked_metadata(trust, &file.metadata()?)? == trust_before,
            "SSH known-hosts file changed before hashing"
        );
        let limit = trust.role.max_len();
        let mut bytes = Vec::new();
        (&mut file).take(limit + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == trust.stamp.len
                && checked_metadata(trust, &file.metadata()?)? == trust_before
                && path_snapshot(trust)? == trust_before,
            "SSH known-hosts file changed during hashing"
        );
        ensure!(
            path_snapshot(&self.executable)? == executable
                && path_snapshot(&self.identity)? == identity,
            "SSH executable or identity changed during policy snapshot"
        );
        let mut digest = blake3::Hasher::new_derive_key("rpool fixed backup SSH policy v1");
        digest.update(self.route_id().as_bytes());
        for value in executable.into_iter().chain(identity) {
            digest.update(&value.to_le_bytes());
        }
        digest.update(blake3::hash(&bytes).as_bytes());
        digest.update(&self.session_deadline.as_secs().to_le_bytes());
        digest.update(&self.session_deadline.subsec_nanos().to_le_bytes());
        Ok(digest.finalize())
    }

    /// Permanently require the Windows backup policy for this route and its
    /// clones. A failed qualification cannot fall through to ordinary SSH.
    #[cfg(windows)]
    pub(crate) fn backup_policy_fingerprint(&self) -> Result<blake3::Hash> {
        lock(&self.backup).qualify(self)
    }

    fn spawn_ordinary(&self) -> Result<Child> {
        self.executable.verify()?;
        self.identity.verify()?;
        self.known_hosts.verify()?;
        self.command(false)
            .spawn()
            .context("could not start the pinned ssh executable")
    }

    /// Re-verify the pinned files, spawn `ssh` for the `sftp` subsystem and
    /// arm the session deadline. The returned channel owns the process.
    pub(crate) fn connect(&self) -> Result<SshChannel> {
        #[cfg(windows)]
        let (mut child, trust) = lock(&self.backup).spawn(self)?;
        #[cfg(not(windows))]
        let mut child = self.spawn_ordinary()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let mut channel = SshChannel {
            child: Arc::new(Mutex::new(child)),
            io: None,
            watchdog: None,
            stderr_tail: Arc::new(Mutex::new(Vec::new())),
            #[cfg(windows)]
            _trust: trust,
        };
        // From here every early return drops `channel`, which kills and reaps.
        let (Some(stdin), Some(stdout), Some(stderr)) = (stdin, stdout, stderr) else {
            bail!("ssh pipes were not created");
        };
        channel.io = Some((stdout, stdin));
        spawn_stderr_drain(stderr, channel.stderr_tail.clone())?;
        let target = channel.child.clone();
        channel.watchdog = Some(Watchdog::start(self.session_deadline, move || {
            terminate(&target)
        })?);
        Ok(channel)
    }

    /// Exact argv after the program name. `-F none` reads no config file at
    /// all; the destination follows `--` and only the `sftp` subsystem is
    /// requested (`-s`), never a shell or command.
    fn arguments(&self, windows_backup: bool) -> Vec<OsString> {
        let option_path = |path: &Path| {
            if windows_backup {
                // ssh_config treats backslashes as escapes. Strict paths are ASCII.
                OsString::from(path.to_string_lossy().replace('\\', "/"))
            } else {
                path.as_os_str().to_owned()
            }
        };
        let mut args: Vec<OsString> = Vec::with_capacity(2 * FIXED_OPTIONS.len() + 24);
        args.push("-F".into());
        args.push("none".into());
        args.push("-T".into());
        args.push("-a".into());
        args.push("-x".into());
        args.push("-p".into());
        args.push(self.port.to_string().into());
        args.push("-l".into());
        args.push(self.user.clone().into());
        args.push("-o".into());
        let mut identity = OsString::from("IdentityFile=");
        identity.push(option_path(&self.identity.path));
        args.push(identity);
        for option in FIXED_OPTIONS {
            args.push("-o".into());
            args.push((*option).into());
        }
        args.push("-o".into());
        args.push(format!("ConnectTimeout={CONNECT_TIMEOUT_SECS}").into());
        for key in ["UserKnownHostsFile", "GlobalKnownHostsFile"] {
            let mut option = OsString::from(format!("{key}="));
            option.push(option_path(&self.known_hosts.path));
            args.push("-o".into());
            args.push(option);
        }
        #[cfg(windows)]
        if windows_backup {
            args.push("-o".into());
            args.push("HostKeyAlgorithms=ssh-ed25519".into());
            args.push("-o".into());
            args.push(
                format!(
                    "HostKeyAlias={}",
                    windows::host_token(&self.host, self.port)
                )
                .into(),
            );
        }
        args.push("-s".into());
        args.push("--".into());
        args.push(self.host.clone().into());
        args.push("sftp".into());
        args
    }

    /// The command with a cleared environment and piped stdio; not spawned.
    fn command(&self, windows_backup: bool) -> Command {
        let mut command = Command::new(&self.executable.path);
        command
            .args(self.arguments(windows_backup))
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if !windows_backup {
            command.envs(inherited_environment());
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        command
    }
}

/// The allowlisted subset of this process's environment.
fn inherited_environment() -> Vec<(OsString, OsString)> {
    INHERITED_VARIABLES
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (OsString::from(*name), value)))
        .collect()
}

/// Kill the owned child if it has not exited. `Child::kill` never signals a
/// reaped process, so a recycled PID cannot be hit.
fn terminate(child: &Mutex<Child>) {
    let mut child = lock(child);
    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.kill();
    }
}

/// Retain a bounded prefix of stderr; the reader ends at EOF, which the
/// child's termination guarantees (no proxy/control/local-command children).
fn spawn_stderr_drain(mut stderr: ChildStderr, tail: Arc<Mutex<Vec<u8>>>) -> Result<()> {
    thread::Builder::new()
        .name("rpool-ssh-stderr".into())
        .spawn(move || {
            let mut buffer = [0u8; 1024];
            loop {
                match stderr.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut kept = lock(&tail);
                        let room = STDERR_LIMIT.saturating_sub(kept.len());
                        kept.extend_from_slice(&buffer[..n.min(room)]);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })
        .context("could not start the SSH diagnostics reader")?;
    Ok(())
}

#[derive(Default)]
struct WatchState {
    cancelled: bool,
    expired: bool,
}

struct WatchShared {
    state: Mutex<WatchState>,
    wake: Condvar,
}

/// Hard deadline on a condition variable: cancelling wakes and joins the
/// thread immediately, so nothing lingers after the session.
struct Watchdog {
    shared: Arc<WatchShared>,
    thread: Option<JoinHandle<()>>,
}

impl Watchdog {
    fn start(limit: Duration, on_expire: impl FnOnce() + Send + 'static) -> Result<Self> {
        let shared = Arc::new(WatchShared {
            state: Mutex::new(WatchState::default()),
            wake: Condvar::new(),
        });
        let deadline = Instant::now() + limit;
        let watcher = shared.clone();
        let thread = thread::Builder::new()
            .name("rpool-ssh-deadline".into())
            .spawn(move || {
                let mut state = lock(&watcher.state);
                loop {
                    if state.cancelled {
                        return;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        state.expired = true;
                        break;
                    }
                    state = watcher
                        .wake
                        .wait_timeout(state, deadline - now)
                        .map(|(guard, _)| guard)
                        .unwrap_or_else(|poison| poison.into_inner().0);
                }
                drop(state);
                on_expire();
            })
            .context("could not start the SSH session deadline")?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    fn expired(&self) -> bool {
        lock(&self.shared.state).expired
    }

    fn cancel(&mut self) {
        lock(&self.shared.state).cancelled = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// One running `ssh` process for one SFTP session. Owns the child: dropping
/// the channel cancels the deadline, kills the child if still running and
/// reaps it. It never signals any other process.
pub(crate) struct SshChannel {
    child: Arc<Mutex<Child>>,
    io: Option<(ChildStdout, ChildStdin)>,
    watchdog: Option<Watchdog>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    /// Retained until after Drop has killed and reaped the process.
    #[cfg(windows)]
    _trust: Option<windows::SessionPins>,
}

impl SshChannel {
    /// Hand out the SFTP byte stream once: (reader from server, writer to
    /// server). Fails if already taken, the deadline expired or `ssh` exited.
    pub(crate) fn take_io(&mut self) -> Result<(ChildStdout, ChildStdin)> {
        ensure!(!self.deadline_expired(), "SSH session deadline expired");
        let exited = lock(&self.child)
            .try_wait()
            .context("could not query the ssh process")?;
        if let Some(status) = exited {
            bail!(
                "ssh exited before the SFTP session started ({status}): {}",
                self.diagnostics()
            );
        }
        self.io
            .take()
            .ok_or_else(|| anyhow!("SSH channel I/O was already taken"))
    }

    /// Whether the hard deadline fired (the child was then terminated).
    pub(crate) fn deadline_expired(&self) -> bool {
        self.watchdog.as_ref().is_some_and(Watchdog::expired)
    }

    /// Sanitized, bounded prefix of `ssh` stderr (host-key or auth failures).
    pub(crate) fn diagnostics(&self) -> String {
        #[cfg(windows)]
        if self._trust.is_some() {
            return "fixed SSH diagnostics withheld".to_owned();
        }
        sanitize(&lock(&self.stderr_tail))
    }

    /// Graceful end: the caller has dropped the taken I/O handles; wait up to
    /// `grace` (capped at 10 s) for `ssh` to exit, then kill and reap it.
    pub(crate) fn finish(mut self, grace: Duration) -> Result<ExitStatus> {
        self.io = None;
        let limit = Instant::now() + grace.min(MAX_FINISH_GRACE);
        loop {
            {
                let mut child = lock(&self.child);
                if let Some(status) = child
                    .try_wait()
                    .context("could not query the ssh process")?
                {
                    return Ok(status);
                }
                if Instant::now() >= limit {
                    let _ = child.kill();
                    return child.wait().context("could not reap the ssh process");
                }
            }
            thread::sleep(FINISH_POLL);
        }
    }
}

impl Drop for SshChannel {
    fn drop(&mut self) {
        self.io = None;
        if let Some(mut watchdog) = self.watchdog.take() {
            watchdog.cancel();
        }
        let mut child = lock(&self.child);
        if matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
}
