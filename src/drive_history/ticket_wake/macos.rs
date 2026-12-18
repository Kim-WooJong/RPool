use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

pub(super) struct Watch {
    queue: OwnedFd,
    _directory: File,
}

impl Watch {
    pub(super) fn new(path: &Path) -> Option<Self> {
        let directory = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
            .ok()?;
        // SAFETY: no arguments; success transfers ownership of one descriptor.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return None;
        }
        // SAFETY: fd is newly allocated and is owned only by this queue.
        let queue = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: F_SETFD takes an integer flag argument for a live descriptor.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return None;
        }
        let change = libc::kevent {
            ident: directory.as_raw_fd() as _,
            filter: libc::EVFILT_VNODE,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: one change, no output slots. Keep the watched directory open.
        if unsafe { libc::kevent(fd, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) } != 0 {
            return None;
        }
        Some(Self {
            queue,
            _directory: directory,
        })
    }

    pub(super) fn wait(&mut self, budget: Duration) -> Option<bool> {
        let timeout = libc::timespec {
            tv_sec: budget.as_secs().try_into().ok()?,
            tv_nsec: budget.subsec_nanos().into(),
        };
        let mut event = std::mem::MaybeUninit::<libc::kevent>::uninit();
        // SAFETY: no changes, one writable slot, timeout lives across kevent.
        match unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                std::ptr::null(),
                0,
                event.as_mut_ptr(),
                1,
                &timeout,
            )
        } {
            0 => Some(false),
            1 => {
                // SAFETY: kevent reported one initialized slot.
                let event = unsafe { event.assume_init() };
                (event.flags & (libc::EV_ERROR | libc::EV_EOF) == 0
                    && event.fflags == libc::NOTE_WRITE)
                    .then_some(true)
            }
            _ => None,
        }
    }
}
