//! The status reflects this listing, not what another PC has already applied.
use crate::gui::i18n::tr;
use crate::pool::browse::{FileVersion, LocalChange};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Badge {
    Local,
    Waiting,
    Conflict,
    Published,
    Unknown,
}

impl Badge {
    pub(super) fn of(version: Option<&FileVersion>) -> Self {
        match version {
            Some(v) if v.conflict.is_some() => Self::Conflict,
            Some(v) if v.pending == Some(LocalChange::Saved) => Self::Local,
            Some(v) if v.pending.is_some() => Self::Waiting,
            Some(v) if v.visible.is_some() => Self::Published,
            _ => Self::Unknown,
        }
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Local => tr("Saved here · upload pending"),
            Self::Waiting => tr("Publication pending"),
            Self::Conflict => tr("Version conflict"),
            Self::Published => tr("Published"),
            Self::Unknown => tr("Status unknown"),
        }
    }

    pub(super) fn symbol(&self) -> &'static str {
        match self {
            Self::Local => "↑",
            Self::Waiting => "…",
            Self::Conflict => "!",
            Self::Published => "✓",
            Self::Unknown => "?",
        }
    }

    pub(super) fn hint(&self) -> &'static str {
        if matches!(self, Self::Published) {
            tr("A published revision is visible here. Other PCs may not have applied it yet.")
        } else {
            self.label()
        }
    }
}

#[cfg(test)]
#[test]
fn explorer_badge_does_not_call_pending_or_unknown_published() {
    use crate::pool::browse::ObservedRevision;
    assert_eq!(Badge::of(None), Badge::Unknown);
    let mut v = FileVersion {
        visible: Some(ObservedRevision {
            id: "id".into(),
            worker: "pc".into(),
        }),
        ..Default::default()
    };
    assert_eq!(Badge::of(Some(&v)), Badge::Published);
    v.pending = Some(LocalChange::Saved);
    assert_eq!(Badge::of(Some(&v)), Badge::Local);
    v.pending = Some(LocalChange::Unpublished);
    assert_eq!(Badge::of(Some(&v)), Badge::Waiting);
}
