//! Strict Windows backup is opt-in via backup_policy_fingerprint, not a
//! different default for the general SSH transport. It requires native
//! 64-bit Windows, the serviced System32 OpenSSH client, protected NTFS
//! paths, and a dedicated file containing exactly one raw Ed25519 host key.
//! The OS, servicing principals, process user and their DOS-device namespace
//! are trusted. This is not isolation from administrators or the same user.

mod acl;
mod files;

use super::{FileStamp, PinnedSsh, Role};
use anyhow::{ensure, Context, Result};
use files::{Access, Guard};
use std::path::{Path, PathBuf};
use std::process::Child;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

pub(super) use files::Physical;

pub(super) fn observe(path: &Path, role: Role) -> Result<FileStamp> {
    Ok(Guard::open(path, Access::Metadata, role.max_len())?.stamp)
}

pub(super) fn read_route(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let route = Guard::open(path, Access::Private, limit)?;
    let bytes = route.read_exact_file()?;
    route.recheck()?;
    Ok(bytes)
}

/// Pin an operator-provisioned, user-private copy of rclone and its explicit
/// configuration for a fresh config dump. No configuration bytes in the pin.
#[cfg(feature = "windows-strict-backup")]
pub(super) fn with_config<T>(
    exe: &Path,
    config: &Path,
    read: impl FnOnce() -> Result<T>,
) -> Result<(T, blake3::Hash)> {
    ensure!(
        exe.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("rclone.exe")),
        "fixed Windows backup requires an absolute private rclone.exe"
    );
    let tool = Guard::open(exe, Access::Private, 512 << 20)?;
    let input = Guard::open(config, Access::Private, 8 << 20)?;
    ensure!(
        !tool.same_file(&input),
        "configuration must be a separate file"
    );
    let result = read()?;
    tool.recheck()?;
    input.recheck()?;
    let mut pin = blake3::Hasher::new_derive_key("rpool Windows fixed config reader v1");
    pin.update(tool.digest.as_bytes());
    pin.update(input.digest.as_bytes());
    Ok((result, pin.finalize()))
}

/// Do not derive this location from PATH, SystemRoot, windir or the registry.
fn system_client() -> Result<PathBuf> {
    ensure!(
        cfg!(target_pointer_width = "64"),
        "native 64-bit OpenSSH required"
    );
    let mut buf = [0u16; 260];
    // SAFETY: the writable buffer is sized in UTF-16 code units as passed.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    ensure!((1..buf.len()).contains(&n), "cannot locate native System32");
    let system = PathBuf::from(String::from_utf16(&buf[..n])?);
    ensure!(
        system
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("System32")),
        "unexpected native system directory"
    );
    Ok(system.join("OpenSSH").join("ssh.exe"))
}

pub(super) fn host_token(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    }
}

/// Accept one canonical record, not the general known_hosts language. In
/// particular there is no second record for a bare-host retry on another port,
/// CA, marker, hashed host, negation, wildcard, host list or certificate.
fn check_host_key(bytes: &[u8], host: &str, port: u16) -> Result<()> {
    let line = bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(bytes);
    let prefix = format!("{} ssh-ed25519 ", host_token(host, port));
    let encoded = line
        .strip_prefix(prefix.as_bytes())
        .filter(|key| key.len() == 68)
        .context("expected one exact host and port with a raw Ed25519 host key")?;
    let blob = data_encoding::BASE64
        .decode(encoded)
        .map_err(|_| anyhow::anyhow!("invalid pinned host key encoding"))?;
    ensure!(
        blob.len() == 51 && blob.starts_with(b"\0\0\0\x0bssh-ed25519\0\0\0\x20"),
        "invalid pinned Ed25519 host key format"
    );
    Ok(())
}

/// Only a successful first qualification can transition to Fixed. Failure
/// is sticky, including on clones. The parent mutex serializes this with spawn.
#[derive(Debug, Default)]
pub(super) enum Policy {
    #[default]
    Ordinary,
    Rejected,
    Fixed(blake3::Hash),
}

impl Policy {
    pub(super) fn qualify(&mut self, ssh: &PinnedSsh) -> Result<blake3::Hash> {
        let previous = std::mem::replace(self, Self::Rejected);
        ensure!(!matches!(previous, Self::Rejected), "SSH policy rejected");
        let (digest, _) = snapshot(ssh)?;
        if let Self::Fixed(expected) = previous {
            ensure!(digest == expected, "fixed SSH policy changed");
        }
        *self = Self::Fixed(digest);
        Ok(digest)
    }

    pub(super) fn spawn(&self, ssh: &PinnedSsh) -> Result<(Child, Option<SessionPins>)> {
        let expected = match self {
            Self::Ordinary => return Ok((ssh.spawn_ordinary()?, None)),
            Self::Rejected => anyhow::bail!("SSH policy rejected"),
            Self::Fixed(hash) => hash,
        };
        let bin = ssh
            .executable
            .path
            .parent()
            .context("missing OpenSSH directory")?;
        let root = bin
            .parent()
            .and_then(Path::parent)
            .context("missing Windows directory")?;
        let mut command = ssh.command(true);
        command
            .current_dir(bin)
            .env_clear()
            .env("SystemRoot", root)
            .env("windir", root);
        let (digest, pins) = snapshot(ssh)?;
        ensure!(digest == *expected, "fixed SSH policy changed before spawn");
        let child = command.spawn().context("could not start system OpenSSH")?;
        Ok((child, Some(pins)))
    }
}

/// Releasing these guards before the child has exited would allow a pathname
/// swap between CreateProcessW and ssh opening a trust input.
pub(super) struct SessionPins {
    files: [Guard; 3],
}

fn snapshot(ssh: &PinnedSsh) -> Result<(blake3::Hash, SessionPins)> {
    // The API may return `system32` even when the actual spelling is
    // `System32`. Guard::open independently enforces exact on-disk spelling.
    let system = system_client()?;
    ensure!(
        ssh.executable
            .path
            .as_os_str()
            .eq_ignore_ascii_case(system.as_os_str()),
        "fixed SSH requires the native System32 OpenSSH client"
    );
    ensure!(
        !ssh.identity
            .path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("pub")),
        "fixed SSH requires a private identity"
    );
    let pin = |input: &super::PinnedFile, access| -> Result<Guard> {
        let guard = Guard::open(&input.path, access, input.role.max_len())?;
        ensure!(
            guard.stamp == input.stamp,
            "fixed SSH input changed since pinning"
        );
        Ok(guard)
    };
    let exe = pin(&ssh.executable, Access::System)?;
    let identity = pin(&ssh.identity, Access::Identity)?;
    let trust = pin(&ssh.known_hosts, Access::Private)?;
    // Check actual identities before issuing *any* content read. The private
    // identity handle participates in share checks but is never read by RPool.
    ensure!(
        !identity.same_file(&trust) && !exe.same_file(&trust) && !exe.same_file(&identity),
        "fixed SSH requires three distinct files"
    );
    let bytes = trust.read_exact_file()?;
    check_host_key(&bytes, &ssh.host, ssh.port)?;
    let mut digest = blake3::Hasher::new_derive_key("rpool fixed backup Windows SSH policy v1");
    digest.update(ssh.route_id().as_bytes());
    digest.update(blake3::hash(&bytes).as_bytes());
    digest.update(&ssh.session_deadline.as_secs().to_le_bytes());
    digest.update(&ssh.session_deadline.subsec_nanos().to_le_bytes());
    let pins = SessionPins {
        files: [exe, identity, trust],
    };
    for guard in &pins.files {
        guard.recheck()?;
        digest.update(guard.digest.as_bytes());
    }
    Ok((digest.finalize(), pins))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_file_is_one_literal_endpoint_and_one_raw_key() {
        let mut blob = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
        blob.extend([7; 32]);
        let key = data_encoding::BASE64.encode(&blob);
        let line = format!("[example.test]:2222 ssh-ed25519 {key}");
        let check = |s: &str| check_host_key(s.as_bytes(), "example.test", 2222);
        check(&line).unwrap();
        check(&format!("{line}\r\n")).unwrap();
        for invalid in [
            line.replace("[example.test]:2222", "example.test"),
            line.replace("2222", "22"),
            line.replace("example.test", "*.test"),
            line.replace("example.test", "a,b"),
            format!("@cert-authority {line}"),
            format!("{line}\n{line}"),
            format!("{line}\0"),
            line.replace(&key, &"A".repeat(68)),
        ] {
            assert!(check(&invalid).is_err());
        }
        assert_eq!(host_token("2001:db8::1", 22), "2001:db8::1");
        assert_eq!(host_token("2001:db8::1", 2222), "[2001:db8::1]:2222");
    }
}
