//! Attribution for an observed metadata read. Never serialize error text, remote
//! names, object IDs, config paths or arbitrary provider response fields here.
use crate::storage::error::{ReadSignal, StorageError, StorageErrorKind};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cause {
    Http403,
    RequestLimit,
    AccessDenied,
    Authentication,
    Timeout,
    Connection,
    MissingRecord,
    InvalidRecord,
    Interrupted,
    Other,
}

impl Cause {
    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Http403 => "HTTP 403: cause unconfirmed",
            Self::RequestLimit => "Request limit reported",
            Self::AccessDenied => "Access denied",
            Self::Authentication => "Authentication failed",
            Self::Timeout => "Read timed out",
            Self::Connection => "Connection or I/O error",
            Self::MissingRecord => "Listed record unavailable",
            Self::InvalidRecord => "Metadata validation failed",
            Self::Interrupted => "Refresh interrupted",
            Self::Other => "Refresh failed: cause unknown",
        }
    }

    fn classify(error: &anyhow::Error) -> Self {
        match error.downcast_ref::<StorageError>() {
            Some(StorageError::ReadRefusal { signal, .. }) => match signal {
                ReadSignal::Http403 => Self::Http403,
                ReadSignal::RequestLimit => Self::RequestLimit,
                ReadSignal::ExpiredToken => Self::Authentication,
            },
            Some(e) => match e.kind() {
                StorageErrorKind::Authentication => Self::Authentication,
                StorageErrorKind::PermissionDenied => Self::AccessDenied,
                StorageErrorKind::RateLimited => Self::RequestLimit,
                StorageErrorKind::Timeout => Self::Timeout,
                StorageErrorKind::TransientIo => Self::Connection,
                StorageErrorKind::Cancelled => Self::Interrupted,
                StorageErrorKind::CorruptData => Self::InvalidRecord,
                StorageErrorKind::NotFound => Self::MissingRecord,
                _ => Self::Other,
            },
            None if error.is::<serde_json::Error>() => Self::InvalidRecord,
            None => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub(crate) struct Issue {
    /// One-based ordinal in the workspace's bound metadata_roots, not policy order.
    pub replica: Option<usize>,
    /// One-based row in the same sample's remotes. Never guess on ambiguous aliases.
    pub remote_row: Option<usize>,
    pub cause: Cause,
    /// Only used to build the per-drive monotonic schedule, never exported.
    #[serde(skip)]
    pub(super) read_wait: Option<std::time::Duration>,
}

impl Issue {
    pub(crate) fn unlocated(cause: Cause) -> Self {
        Self {
            replica: None,
            remote_row: None,
            cause,
            read_wait: None,
        }
    }

    pub(crate) fn from_error(error: &anyhow::Error) -> Self {
        error
            .downcast_ref::<Self>()
            .copied()
            .unwrap_or_else(|| Self::classify(error))
    }

    fn classify(error: &anyhow::Error) -> Self {
        let mut issue = Self::unlocated(Cause::classify(error));
        issue.read_wait = match error.downcast_ref::<StorageError>() {
            Some(StorageError::ReadRefusal { read_wait, .. }) => *read_wait,
            Some(StorageError::RateLimited { retry_after, .. }) => *retry_after,
            _ => None,
        };
        issue
    }

    pub(crate) fn at(index: usize, error: anyhow::Error) -> anyhow::Error {
        let issue = Self {
            replica: Some(index + 1),
            ..Self::classify(&error)
        };
        error.context(issue)
    }

    pub(crate) fn invalid(index: usize) -> Self {
        Self {
            replica: Some(index + 1),
            ..Self::unlocated(Cause::InvalidRecord)
        }
    }

    pub(crate) fn bind(mut self, roots: &[String], remotes: &[String]) -> Self {
        let alias = self
            .replica
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| roots.get(i))
            .and_then(|root| root.split_once(':'))
            .map(|(name, _)| name);
        if let Some(alias) = alias {
            let mut rows = remotes.iter().enumerate().filter(|(_, remote)| {
                remote
                    .trim()
                    .split_once(':')
                    .is_some_and(|(name, _)| name == alias)
            });
            if let (Some((i, _)), None) = (rows.next(), rows.next()) {
                self.remote_row = Some(i + 1);
            }
        }
        self
    }

    /// Look up an existing monitor label only at display time. Never include its path.
    pub(crate) fn location(
        &self,
        remotes: &[super::super::model::RemoteTraffic],
    ) -> Option<String> {
        let n = self.replica?;
        let alias = self
            .remote_row
            .and_then(|row| row.checked_sub(1))
            .and_then(|i| remotes.get(i))
            .and_then(|r| r.remote.trim().split_once(':'))
            .map(|(name, _)| name)
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 64
                    && s.chars().all(|c| c.is_alphanumeric() || "-_ .".contains(c))
            });
        Some(match alias {
            Some(name) => format!("#{n} ({name})"),
            None => format!("#{n}"),
        })
    }
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(n) = self.replica {
            write!(f, "metadata replica #{n}: ")?;
        }
        f.write_str(self.cause.description())
    }
}
