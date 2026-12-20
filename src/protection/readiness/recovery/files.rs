//! Read-only access to owner-only local inputs, as in the established restic
//! recovery `files.rs` read path. Never follows a link, creates, replaces or
//! writes a file, and never derives, generates or trims a key.
use super::{record::MAX_BYTES, Failure};
use crate::drive_history::export_local::{identity, LocalRoot};
use crate::mount::offline::inspection as safe;
use anyhow::{ensure, Context};
use std::io::Read;
use std::path::Path;
use zeroize::Zeroizing;

/// Device and inode of the pinned, single-link file actually read.
pub(super) type Identity = (u64, u64);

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

/// Read one owner-only, single-link file under an owner-only physical
/// directory, outside RPool's configuration, into the caller's bounded buffer.
/// The file must be unchanged (identity, length, mtime) across the read.
fn read(path: &Path, buf: &mut [u8]) -> anyhow::Result<(usize, Identity)> {
    let (parent, name) = location(path)?;
    safe::owner_only(parent.directory(), true)?;
    crate::backup::outside_config(&parent.path().join(name), parent.path())?;
    let mut file = safe::file(&parent, name)?.context("missing input")?;
    safe::owner_only(&file, false)?;
    let before = file.metadata()?;
    let size = usize::try_from(before.len())?;
    ensure!(size > 0 && size <= buf.len(), "invalid input length");
    file.read_exact(&mut buf[..size])?;
    let after = safe::file(&parent, name)?.context("input changed")?;
    safe::owner_only(&after, false)?;
    let meta = after.metadata()?;
    let id = identity(&file)?;
    ensure!(
        id == identity(&after)?
            && before.len() == meta.len()
            && before.modified()? == meta.modified()?,
        "input changed"
    );
    parent.check_path()?;
    Ok((size, id))
}

/// Reject obvious password files and repeated-byte placeholders. No test can
/// prove entropy or independent custody; those remain operator prerequisites.
fn raw_key(bytes: &[u8]) -> bool {
    bytes.len() == 32
        && !bytes.iter().all(|b| *b == bytes[0])
        && !std::str::from_utf8(bytes)
            .is_ok_and(|text| text.chars().all(|c| !c.is_control() || c.is_whitespace()))
}

/// Exactly 32 raw bytes, read directly into zeroizing storage.
pub(super) fn key(path: &Path) -> Result<(Zeroizing<[u8; 32]>, Identity), Failure> {
    let mut key = Zeroizing::new([0u8; 32]);
    let (len, id) = read(path, &mut key[..]).map_err(|_| Failure::Input)?;
    if !raw_key(&key[..len]) {
        return Err(Failure::Key);
    }
    Ok((key, id))
}

/// Capped before parsing; contents and paths are never printed.
pub(super) fn read_record(path: &Path) -> Result<(Vec<u8>, Identity), Failure> {
    let mut buf = vec![0; MAX_BYTES];
    let (len, id) = read(path, &mut buf).map_err(|_| Failure::Input)?;
    buf.truncate(len);
    Ok((buf, id))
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
