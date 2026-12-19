//! Walk from the drive root, opening each component itself before descending.
//! Keep every directory open without delete sharing and every strict leaf
//! without either write or delete sharing. A metadata-only desired access on a
//! leaf would NOT participate in Windows data sharing checks.

use super::super::{check_path_syntax, FileStamp};
use super::acl;
use anyhow::{ensure, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::mem::size_of_val;
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    /// Ordinary launcher: local canonical metadata only, no backup ACL policy.
    Metadata,
    System,
    Identity,
    Private,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Physical {
    volume: u32,
    index: u64,
    links: u32,
    attributes: u32,
    created: i64,
    written: i64,
    changed: i64,
}

impl Physical {
    fn inspect(file: &File, directory: bool) -> Result<Self> {
        let handle = file.as_raw_handle().cast();
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let mut basic = FILE_BASIC_INFO::default();
        // SAFETY: the handle is borrowed for all three calls and the two
        // correctly aligned outputs have the indicated types and sizes.
        ensure!(
            unsafe {
                GetFileType(handle) == FILE_TYPE_DISK
                    && GetFileInformationByHandle(handle, &mut info) != 0
                    && GetFileInformationByHandleEx(
                        handle,
                        FileBasicInfo,
                        (&mut basic as *mut FILE_BASIC_INFO).cast(),
                        size_of_val(&basic) as u32,
                    ) != 0
            },
            "cannot establish local SSH file identity"
        );
        let attributes = basic.FileAttributes;
        const UNSAFE: u32 = FILE_ATTRIBUTE_DEVICE
            | FILE_ATTRIBUTE_REPARSE_POINT
            | FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
            | FILE_ATTRIBUTE_PINNED
            | FILE_ATTRIBUTE_UNPINNED;
        ensure!(
            attributes == info.dwFileAttributes
                && attributes & UNSAFE == 0
                && (attributes & FILE_ATTRIBUTE_DIRECTORY != 0) == directory,
            "SSH path includes a link, placeholder, device or wrong file type"
        );
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        ensure!(index != 0, "missing physical SSH file ID");
        Ok(Self {
            volume: info.dwVolumeSerialNumber,
            index,
            links: info.nNumberOfLinks,
            attributes,
            created: basic.CreationTime,
            written: basic.LastWriteTime,
            changed: basic.ChangeTime,
        })
    }

    fn hash(&self, digest: &mut blake3::Hasher, directory: bool) {
        digest.update(&self.volume.to_le_bytes());
        digest.update(&self.index.to_le_bytes());
        digest.update(&self.created.to_le_bytes());
        // Unrelated siblings can legitimately change directory write times.
        if !directory {
            digest.update(&self.links.to_le_bytes());
            digest.update(&self.attributes.to_le_bytes());
            digest.update(&self.written.to_le_bytes());
            digest.update(&self.changed.to_le_bytes());
        }
    }
}

fn check_name(path: &Path, strict: bool) -> Result<&str> {
    check_path_syntax(path, "local SSH input")?;
    let text = path.to_str().context("invalid local SSH path")?;
    ensure!(
        !strict || (text.is_ascii() && text.len() < 260 && text.as_bytes()[0].is_ascii_uppercase()),
        "fixed SSH requires a short canonical ASCII drive path"
    );
    for name in text[3..].split('\\') {
        let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
        let device = stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"));
        ensure!(
            !name.is_empty()
                && !name.ends_with('.')
                && !matches!(stem.as_str(), "NUL" | "AUX" | "PRN" | "CON")
                && !device.is_some_and(|n| {
                    n.len() == 1 && n.as_bytes()[0].is_ascii_digit() || matches!(n, "¹" | "²" | "³")
                }),
            "ambiguous or reserved Windows SSH filename"
        );
    }
    Ok(text)
}

fn direct_device(target: &str) -> bool {
    target
        .strip_prefix(r"\Device\HarddiskVolume")
        .is_some_and(|n| !n.is_empty() && n.as_bytes().iter().all(u8::is_ascii_digit))
}

fn device(letter: u8, strict: bool) -> Result<String> {
    let name = [u16::from(letter), 58, 0];
    let mut buf = [0u16; 1024];
    // SAFETY: terminated DOS drive and a writable buffer sized in WCHARs.
    let n = unsafe { QueryDosDeviceW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    ensure!(n > 0, "cannot identify SSH drive mapping");
    let end = buf
        .iter()
        .position(|c| *c == 0)
        .context("invalid drive mapping")?;
    let target = String::from_utf16(&buf[..end])?;
    ensure!(
        direct_device(&target),
        "SSH requires a direct local drive, not SUBST or a redirector"
    );
    if strict {
        let root = [u16::from(letter), 58, 92, 0];
        // SAFETY: root is a NUL-terminated drive root.
        ensure!(
            unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED,
            "fixed SSH requires a fixed disk"
        );
    }
    Ok(target)
}

fn check_ntfs(root: &File) -> Result<()> {
    let mut name = [0u16; 32];
    // SAFETY: live directory handle, sized filesystem-name output, optional
    // outputs omitted. No path-based volume name is trusted.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            root.as_raw_handle().cast(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    ensure!(
        ok != 0 && name[..5] == [78, 84, 70, 83, 0],
        "fixed SSH requires local NTFS"
    );
    Ok(())
}

fn check_final(file: &File, device: &str, path: &Path, strict: bool) -> Result<()> {
    let mut buf = [0u16; 2048];
    // SAFETY: live handle, writable buffer. Request normalized NT paths, not
    // the opened spelling (which could preserve an 8.3 name or drive alias).
    let n = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle().cast(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            VOLUME_NAME_NT | FILE_NAME_NORMALIZED,
        )
    } as usize;
    ensure!(
        (1..buf.len()).contains(&n),
        "cannot resolve canonical SSH path"
    );
    let actual = String::from_utf16(&buf[..n])?;
    let expected = format!(
        "{device}{}",
        &path.to_str().context("invalid local path")?[2..]
    );
    ensure!(
        actual == expected || (!strict && actual.to_lowercase() == expected.to_lowercase()),
        "SSH requires the exact canonical drive path"
    );
    Ok(())
}

fn open_component(path: &Path, directory: bool, strict: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    let mut flags = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL;
    if directory {
        flags |= FILE_FLAG_BACKUP_SEMANTICS;
    }
    if strict {
        // GENERIC_READ ensures IoCheckShareAccess accounts for the handle.
        // Identity data is never read; see read_exact_file's role check.
        options.read(true);
    } else {
        options.access_mode(FILE_READ_ATTRIBUTES | if directory { FILE_TRAVERSE } else { 0 });
    }
    let sharing = if directory {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    } else if strict {
        FILE_SHARE_READ
    } else {
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
    };
    options
        .custom_flags(flags)
        .share_mode(sharing)
        .open(path)
        .context("cannot pin local SSH path component")
}

pub(super) struct Guard {
    _ancestors: Vec<File>,
    file: File,
    path: PathBuf,
    access: Access,
    pub(super) stamp: FileStamp,
    pub(super) digest: blake3::Hash,
}

impl Guard {
    pub(super) fn open(path: &Path, access: Access, limit: u64) -> Result<Self> {
        let strict = access != Access::Metadata;
        let text = check_name(path, strict)?;
        let device = device(text.as_bytes()[0], strict)?;
        let mut digest = blake3::Hasher::new_derive_key("rpool Windows SSH input v1");
        let mut ancestors = Vec::new();
        let mut volume = None;
        let principals = strict.then(acl::Principals::new).transpose()?;
        let parents: Vec<_> = path.ancestors().skip(1).collect();
        for parent in parents.into_iter().rev() {
            let dir = open_component(parent, true, strict)?;
            let physical = Physical::inspect(&dir, true)?;
            check_final(&dir, &device, parent, strict)?;
            let root = ancestors.is_empty();
            if strict && root {
                check_ntfs(&dir)?;
            }
            ensure!(
                *volume.get_or_insert(physical.volume) == physical.volume,
                "SSH path crosses volumes"
            );
            if let Some(user) = &principals {
                digest.update(user.inspect(&dir, access, true, root)?.as_bytes());
            }
            physical.hash(&mut digest, true);
            ancestors.push(dir);
        }
        let file = open_component(path, false, strict)?;
        let physical = Physical::inspect(&file, false)?;
        check_final(&file, &device, path, strict)?;
        ensure!(volume == Some(physical.volume), "SSH file changed volumes");
        if let Some(user) = &principals {
            // Windows servicing can hard-link System32 components into WinSxS.
            // No such exception applies to keys, host trust or route JSON.
            ensure!(
                physical.links == 1 || (access == Access::System && physical.links > 1),
                "private SSH input must have exactly one link"
            );
            digest.update(user.inspect(&file, access, false, false)?.as_bytes());
        }
        physical.hash(&mut digest, false);
        let metadata = file.metadata()?;
        let len = metadata.len();
        ensure!(
            metadata.is_file() && (1..=limit).contains(&len),
            "invalid local SSH input type or size"
        );
        digest.update(&len.to_le_bytes());
        Ok(Self {
            _ancestors: ancestors,
            file,
            path: path.to_owned(),
            access,
            stamp: FileStamp {
                len,
                modified: metadata.modified().ok(),
                physical,
            },
            digest: digest.finalize(),
        })
    }

    pub(super) fn same_file(&self, other: &Self) -> bool {
        let a = &self.stamp.physical;
        let b = &other.stamp.physical;
        (a.volume, a.index) == (b.volume, b.index)
    }

    pub(super) fn read_exact_file(&self) -> Result<Vec<u8>> {
        ensure!(self.access == Access::Private, "SSH input is metadata only");
        let mut bytes = Vec::new();
        (&self.file)
            .take(self.stamp.len.saturating_add(1))
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == self.stamp.len,
            "SSH input changed during read"
        );
        Ok(bytes)
    }

    pub(super) fn recheck(&self) -> Result<()> {
        let now = Self::open(&self.path, self.access, self.stamp.len)?;
        ensure!(
            self.digest == now.digest
                && self.stamp == now.stamp
                && self.stamp.physical == Physical::inspect(&self.file, false)?,
            "SSH input or parent changed during inspection"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_ambiguous_names_without_opening_anything() {
        assert!(check_name(Path::new(r"C:\Keys\id_ed25519"), true).is_ok());
        for name in [
            r"C:\Keys\id:stream",
            r"C:\Keys\NUL.txt",
            r"C:\Keys\com1",
            r"C:\Keys.\id",
            r"C:\Keys\..\id",
            r"C:\Keys\id.",
            r"C:relative",
            r"\\server\share\key",
            r"\\?\C:\key",
            r"C:\PROGRA~1\ssh.exe",
        ] {
            assert!(check_name(Path::new(name), true).is_err());
        }
        assert!(direct_device(r"\Device\HarddiskVolume12"));
        for mapping in [
            r"\??\C:\dir",
            r"\Device\Mup",
            r"\Device\HarddiskVolume1\dir",
        ] {
            assert!(!direct_device(mapping));
        }
    }
}
