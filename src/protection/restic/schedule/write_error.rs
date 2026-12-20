//! A byte estimate can still pass when the filesystem refuses a journal write.
//! Only errno from a journal mutation is evidence; do not infer it from text,
//! available bytes or a failed subprocess. This type never authorizes a skip.
use std::{fmt, io};

/// Preserve a known resource error without carrying any private path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Pressure {
    /// The filesystem refused allocation or writeback.
    Full,
    /// The caller's filesystem quota was exceeded.
    Quota,
}

impl fmt::Display for Pressure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cause = match self {
            Self::Full => "no space left on device (ENOSPC)",
            Self::Quota => "disk quota exceeded (EDQUOT)",
        };
        write!(f, "Schedule journal write failed: {cause}. Checkpoint or backup outcome may be unconfirmed. Preserve the journal and inspect before any further write.")
    }
}

impl std::error::Error for Pressure {}

/// Never translate an allocation failure into the earlier, retryable preflight.
pub(super) fn journal(error: io::Error) -> anyhow::Error {
    match error.raw_os_error() {
        Some(libc::ENOSPC) => Pressure::Full.into(),
        Some(libc::EDQUOT) => Pressure::Quota.into(),
        _ => error.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_requires_a_real_storage_errno_and_does_not_leak_context() {
        for (code, expected) in [
            (libc::ENOSPC, Pressure::Full),
            (libc::EDQUOT, Pressure::Quota),
        ] {
            let e = journal(io::Error::from_raw_os_error(code)).context("private journal path");
            let known = e.downcast_ref::<Pressure>().unwrap();
            assert_eq!(*known, expected);
            assert!(!known.to_string().contains("private"));
            assert!(known.to_string().contains("unconfirmed"));
            assert!(e
                .downcast_ref::<crate::backup::transfer::space::Fault>()
                .is_none());
        }
        for e in [
            io::Error::from_raw_os_error(libc::EACCES),
            io::Error::other("ENOSPC"),
        ] {
            assert!(journal(e).downcast_ref::<Pressure>().is_none());
        }
    }
}
