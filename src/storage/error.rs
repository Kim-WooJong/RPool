//! Storage error taxonomy (Step 2 contract).
//!
//! Every backend and transfer path classifies its failures into one of these
//! kinds. Callers must NOT collapse them into `Option::None`, an empty
//! list, or a `Missing` sentinel (target.md §3.5, R1). An ambiguous remote
//! outcome is `UnknownOutcome`, never guessed as `NotFound`.
//!
//! Retained storage contract surface; unused future operations remain explicit diagnostics.

use std::fmt;
use std::time::Duration;

/// Persistable diagnostics: enums and numbers only, never provider text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailureCode {
    ConnectionReset, ConnectionRefused, ConnectionFailed, SshHandshake, Eof, Auth, Permission,
    NoSpace, PathNotFound, Timeout, BrokenPipe, NoRoute, Modtime,
    ResponseLost, InvalidResponse, Interrupted, RateLimited, Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailurePhase { Subprocess, DaemonUpload, Verification, Migration }
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailureOutcome { Unknown, NotPerformed, ReadFailed }
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FailureDiagnostic {
    pub code: FailureCode,
    pub phase: FailurePhase,
    pub outcome: FailureOutcome,
    pub exit_code: Option<i32>,
    pub ts_unix: u64,
}
impl FailureDiagnostic {
    pub(crate) fn new(code: FailureCode, phase: FailurePhase, outcome: FailureOutcome, exit_code: Option<i32>) -> Self {
        Self { code, phase, outcome, exit_code, ts_unix: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() }
    }
    /// First recognized cause in line order; no untrusted bytes escape.
    pub(crate) fn classify(text: &[u8], phase: FailurePhase, outcome: FailureOutcome, exit_code: Option<i32>) -> Self {
        let code = String::from_utf8_lossy(text).lines().find_map(|line| {
            let t = line.to_ascii_lowercase();
            let rules: &[(FailureCode, &[&str])] = &[
                (FailureCode::Modtime, &["setmodtime", "chtimes", "set modification time"]),
                (FailureCode::NoSpace, &["storagequotaexceeded", "storage quota exceeded", "storage quota has been exceeded", "insufficient storage", "no space left on device", "disk quota exceeded"]),
                (FailureCode::Permission, &["permission denied", "access denied", "forbidden"]),
                (FailureCode::Auth, &["unauthorized", "authentication", "invalid_grant", "token expired"]),
                (FailureCode::ConnectionFailed, &["connection to the provider failed"]),
                (FailureCode::ConnectionRefused, &["connection refused"]),
                (FailureCode::ConnectionReset, &["connection reset"]),
                (FailureCode::SshHandshake, &["handshake failed", "ssh handshake", "kex_exchange_identification", "maxstartups"]),
                (FailureCode::BrokenPipe, &["broken pipe"]),
                (FailureCode::NoRoute, &["no route to host"]),
                (FailureCode::Eof, &["unexpected eof", " eof"]),
                (FailureCode::PathNotFound, &["directory not found", "no such file", "file does not exist"]),
                (FailureCode::Timeout, &["timeout", "timed out"]),
                (FailureCode::RateLimited, &["too many requests", "rate limit", "too_many_write_operations"]),
            ];
            rules.iter().find(|(_, needles)| needles.iter().any(|n| t.contains(n))).map(|(code, _)| *code)
        }).unwrap_or(FailureCode::Unknown);
        Self::new(code, phase, outcome, exit_code)
    }
    /// Legacy notes become allowlisted codes, never verbatim GUI text.
    pub(crate) fn from_note(note: &str, ts_unix: u64) -> Self {
        if let Some(json) = note.strip_prefix("rpool_failure=") {
            if let Ok(d) = serde_json::from_str::<Self>(json) { return d; }
        }
        let mut d = Self::classify(note.as_bytes(), FailurePhase::Migration, FailureOutcome::Unknown, None);
        d.ts_unix = ts_unix;
        d
    }
}
impl fmt::Display for FailureDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", serde_json::to_string(self).map_err(|_| fmt::Error)?)
    }
}

/// Stable classification used by callers that must branch on error kind without
/// matching the full variant (retry policy, repair policy, resume policy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum StorageErrorKind {
    /// Object or path does not exist (confirmed, not guessed).
    NotFound,
    /// Target already exists (e.g. create-if-absent failed).
    AlreadyExists,
    /// Access refused by the backend.
    PermissionDenied,
    /// Credentials missing, expired or rejected.
    Authentication,
    /// Remote administratively excluded from reads.
    ReadExcluded,
    /// Provider throttling (HTTP 429 or equivalent).
    RateLimited,
    /// Operation exceeded its deadline.
    Timeout,
    /// Cancelled by the user or a shutdown signal.
    Cancelled,
    /// Bad caller input, including bounded-output overflow.
    InvalidInput,
    /// Operation not provided by this backend.
    Unsupported,
    /// Conditional update/delete precondition did not hold.
    PreconditionFailed,
    /// Content hash/size did not match expectations.
    CorruptData,
    /// Retriable I/O or network failure.
    TransientIo,
    /// Remote write may or may not have committed; never retry blindly.
    UnknownOutcome,
    /// Anything not covered above.
    Other,
}

/// Read-only evidence, independent of the policy deciding whether to retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadSignal {
    Http403,
    RequestLimit,
    ExpiredToken,
}

/// Typed storage error. Carries only non-secret, non-command detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StorageError {
    /// Object or path does not exist.
    NotFound {
        /// Path that was looked up.
        path: String,
    },
    /// Target already exists.
    AlreadyExists {
        /// Path that already exists.
        path: String,
    },
    /// Access refused for this path.
    PermissionDenied {
        /// Path that was refused.
        path: String,
    },
    /// Read-only evidence, preserving the classifier's existing scheduler kind.
    ReadRefusal {
        signal: ReadSignal,
        class: StorageErrorKind,
        /// Diagnostic only; never consumed by the general transfer scheduler.
        read_wait: Option<Duration>,
    },
    /// Credentials missing, expired or rejected.
    Authentication {
        /// Sanitized description (no secrets).
        detail: String,
    },
    /// Explicit administrative exclusion for a read-only recovery operation.
    /// This is not evidence that an object is absent or safe to overwrite.
    ReadExcluded {
        /// Remote name that was excluded.
        remote: String,
    },
    /// Provider throttling.
    RateLimited {
        /// Server-suggested wait before retrying, if provided.
        retry_after: Option<Duration>,
        /// Sanitized description.
        detail: String,
    },
    /// Operation exceeded its deadline.
    Timeout {
        /// Sanitized description.
        detail: String,
    },
    /// Cancelled by the user or a shutdown signal.
    Cancelled {
        /// What was cancelled.
        detail: String,
    },
    /// Bad caller input.
    InvalidInput {
        /// What was invalid.
        detail: String,
    },
    /// Bounded subprocess output exceeded its limit. Callers may retry with a
    /// narrower read, but must not treat other invalid input as this condition.
    OutputBoundsViolated,
    /// Operation not provided by this backend.
    Unsupported {
        /// Name of the unsupported operation.
        operation: String,
    },
    /// Conditional update/delete precondition did not hold.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Conditional-update failure remains part of the backend error contract"
        )
    )]
    PreconditionFailed {
        /// Sanitized description.
        detail: String,
    },
    /// Content did not match expectations.
    CorruptData {
        /// Observed value (e.g. hash or size).
        found: String,
        /// Expected value.
        expected: String,
    },
    /// Retriable I/O or network failure.
    TransientIo {
        /// Sanitized description.
        detail: String,
    },
    /// A remote write whose response was lost. This is NOT "nothing happened":
    /// the write may already have committed. It must not be retried blindly.
    UnknownOutcome {
        diagnostic: Option<FailureDiagnostic>,
        /// Sanitized description of the lost response.
        detail: String,
    },
    /// Unclassified failure.
    Other {
        /// Sanitized description.
        detail: String,
    },
}

impl StorageError {
    /// Stable kind used for policy decisions; `OutputBoundsViolated` maps to `InvalidInput`.
    pub(crate) fn kind(&self) -> StorageErrorKind {
        match self {
            Self::NotFound { .. } => StorageErrorKind::NotFound,
            Self::AlreadyExists { .. } => StorageErrorKind::AlreadyExists,
            Self::PermissionDenied { .. } => StorageErrorKind::PermissionDenied,
            Self::ReadRefusal { class, .. } => *class,
            Self::Authentication { .. } => StorageErrorKind::Authentication,
            Self::ReadExcluded { .. } => StorageErrorKind::ReadExcluded,
            Self::RateLimited { .. } => StorageErrorKind::RateLimited,
            Self::Timeout { .. } => StorageErrorKind::Timeout,
            Self::Cancelled { .. } => StorageErrorKind::Cancelled,
            Self::InvalidInput { .. } => StorageErrorKind::InvalidInput,
            Self::OutputBoundsViolated => StorageErrorKind::InvalidInput,
            Self::Unsupported { .. } => StorageErrorKind::Unsupported,
            Self::PreconditionFailed { .. } => StorageErrorKind::PreconditionFailed,
            Self::CorruptData { .. } => StorageErrorKind::CorruptData,
            Self::TransientIo { .. } => StorageErrorKind::TransientIo,
            Self::UnknownOutcome { .. } => StorageErrorKind::UnknownOutcome,
            Self::Other { .. } => StorageErrorKind::Other,
        }
    }

    /// Whether a retry is meaningful for this kind. `UnknownOutcome` is NOT
    /// retriable: a lost response may already have committed the write.
    pub(crate) fn is_retriable(&self) -> bool {
        matches!(
            self.kind(),
            StorageErrorKind::RateLimited
                | StorageErrorKind::Timeout
                | StorageErrorKind::TransientIo
        )
    }

    /// Server-suggested retry delay; only `RateLimited` carries one.
    pub(crate) fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::RateLimited { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// Convenience constructor for `NotFound`.
    pub(crate) fn not_found(path: impl Into<String>) -> Self {
        Self::NotFound { path: path.into() }
    }

    /// Convenience constructor for `Unsupported`.
    pub(crate) fn unsupported(operation: impl Into<String>) -> Self {
        Self::Unsupported {
            operation: operation.into(),
        }
    }

    /// Convenience constructor for `InvalidInput`.
    pub(crate) fn invalid_input(detail: impl Into<String>) -> Self {
        Self::InvalidInput {
            detail: detail.into(),
        }
    }

    pub(crate) fn diagnosed_unknown(detail: impl Into<String>, diagnostic: FailureDiagnostic) -> Self {
        Self::UnknownOutcome { detail: detail.into(), diagnostic: Some(diagnostic) }
    }
    pub(crate) fn diagnostic(&self) -> Option<&FailureDiagnostic> {
        match self { Self::UnknownOutcome { diagnostic, .. } => diagnostic.as_ref(), _ => None }
    }
    /// Convenience constructor for `UnknownOutcome`.
    pub(crate) fn unknown_outcome(detail: impl Into<String>) -> Self {
        Self::UnknownOutcome {
            diagnostic: None,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { path } => write!(f, "not found: {path}"),
            Self::AlreadyExists { path } => write!(f, "already exists: {path}"),
            Self::PermissionDenied { path } => write!(f, "permission denied: {path}"),
            Self::ReadRefusal { signal, .. } => f.write_str(match signal {
                ReadSignal::Http403 => "read refused (HTTP 403; cause unconfirmed)",
                ReadSignal::RequestLimit => "read refused (request limit reported)",
                ReadSignal::ExpiredToken => "read refused (expired credential reported)",
            }),
            Self::Authentication { detail } => write!(f, "authentication failed: {detail}"),
            Self::ReadExcluded { remote } => write!(
                f,
                "remote explicitly excluded from recovery reads: {remote}"
            ),
            Self::RateLimited {
                retry_after,
                detail,
            } => match retry_after {
                Some(d) => write!(f, "rate limited (retry after {d:?}): {detail}"),
                None => write!(f, "rate limited: {detail}"),
            },
            Self::Timeout { detail } => write!(f, "timeout: {detail}"),
            Self::Cancelled { detail } => write!(f, "cancelled: {detail}"),
            Self::InvalidInput { detail } => write!(f, "invalid input: {detail}"),
            Self::OutputBoundsViolated => write!(f, "invalid input: rclone output bounds violated"),
            Self::Unsupported { operation } => write!(f, "unsupported operation: {operation}"),
            Self::PreconditionFailed { detail } => write!(f, "precondition failed: {detail}"),
            Self::CorruptData { found, expected } => {
                write!(f, "corrupt data: found {found}, expected {expected}")
            }
            Self::TransientIo { detail } => write!(f, "transient I/O error: {detail}"),
            Self::UnknownOutcome { detail, diagnostic } => {
                write!(f, "unknown outcome: {detail}")?;
                if let Some(d) = diagnostic { write!(f, " [diagnostic={d}]")?; }
                Ok(())
            },
            Self::Other { detail } => write!(f, "storage error: {detail}"),
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_classification_covers_all_variants() {
        assert_eq!(
            StorageError::not_found("x").kind(),
            StorageErrorKind::NotFound
        );
        assert_eq!(
            StorageError::AlreadyExists { path: "x".into() }.kind(),
            StorageErrorKind::AlreadyExists
        );
        assert_eq!(
            StorageError::PermissionDenied { path: "x".into() }.kind(),
            StorageErrorKind::PermissionDenied
        );
        assert_eq!(
            StorageError::Authentication { detail: "d".into() }.kind(),
            StorageErrorKind::Authentication
        );
        assert_eq!(
            StorageError::ReadExcluded {
                remote: "excluded".into()
            }
            .kind(),
            StorageErrorKind::ReadExcluded
        );
        assert_eq!(
            StorageError::RateLimited {
                retry_after: None,
                detail: "d".into()
            }
            .kind(),
            StorageErrorKind::RateLimited
        );
        assert_eq!(
            StorageError::Timeout { detail: "d".into() }.kind(),
            StorageErrorKind::Timeout
        );
        assert_eq!(
            StorageError::Cancelled { detail: "d".into() }.kind(),
            StorageErrorKind::Cancelled
        );
        assert_eq!(
            StorageError::invalid_input("d").kind(),
            StorageErrorKind::InvalidInput
        );
        assert_eq!(
            StorageError::unsupported("op").kind(),
            StorageErrorKind::Unsupported
        );
        assert_eq!(
            StorageError::PreconditionFailed { detail: "d".into() }.kind(),
            StorageErrorKind::PreconditionFailed
        );
        assert_eq!(
            StorageError::CorruptData {
                found: "a".into(),
                expected: "b".into()
            }
            .kind(),
            StorageErrorKind::CorruptData
        );
        assert_eq!(
            StorageError::TransientIo { detail: "d".into() }.kind(),
            StorageErrorKind::TransientIo
        );
        assert_eq!(
            StorageError::unknown_outcome("d").kind(),
            StorageErrorKind::UnknownOutcome
        );
        assert_eq!(
            StorageError::Other { detail: "d".into() }.kind(),
            StorageErrorKind::Other
        );
    }

    #[test]
    fn retriable_classification() {
        assert!(StorageError::RateLimited {
            retry_after: None,
            detail: "d".into()
        }
        .is_retriable());
        assert!(StorageError::Timeout { detail: "d".into() }.is_retriable());
        assert!(StorageError::TransientIo { detail: "d".into() }.is_retriable());
        // UnknownOutcome is NOT retriable: a lost response may have committed.
        assert!(!StorageError::unknown_outcome("d").is_retriable());
        assert!(!StorageError::not_found("x").is_retriable());
        assert!(!StorageError::ReadExcluded {
            remote: "excluded".into()
        }
        .is_retriable());
        assert!(!StorageError::unsupported("op").is_retriable());
        assert!(!StorageError::CorruptData {
            found: "a".into(),
            expected: "b".into()
        }
        .is_retriable());
    }

    #[test]
    fn retry_after_is_preserved_only_for_rate_limited() {
        let e = StorageError::RateLimited {
            retry_after: Some(Duration::from_secs(5)),
            detail: "slow down".into(),
        };
        assert_eq!(e.retry_after(), Some(Duration::from_secs(5)));
        assert_eq!(StorageError::not_found("x").retry_after(), None);
        assert_eq!(
            StorageError::RateLimited {
                retry_after: None,
                detail: "d".into()
            }
            .retry_after(),
            None
        );
    }

    #[test]
    fn display_and_error_trait_conversion() {
        let e = StorageError::CorruptData {
            found: "abc".into(),
            expected: "def".into(),
        };
        let rendered = format!("{e}");
        assert!(rendered.contains("corrupt"));
        // Implements std::error::Error + Send + Sync, so it converts to anyhow::Error.
        let _anyhow: anyhow::Error = e.into();
    }
}
