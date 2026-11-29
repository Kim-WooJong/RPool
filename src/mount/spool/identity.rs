//! Physical identity for the spool meter and for pre-delete revalidation.
use crate::prelude::*;

/// The file record and number of links, taken from the opened image.
#[cfg(unix)]
pub(super) fn identity(_file: &File, meta: &fs::Metadata) -> Result<(u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    #[allow(clippy::unnecessary_cast, reason = "dev_t width differs by platform")]
    Ok((meta.dev() as u64, meta.ino(), meta.nlink()))
}

#[cfg(windows)]
pub(super) fn identity(file: &File, _meta: &fs::Metadata) -> Result<(u64, u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct Information {
        attributes: u32,
        created: [u32; 2],
        accessed: [u32; 2],
        written: [u32; 2],
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            file: *mut std::ffi::c_void,
            information: *mut Information,
        ) -> i32;
    }
    let mut information = std::mem::MaybeUninit::<Information>::uninit();
    // SAFETY: the handle is open and the output pointer has the documented layout.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), information.as_mut_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: the call succeeded and filled the structure.
    let information = unsafe { information.assume_init() };
    let index = (u64::from(information.index_high) << 32) | u64::from(information.index_low);
    Ok((
        u64::from(information.volume),
        index,
        u64::from(information.links),
    ))
}

#[cfg(not(any(unix, windows)))]
pub(super) fn identity(_file: &File, _meta: &fs::Metadata) -> Result<(u64, u64, u64)> {
    bail!("spool file identity unavailable on this platform")
}

/// Count an image hard-linked into more than one spool directory once.
#[cfg(unix)]
pub(super) fn shared_identity(_path: &Path, meta: &fs::Metadata) -> Result<Option<(u64, u64)>> {
    use std::os::unix::fs::MetadataExt;
    #[allow(clippy::unnecessary_cast, reason = "dev_t width differs by platform")]
    Ok((meta.nlink() > 1).then(|| (meta.dev() as u64, meta.ino())))
}

#[cfg(windows)]
pub(super) fn shared_identity(path: &Path, meta: &fs::Metadata) -> Result<Option<(u64, u64)>> {
    let (volume, index, links) = identity(&File::open(path)?, meta)?;
    Ok((links > 1).then_some((volume, index)))
}

#[cfg(not(any(unix, windows)))]
pub(super) fn shared_identity(_path: &Path, _meta: &fs::Metadata) -> Result<Option<(u64, u64)>> {
    Ok(None)
}
