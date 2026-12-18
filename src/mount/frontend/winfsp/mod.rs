//! Windows WinFsp frontend (native mount M4) over `FsCore`, using
//! `winfsp_wrs`. Built on Windows with the default `winfsp` feature (the build
//! machine needs WinFsp's SDK import library; `--no-default-features` builds
//! without it). The DLL is delay-loaded, so a PC without WinFsp still starts
//! and `--frontend auto` falls back to WebDAV (`Frontend::native_here`). The volume is case-insensitive and
//! case-preserving; names resolve onto existing entries regardless of case.
mod filesystem;
mod names;
mod opens;
mod status;

use super::run::NativeMount;
use crate::mount::fs_core::FsCore;
use crate::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use winfsp_wrs::{filetime_now, u16cstr, FileSystem, Params, U16CString, VolumeParams};

struct WinFspMount {
    fs: FileSystem,
    stopped: Arc<AtomicBool>,
}
impl NativeMount for WinFspMount {
    fn alive(&self) -> bool {
        !self.stopped.load(Ordering::Acquire)
    }
    fn stop(self: Box<Self>) -> Result<()> {
        // Stops the dispatcher, removes the mount point and frees the context.
        self.fs.stop();
        Ok(())
    }
}

pub(super) fn mount(
    core: Arc<FsCore>,
    mountpoint: &Path,
    read_only: bool,
) -> Result<Box<dyn NativeMount>> {
    // Must precede every WinFsp call: a delay-loaded DLL that is missing would
    // otherwise fault at the first call instead of returning an error.
    winfsp_wrs::init().map_err(|e| {
        anyhow!("WinFsp is not installed on this PC ({e}): install WinFsp from https://winfsp.dev/rel/ or use --frontend dav")
    })?;
    let mut volume = VolumeParams::default();
    volume
        .set_sector_size(512)
        .set_sectors_per_allocation_unit(8)
        .set_max_component_length(255)
        .set_case_sensitive_search(false)
        .set_case_preserved_names(true)
        .set_unicode_on_disk(true)
        .set_persistent_acls(true)
        // Cached writes reach RPool before Cleanup, where the file is sealed.
        .set_flush_and_purge_on_cleanup(true)
        .set_post_cleanup_when_modified_only(false)
        .set_file_info_timeout(1000)
        .set_read_only_volume(read_only)
        .set_volume_creation_time(filetime_now());
    let _ = volume.set_file_system_name(u16cstr!("RPool"));
    let target = U16CString::from_os_str(mountpoint.as_os_str())
        .map_err(|_| anyhow!("mountpoint contains a NUL character"))?;
    let stopped = Arc::new(AtomicBool::new(false));
    let context = filesystem::RpoolWinFs::new(core, read_only, stopped.clone())?;
    // An initially free letter can be claimed during the initial pull.
    crate::mount::adapter::check_native_letter(mountpoint)?;
    let fs = FileSystem::start(
        Params {
            volume_params: volume,
            ..Default::default()
        },
        Some(&target),
        context,
    )
    .map_err(|status| anyhow!("WinFsp mount failed: NTSTATUS {status:#x}"))?;
    Ok(Box::new(WinFspMount { fs, stopped }))
}
