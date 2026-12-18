use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    FILE_NOTIFY_CHANGE_FILE_NAME,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

pub(super) struct Watch(HANDLE);

impl Watch {
    pub(super) fn new(path: &Path) -> Option<Self> {
        let mut name: Vec<_> = path.as_os_str().encode_wide().collect();
        if name.contains(&0) {
            return None;
        }
        name.push(0);
        // SAFETY: valid wide string, nonrecursive watch; no borrowed pointers
        // retained. This handle must use FindCloseChangeNotification.
        let h =
            unsafe { FindFirstChangeNotificationW(name.as_ptr(), 0, FILE_NOTIFY_CHANGE_FILE_NAME) };
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return None;
        }
        Some(Self(h))
    }

    pub(super) fn wait(&mut self, budget: Duration) -> Option<bool> {
        let ms = budget
            .as_nanos()
            .div_ceil(1_000_000)
            .min((u32::MAX - 1) as u128) as u32;
        // SAFETY: this thread owns the notification handle. Rearm before the
        // next scan so changes between scan and wait are not lost.
        match unsafe { WaitForSingleObject(self.0, ms) } {
            WAIT_TIMEOUT => Some(false),
            WAIT_OBJECT_0 => (unsafe { FindNextChangeNotification(self.0) } != 0).then_some(true),
            _ => None,
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the constructor excludes invalid handles; exactly one owner.
        unsafe {
            FindCloseChangeNotification(self.0);
        }
    }
}
