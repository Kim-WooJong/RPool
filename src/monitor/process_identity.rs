//! Registry-specific process generation checks; never authorize a process signal.
use super::model::MountProcessIdentity;
use super::registry::Presence;

const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;

#[cfg(test)]
mod tests {
    use super::*;

    fn process(sec: u64, extra: u64, image_key: &str) -> MountProcessIdentity {
        MountProcessIdentity {
            creation_ticks: UNIX_EPOCH_TICKS + sec * 10_000_000 + extra,
            image_key: image_key.into(),
        }
    }

    #[test]
    fn generation_distinguishes_same_second_and_legacy_uncertainty() {
        let p = process(500, 20, "image-a");
        assert_eq!(classify(Some(&p), 600, &p, true), Presence::Confirmed);
        assert_eq!(
            classify(Some(&p), 600, &process(500, 21, "image-a"), true),
            Presence::ReusedPid
        );
        assert_eq!(
            classify(Some(&p), 600, &process(500, 20, "moved-image"), false),
            Presence::Unverified
        );
        assert_eq!(
            classify(None, 800, &process(1300, 0, "unrelated"), false),
            Presence::ReusedPid
        );
        assert_eq!(
            classify(None, 800, &process(850, 0, "unrelated"), false),
            Presence::Unverified
        );
        assert_eq!(
            classify(None, 800, &process(1300, 0, "rpool"), true),
            Presence::Unverified
        );
        assert_eq!(classify(None, 800, &p, true), Presence::Unverified);
    }

    #[cfg(windows)]
    #[test]
    fn kernel_identity_probe_returns_the_current_process_generation() {
        let Probe::Observed(original, _) = probe(std::process::id()) else {
            panic!("could not inspect the current Windows process");
        };
        let Probe::Observed(again, _) = probe(std::process::id()) else {
            panic!("could not recheck current Windows process");
        };
        assert_eq!(
            classify(Some(&original), 1, &again, true),
            Presence::Confirmed
        );
    }
}

pub(super) fn classify(
    registered: Option<&MountProcessIdentity>,
    started_unix: u64,
    observed: &MountProcessIdentity,
    looks_like_rpool: bool,
) -> Presence {
    if let Some(registered) = registered {
        return if registered.creation_ticks != observed.creation_ticks {
            Presence::ReusedPid
        } else if registered.image_key == observed.image_key {
            Presence::Confirmed
        } else {
            // A running binary can have been moved or replaced on disk.
            Presence::Unverified
        };
    }
    // Old records have only the registration time, not the process birth.
    // Use two negative signals and a generous clock-resolution/slack window.
    // Never confirm or prune a live legacy record on this heuristic.
    let born = observed.creation_ticks.checked_sub(UNIX_EPOCH_TICKS);
    if started_unix != 0
        && !looks_like_rpool
        && born.is_some_and(|ticks| ticks / 10_000_000 > started_unix.saturating_add(300))
    {
        Presence::ReusedPid
    } else {
        Presence::Unverified
    }
}

#[cfg(windows)]
pub(super) enum Probe {
    Exited,
    Unavailable,
    Observed(MountProcessIdentity, bool),
}

#[cfg(windows)]
pub(super) fn probe(pid: u32) -> Probe {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    if pid == 0 {
        return Probe::Exited;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
            Probe::Exited
        } else {
            Probe::Unavailable
        };
    }
    let handle = Handle(handle);
    match unsafe { WaitForSingleObject(handle.0, 0) } {
        WAIT_OBJECT_0 => return Probe::Exited,
        WAIT_TIMEOUT => {}
        _ => return Probe::Unavailable,
    }

    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
    if unsafe { GetProcessTimes(handle.0, &mut created, &mut exit, &mut kernel, &mut user) } == 0 {
        return Probe::Unavailable;
    }
    let creation_ticks = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    let mut image = vec![0u16; 32_768];
    let mut length = image.len() as u32;
    if unsafe { QueryFullProcessImageNameW(handle.0, 0, image.as_mut_ptr(), &mut length) } == 0
        || length == 0
        || creation_ticks == 0
    {
        return Probe::Unavailable;
    }
    let Some(image) = image.get(..length as usize) else {
        return Probe::Unavailable;
    };
    match unsafe { WaitForSingleObject(handle.0, 0) } {
        WAIT_OBJECT_0 => return Probe::Exited,
        WAIT_TIMEOUT => {}
        _ => return Probe::Unavailable,
    }

    let mut hasher = blake3::Hasher::new();
    for unit in image {
        hasher.update(&unit.to_le_bytes());
    }
    let image_name = String::from_utf16_lossy(
        image
            .rsplit(|n| *n == 92 || *n == 47)
            .next()
            .unwrap_or(image),
    );
    let resembles = image_name.to_ascii_lowercase().starts_with("rpool")
        || std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name()?.to_str().map(str::to_owned))
            .is_some_and(|name| name.eq_ignore_ascii_case(&image_name));
    Probe::Observed(
        MountProcessIdentity {
            creation_ticks,
            image_key: hasher.finalize().to_hex().to_string(),
        },
        resembles,
    )
}
