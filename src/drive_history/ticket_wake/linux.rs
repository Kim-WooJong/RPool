use std::ffi::CString;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

pub(super) struct Watch(File);

impl Watch {
    pub(super) fn new(path: &Path) -> Option<Self> {
        let name = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: valid inotify flags, no pointers. The fd is private to us.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        // SAFETY: the successful call transferred ownership of this fd.
        let file = unsafe { File::from_raw_fd(fd) };
        // Both requests and answers are published by rename. In particular,
        // do not watch reads of the directory; a re-scan must not wake itself.
        let mask = libc::IN_MOVED_TO | libc::IN_ONLYDIR | libc::IN_DONT_FOLLOW;
        // SAFETY: file owns fd and the C string lives for this call.
        (unsafe { libc::inotify_add_watch(fd, name.as_ptr(), mask) } >= 0).then_some(Self(file))
    }

    pub(super) fn wait(&mut self, budget: Duration) -> Option<bool> {
        let mut poll = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = budget.as_nanos().div_ceil(1_000_000).try_into().ok()?;
        // SAFETY: poll has one initialized, writable slot. Contents of events
        // are not trusted or decoded; drain a bounded batch and rescan.
        match unsafe { libc::poll(&mut poll, 1, ms) } {
            0 => Some(false),
            1 if poll.revents == libc::POLLIN => {
                (self.0.read(&mut [0u8; 4096]).ok()? > 0).then_some(true)
            }
            _ => None,
        }
    }
}
