//! Optional directory hints for the private Explorer channel. No messages,
//! credentials or operations travel through a watch. Always re-scan tickets;
//! the existing timer covers coalesced/lost events and unsupported volumes.
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
#[path = "ticket_wake/macos.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "ticket_wake/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "ticket_wake/windows.rs"]
mod platform;
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod platform {
    pub(super) struct Watch;
    impl Watch {
        pub(super) fn new(_: &std::path::Path) -> Option<Self> {
            None
        }
        pub(super) fn wait(&mut self, _: std::time::Duration) -> Option<bool> {
            None
        }
    }
}

#[derive(Default)]
pub(crate) struct Wake(Option<platform::Watch>);

impl Wake {
    pub(crate) fn new(directory: &Path) -> Self {
        Self(platform::Watch::new(directory))
    }

    /// A notification only permits another check. Failure disarms the watch
    /// permanently rather than turning an invalid descriptor into a busy loop.
    pub(crate) fn wait(&mut self, budget: Duration) -> bool {
        if budget.is_zero() {
            return false;
        }
        let start = Instant::now();
        if let Some(watch) = &mut self.0 {
            match watch.wait(budget) {
                Some(true) => return true,
                Some(false) => (),
                None => self.0 = None,
            }
        }
        let left = budget.saturating_sub(start.elapsed());
        if !left.is_zero() {
            std::thread::sleep(left);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_directory_keeps_the_timer() {
        let temp = tempfile::tempdir().unwrap();
        let mut wake = Wake::new(&temp.path().join("absent"));
        assert!(wake.0.is_none());
        let budget = Duration::from_millis(15);
        let start = Instant::now();
        assert!(!wake.wait(budget));
        assert!(start.elapsed() >= budget);
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn queued_renames_wake_and_rearm_without_idle_events() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut wake = Wake::new(dir);
        assert!(wake.0.is_some());
        assert!(!wake.wait(Duration::from_millis(10)));
        for i in 0..3 {
            let file = dir.join("pending.tmp");
            std::fs::write(&file, b"{}").unwrap();
            std::fs::rename(&file, dir.join(format!("{i}.json"))).unwrap();
            assert!(wake.wait(Duration::from_secs(2)));
        }
        drop(wake);
        temp.close().unwrap();
    }
}
