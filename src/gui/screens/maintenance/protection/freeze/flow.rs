//! Pure, I/O-free state of the frozen-copy card: validated selections, the
//! exact child invocations, the strict reply reader and the approval flow.
//!
//! Nothing here touches the file system, a process or the UI. Selections,
//! approvals and results live only in memory and are never formatted for
//! logging: no type in this file implements Debug or Display.

use super::super::request::Spec;
use super::super::runner::Failure;
use serde::Deserialize;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// Folder created inside the chosen new destination by the product command.
pub(super) const LEAF: &str = "rpool-frozen-repo-v1";
/// The preview reads the repository inventory only.
const PREVIEW_LIMIT: Duration = Duration::from_secs(15 * 60);
/// The runner stops a child at its limit, which would interrupt a write, so the
/// freeze limit is deliberately generous; reaching it is reported as unconfirmed.
const FREEZE_LIMIT: Duration = Duration::from_secs(6 * 60 * 60);
/// Both replies are one tiny JSON object.
const OUTPUT_CAP: usize = 4 * 1024;
const PATH_MAX: usize = 4096;
/// Fixed reason for any reply that is not exactly the documented shape.
const BAD_REPLY: &str = "Invalid freeze reply";
const SCHEMA: &str = "rpool.restic.freeze.v1";

/// Which of the two product commands.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// Read-only count of what would be copied; yields the approval.
    Preview,
    /// The single write, bound to one preview's approval.
    Freeze,
}

/// Raw, unvalidated entries of the form. Session-only.
#[derive(Default)]
pub(super) struct Inputs {
    pub repo: String,
    pub slot: String,
    pub snapshot: String,
    pub to: String,
}

/// The exact validated inputs a preview, approval and result belong to.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Selection {
    pub repo: String,
    pub slot: u64,
    pub snapshot: String,
    pub to: String,
}

/// Absolute, bounded, canonical-looking local path, by string checks only. No
/// trailing, doubled or dot segments, so the spelling is exactly what is sent.
pub(super) fn local_path(value: &str) -> bool {
    value.len() > 1
        && value.len() <= PATH_MAX
        && value.starts_with('/')
        && value.trim() == value
        && !value.chars().any(char::is_control)
        && value[1..]
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// A full lowercase restic snapshot ID, never a prefix or alias.
pub(super) fn exact_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Digits only, nonzero, fits u64.
pub(super) fn parse_slot(value: &str) -> Option<u64> {
    (!value.is_empty() && value.len() <= 20 && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse::<u64>().ok())
        .flatten()
        .filter(|slot| *slot > 0)
}

impl Inputs {
    /// The validated selection, or None when any entry is not exact. The new
    /// destination may not be, contain or lie inside the live repository.
    pub(super) fn selection(&self) -> Option<Selection> {
        let slot = parse_slot(&self.slot)?;
        if !local_path(&self.repo) || !local_path(&self.to) || !exact_id(&self.snapshot) {
            return None;
        }
        let (repo, to) = (Path::new(&self.repo), Path::new(&self.to));
        if to.starts_with(repo) || repo.starts_with(to) {
            return None;
        }
        Some(Selection {
            repo: self.repo.clone(),
            slot,
            snapshot: self.snapshot.clone(),
            to: self.to.clone(),
        })
    }

    /// Whether anything was entered (to decide if a correction hint is due).
    pub(super) fn any(&self) -> bool {
        [&self.repo, &self.slot, &self.snapshot, &self.to]
            .iter()
            .any(|value| !value.is_empty())
    }
}

/// "--name=value": a value is never read as an option, and no shell is used.
fn assign(name: &str, value: &str) -> OsString {
    let mut text = OsString::from(name);
    text.push("=");
    text.push(value);
    text
}

/// An approval is exactly 64 lowercase hexadecimal digits.
pub(super) fn valid_approval(value: &str) -> bool {
    exact_id(value)
}

impl Selection {
    /// Exact child invocation. Product CLI:
    /// protection schedule --repo LIVE freeze-preview --expect-slot SLOT --snapshot ID --to NEW
    /// and the same arguments after the freeze verb, plus --confirm APPROVAL.
    pub(super) fn spec(&self, kind: Kind, approval: Option<&str>) -> Spec {
        let verb = match kind {
            Kind::Preview => "freeze-preview",
            Kind::Freeze => "freeze",
        };
        let mut args = vec![
            OsString::from("protection"),
            OsString::from("schedule"),
            assign("--repo", &self.repo),
            OsString::from(verb),
            assign("--expect-slot", &self.slot.to_string()),
            assign("--snapshot", &self.snapshot),
            assign("--to", &self.to),
        ];
        if let (Kind::Freeze, Some(approval)) = (kind, approval) {
            args.push(assign("--confirm", approval));
        }
        Spec {
            args,
            timeout: match kind {
                Kind::Preview => PREVIEW_LIMIT,
                Kind::Freeze => FREEZE_LIMIT,
            },
            stdout_cap: OUTPUT_CAP,
        }
    }

    /// Where the product command creates the copy.
    pub(super) fn target(&self) -> String {
        format!("{}/{LEAF}", self.to)
    }
}

/// Counts reported by the product command. Content-free: no names or IDs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Summary {
    pub slot: u64,
    pub files: u64,
    pub snapshots: u64,
    pub bytes: u64,
}

/// A validated reply; the approval exists only for a preview.
pub(super) struct Reply {
    pub summary: Summary,
    pub approval: Option<String>,
}

/// The documented JSON object and nothing else.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    schema: String,
    operation: String,
    slot: u64,
    files: u64,
    snapshots: u64,
    bytes: u64,
    remote_verified: bool,
    restore_verified: bool,
    #[serde(default)]
    approval: Option<String>,
}

/// Strict reader, run on the worker thread. Any deviation (extra or missing
/// field, wrong schema or operation, a claimed verification, an approval where
/// none belongs, another slot, no snapshot at all) is rejected whole.
pub(super) fn parse(bytes: &[u8], kind: Kind, slot: u64) -> Result<Reply, &'static str> {
    let wire: Wire = serde_json::from_slice(bytes).map_err(|_| BAD_REPLY)?;
    let operation = match kind {
        Kind::Preview => "freeze-preview",
        Kind::Freeze => "frozen",
    };
    let approval_ok = match (kind, &wire.approval) {
        (Kind::Preview, Some(approval)) => valid_approval(approval),
        (Kind::Freeze, None) => true,
        _ => false,
    };
    if wire.schema != SCHEMA
        || wire.operation != operation
        || wire.slot != slot
        || wire.snapshots == 0
        || wire.remote_verified
        || wire.restore_verified
        || !approval_ok
    {
        return Err(BAD_REPLY);
    }
    Ok(Reply {
        summary: Summary {
            slot: wire.slot,
            files: wire.files,
            snapshots: wire.snapshots,
            bytes: wire.bytes,
        },
        approval: wire.approval,
    })
}

/// Reader for the freeze reply: strict, and equal to the previewed counts.
pub(super) fn parse_frozen(bytes: &[u8], expected: Summary) -> Result<Reply, &'static str> {
    parse(bytes, Kind::Freeze, expected.slot).and_then(|reply| {
        if reply.summary == expected {
            Ok(reply)
        } else {
            Err(BAD_REPLY)
        }
    })
}

/// Unix seconds as an explicit UTC time, for the slot the user typed.
pub(super) fn utc(seconds: u64) -> Option<String> {
    chrono::DateTime::from_timestamp(i64::try_from(seconds).ok()?, 0)
        .map(|time| time.format("%Y-%m-%d %H:%M:%S UTC").to_string())
}

/// How a dispatched freeze ended, as far as can be known.
pub(super) enum FreezeOutcome {
    /// A valid reply with the previewed counts.
    Done(Summary),
    /// The command was never started, so nothing can have been written.
    NotStarted,
    /// Anything else (non-zero exit, timeout, oversized or unreadable reply,
    /// lost worker): the write may have happened completely, partly or not.
    Unconfirmed,
}

/// Maps the runner's result of a freeze. Only a failure to start proves that
/// nothing was written; a failed observation never means "not written".
pub(super) fn classify(result: Result<Reply, Failure>) -> FreezeOutcome {
    match result {
        Ok(Reply {
            summary,
            approval: None,
        }) => FreezeOutcome::Done(summary),
        Ok(_) => FreezeOutcome::Unconfirmed,
        Err(Failure::Start(_)) => FreezeOutcome::NotStarted,
        Err(_) => FreezeOutcome::Unconfirmed,
    }
}

/// A previewed state holding the one-shot approval. Never shown or formatted.
pub(super) struct Ready {
    pub summary: Summary,
    approval: String,
}

/// Phases of one selection.
#[derive(Default)]
pub(super) enum Phase {
    #[default]
    Idle,
    Previewing,
    PreviewFailed,
    Ready(Ready),
    /// The write was dispatched; carries the previewed counts it must match.
    Freezing(Summary),
    Frozen(Summary),
    Unconfirmed,
    NotStarted,
}

/// Content-free memory of a freeze whose selection was changed or left.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Previous {
    Frozen,
    Unconfirmed,
}

/// What the caller must do to its job after a transition.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    Nothing,
    /// A running read-only preview is obsolete. A write is never cancelled.
    CancelPreview,
}

/// Approval flow for one selection at a time.
#[derive(Default)]
pub(super) struct Flow {
    /// Selection the phase belongs to; None once invalidated.
    bound: Option<Selection>,
    phase: Phase,
    /// Deliberate acknowledgement for exactly the current preview.
    consent: bool,
    /// A dispatched freeze outlived its selection; its result stays private.
    stale: bool,
    previous: Option<Previous>,
}

impl Flow {
    pub(super) fn phase(&self) -> &Phase {
        &self.phase
    }

    pub(super) fn consent(&self) -> bool {
        self.consent
    }

    pub(super) fn stale(&self) -> bool {
        self.stale
    }

    pub(super) fn previous(&self) -> Option<Previous> {
        self.previous
    }

    pub(super) fn clear_previous(&mut self) {
        self.previous = None;
    }

    /// A new preview may start (never over a write, a result to acknowledge or
    /// an unacknowledged earlier outcome).
    pub(super) fn can_preview(&self) -> bool {
        self.previous.is_none()
            && matches!(
                self.phase,
                Phase::Idle | Phase::PreviewFailed | Phase::NotStarted | Phase::Ready(_)
            )
    }

    /// Drops everything bound to a selection that is no longer the current one.
    pub(super) fn sync(&mut self, current: Option<&Selection>) -> Effect {
        if self.bound.is_some() && self.bound.as_ref() != current {
            self.invalidate()
        } else {
            Effect::Nothing
        }
    }

    /// Target, input, context or screen changed, or the user left or cancelled:
    /// the approval and every shown count are discarded. A running preview is
    /// obsolete; a dispatched freeze is only detached from the screen.
    pub(super) fn invalidate(&mut self) -> Effect {
        self.consent = false;
        self.bound = None;
        match std::mem::take(&mut self.phase) {
            Phase::Previewing => Effect::CancelPreview,
            Phase::Freezing(expected) => {
                self.phase = Phase::Freezing(expected);
                self.stale = true;
                Effect::Nothing
            }
            Phase::Frozen(_) => {
                self.previous = Some(Previous::Frozen);
                Effect::Nothing
            }
            Phase::Unconfirmed => {
                self.previous = Some(Previous::Unconfirmed);
                Effect::Nothing
            }
            Phase::Idle | Phase::PreviewFailed | Phase::Ready(_) | Phase::NotStarted => {
                Effect::Nothing
            }
        }
    }

    /// Starts tracking a preview of exactly this selection.
    pub(super) fn begin_preview(&mut self, selection: Selection) -> bool {
        if !self.can_preview() {
            return false;
        }
        self.bound = Some(selection);
        self.phase = Phase::Previewing;
        self.consent = false;
        true
    }

    /// Takes the preview reply (None: failed) only while that preview is still
    /// the current phase; a late reply for an invalidated one is dropped.
    pub(super) fn preview_done(&mut self, reply: Option<Reply>) {
        if !matches!(self.phase, Phase::Previewing) {
            return;
        }
        let slot = self.bound.as_ref().map(|bound| bound.slot);
        self.phase = match reply {
            Some(Reply {
                summary,
                approval: Some(approval),
            }) if valid_approval(&approval) && slot == Some(summary.slot) => {
                Phase::Ready(Ready { summary, approval })
            }
            _ => Phase::PreviewFailed,
        };
    }

    /// The deliberate acknowledgement; only a held preview can be acknowledged.
    pub(super) fn set_consent(&mut self, on: bool) {
        self.consent = on && matches!(self.phase, Phase::Ready(_)) && self.bound.is_some();
    }

    /// Consumes the approval and the acknowledgement, exactly once, and only
    /// for the selection still on screen. The caller must spawn the freeze.
    pub(super) fn begin_freeze(
        &mut self,
        current: Option<&Selection>,
    ) -> Option<(Selection, Summary, String)> {
        let selection = self.bound.clone()?;
        if !self.consent || current != Some(&selection) {
            return None;
        }
        match std::mem::take(&mut self.phase) {
            Phase::Ready(ready) => {
                self.phase = Phase::Freezing(ready.summary);
                self.consent = false;
                Some((selection, ready.summary, ready.approval))
            }
            other => {
                self.phase = other;
                None
            }
        }
    }

    /// Records the end of the dispatched write. For a detached freeze only a
    /// content-free note remains.
    pub(super) fn freeze_done(&mut self, outcome: FreezeOutcome) {
        let Phase::Freezing(expected) = self.phase else {
            return;
        };
        let outcome = match outcome {
            FreezeOutcome::Done(summary) if summary != expected => FreezeOutcome::Unconfirmed,
            other => other,
        };
        if self.stale {
            self.stale = false;
            self.bound = None;
            self.phase = Phase::Idle;
            self.previous = match outcome {
                FreezeOutcome::Done(_) => Some(Previous::Frozen),
                FreezeOutcome::Unconfirmed => Some(Previous::Unconfirmed),
                FreezeOutcome::NotStarted => None,
            };
        } else {
            self.phase = match outcome {
                FreezeOutcome::Done(summary) => Phase::Frozen(summary),
                FreezeOutcome::NotStarted => Phase::NotStarted,
                FreezeOutcome::Unconfirmed => Phase::Unconfirmed,
            };
        }
    }

    /// Acknowledges a finished or failed result so a new preview can start.
    pub(super) fn dismiss(&mut self) {
        if matches!(
            self.phase,
            Phase::Frozen(_) | Phase::Unconfirmed | Phase::NotStarted | Phase::PreviewFailed
        ) {
            self.phase = Phase::Idle;
            self.bound = None;
            self.consent = false;
        }
    }
}
