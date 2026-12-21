//! Keep credentials and records on private physical storage, outside app state.
//! Never follow links, create a key or replace an existing record.
use super::{paths, record::MAX_BYTES, Problem};
use crate::backup::transfer;
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use anyhow::{ensure, Context};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use zeroize::Zeroizing;

/// Resolve a single real leaf without canonicalizing away a link or traversal.
fn location(path: &Path) -> anyhow::Result<(LocalRoot, &str)> {
    safe::plain(path)?;
    let parent = safe::directory(path.parent().context("missing parent")?)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("missing leaf")?;
    Ok((parent, name))
}

/// Check filesystem identity as well as spelling (e.g. Unicode aliases on
/// macOS) before connecting a password file to restic's stdin.
pub(super) fn separate_password(password: &Path, record: &Path, key: &Path) -> anyhow::Result<()> {
    /// Never read password contents here; use only the open file identity.
    fn open(path: &Path) -> anyhow::Result<File> {
        let (parent, name) = location(path)?;
        safe::file(&parent, name)?.context("missing input")
    }
    let password = open(password)?;
    let id = identity(&password)?;
    ensure!(
        id != identity(&open(record)?)? && id != identity(&open(key)?)?,
        "password alias"
    );
    Ok(())
}

/// Resolve a single file under an owner-only physical directory. Read only
/// into the caller's bounded buffer and require a stable, single-link input.
fn read(path: &Path, buf: &mut [u8]) -> anyhow::Result<usize> {
    let (parent, name) = location(path)?;
    safe::owner_only(parent.directory(), true)?;
    transfer::outside_config(&parent.path().join(name), parent.path())?;
    let mut file = safe::file(&parent, name)?.context("missing input")?;
    safe::owner_only(&file, false)?;
    let before = file.metadata()?;
    let size = usize::try_from(before.len())?;
    ensure!(size > 0 && size <= buf.len(), "invalid input length");
    file.read_exact(&mut buf[..size])?;
    let after = safe::file(&parent, name)?.context("input changed")?;
    safe::owner_only(&after, false)?;
    let meta = after.metadata()?;
    ensure!(
        identity(&file)? == identity(&after)?
            && before.len() == meta.len()
            && before.modified()? == meta.modified()?,
        "input changed"
    );
    Ok(size)
}

/// Reject obvious password files and repeated-byte placeholders. No statistical
/// test can prove entropy or independent custody; those remain prerequisites.
fn raw_key(bytes: &[u8]) -> bool {
    bytes.len() == 32
        && !bytes.iter().all(|b| *b == bytes[0])
        && !std::str::from_utf8(bytes)
            .is_ok_and(|text| text.chars().all(|c| !c.is_control() || c.is_whitespace()))
}

/// Never use a String, trim newlines, derive from a password or generate a key.
pub(super) fn key(path: &Path) -> Result<Zeroizing<[u8; 32]>, Problem> {
    let mut key = Zeroizing::new([0u8; 32]);
    let len = read(path, &mut key[..]).map_err(|_| Problem::Path)?;
    if !raw_key(&key[..len]) {
        return Err(Problem::Consent);
    }
    Ok(key)
}

/// Use the same stable, distinct pair on inspection and on the final wizard
/// recheck. Never allow a key alias to enter the ordinary record buffer.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn verify_pair(record: &Path, key_file: &Path) -> Result<super::Verified, Problem> {
    use crate::protection::recovery_input::Input;
    let mut secret = Input::open(key_file).map_err(|_| Problem::Path)?;
    let mut source = Input::open(record).map_err(|_| Problem::Path)?;
    if secret.same_file(&source) {
        return Err(Problem::Path);
    }
    let mut key = Zeroizing::new([0u8; 32]);
    let length = secret.read(&mut key[..]).map_err(|_| Problem::Path)?;
    if !raw_key(&key[..length]) {
        return Err(Problem::Consent);
    }
    let mut bytes = vec![0; MAX_BYTES];
    let length = source.read(&mut bytes).map_err(|_| Problem::Path)?;
    let verified = super::record::decode(&bytes[..length], &key)?;
    drop(key);
    secret.recheck().map_err(|_| Problem::Changed)?;
    source.recheck().map_err(|_| Problem::Changed)?;
    Ok(verified)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn verify_pair(_: &Path, _: &Path) -> Result<super::Verified, Problem> {
    Err(Problem::Disabled)
}

/// Cap the input before parsing; never print untrusted contents or paths.
pub(super) fn read_record(path: &Path) -> Result<Vec<u8>, Problem> {
    let mut buf = vec![0; MAX_BYTES];
    let len = read(path, &mut buf).map_err(|_| Problem::Path)?;
    buf.truncate(len);
    Ok(buf)
}

/// Pin the parent, stage privately and publish without replacement. After
/// publication, a durability or read-back failure is not proof of absence.
pub(super) fn install(path: &Path, bytes: &[u8]) -> Result<(), Problem> {
    let parent = paths::new_parent(path)?;
    safe::owner_only(parent.directory(), true).map_err(|_| Problem::Path)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(Problem::Path)?;
    parent
        .install_new(name, |file| {
            safe::owner_only(file, false)?;
            file.write_all(bytes)?;
            Ok(())
        })
        .map_err(|_| Problem::Path)?;
    parent
        .directory()
        .sync_all()
        .map_err(|_| Problem::Unconfirmed)?;
    parent.check_path().map_err(|_| Problem::Unconfirmed)?;
    if read_record(path).map_err(|_| Problem::Unconfirmed)? != bytes {
        return Err(Problem::Unconfirmed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_binary_key_only() {
        assert!(!raw_key(&[]));
        assert!(!raw_key(&[0; 32]));
        assert!(!raw_key(b"01234567890123456789012345678901"));
        assert!(!raw_key("가나다라마바사아자차01".as_bytes()));
        let mut bytes: Vec<_> = (0u8..32).collect();
        assert!(raw_key(&bytes));
        assert!(!raw_key(&bytes[..31]));
        bytes.push(b'\n');
        assert!(!raw_key(&bytes));
    }
}
