//! Pure, I/O-free state of the incident guide: the validated selection and its
//! exact child invocation, the strict reply reader, the typed evidence and the
//! three-step flow with its local checklist.
//!
//! Nothing here touches the file system, a process or the UI. Entries, results
//! and ticks live only in memory. The selection holds a path, so it has no
//! Debug; the facts hold only slot metadata and counts.

use super::super::request::Spec;
use super::plan::Check;
use crate::protection::readiness::incident::{IncidentReport, LockState};
use crate::protection::readiness::ScheduleReport;
use std::ffi::OsString;
use std::path::{Component, Path};
use std::time::Duration;

/// The reply is one tiny JSON line.
const OUTPUT_CAP: usize = 8 * 1024;
/// Time limit of the plain check.
const CHECK_LIMIT: Duration = Duration::from_secs(30);
/// Counting snapshot objects reads more of the repository.
const COUNT_LIMIT: Duration = Duration::from_secs(5 * 60);
/// Fixed reason for any reply that is not exactly the documented shape.
pub(super) const BAD_REPLY: &str = "Invalid incident reply";

/// Absolute, bounded, unambiguous local path. Pure string checks only.
fn local_path(value: &str) -> bool {
    let path = Path::new(value);
    value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
        && path.is_absolute()
        && path.file_name().is_some()
        && !path.components().any(|c| c == Component::ParentDir)
}

/// "--name=value": a value is never read as an option.
fn assign(name: &str, value: &str) -> OsString {
    let mut text = OsString::from(name);
    text.push("=");
    text.push(value);
    text
}

/// The exact inputs a result is bound to.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Selection {
    /// Absolute local repository path, as typed.
    repo: String,
    /// Whether snapshot objects are counted.
    count: bool,
}

impl Selection {
    /// None unless the repository entry is a valid absolute local path.
    pub(super) fn of(repo: &str, count: bool) -> Option<Self> {
        local_path(repo).then(|| Self { repo: repo.to_owned(), count })
    }

    /// The one read-only child invocation for this selection.
    pub(super) fn spec(&self) -> Spec {
        let mut args = vec![
            OsString::from("protection"),
            OsString::from("readiness"),
            OsString::from("incident"),
            assign("--repo", &self.repo),
        ];
        if self.count {
            args.push(OsString::from("--count-snapshots"));
        }
        Spec {
            args,
            timeout: if self.count { COUNT_LIMIT } else { CHECK_LIMIT },
            stdout_cap: OUTPUT_CAP,
        }
    }
}

/// What the lock observation said. Never "stale" or "idle".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lock {
    /// A lock exists.
    Present,
    /// None was seen at the moment of the check.
    NoneObserved,
    /// The lock state could not be read.
    Unknown,
}

/// The snapshot object count as asked and answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Count {
    /// Not asked for.
    NotRequested,
    /// Asked for, not answered.
    Unavailable,
    /// Unverified objects; not successful saves.
    Objects(u32),
}

/// A verified reply reduced to what the screen shows.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Facts {
    /// Local schedule record.
    pub checkpoint: ScheduleReport,
    /// Slot of the latest recorded attempt.
    pub last_attempt_slot: Option<u64>,
    /// Lock observation.
    pub lock: Lock,
    /// Count outcome, consistent with the request.
    pub count: Count,
}

/// The count a reply may carry, or None when it contradicts the request: a
/// reply that echoes another request or holds a count nobody asked for is
/// not trusted.
pub(super) fn count_of(asked: bool, requested: bool, objects: Option<u32>) -> Option<Count> {
    match (asked, requested, objects) {
        (false, false, None) => Some(Count::NotRequested),
        (true, true, Some(n)) => Some(Count::Objects(n)),
        (true, true, None) => Some(Count::Unavailable),
        _ => None,
    }
}

impl Facts {
    /// Facts from the parts of a reply, or None when the count does not match.
    pub(super) fn from_parts(
        asked_count: bool,
        checkpoint: ScheduleReport,
        last_attempt_slot: Option<u64>,
        lock: Lock,
        count_requested: bool,
        snapshot_objects: Option<u32>,
    ) -> Option<Self> {
        Some(Self {
            checkpoint,
            last_attempt_slot,
            lock,
            count: count_of(asked_count, count_requested, snapshot_objects)?,
        })
    }

    /// Facts from a parsed reply, only when it answers this very selection.
    fn of(report: &IncidentReport, asked: &Selection) -> Option<Self> {
        let lock = match &report.locks {
            LockState::Present => Lock::Present,
            LockState::NoneObserved => Lock::NoneObserved,
            LockState::Unknown => Lock::Unknown,
        };
        Self::from_parts(
            asked.count,
            report.checkpoint.clone(),
            report.last_attempt_slot,
            lock,
            report.count_requested,
            report.snapshot_objects,
        )
    }
}

/// The strict reader: the product's own parser, then the request match. Any
/// other reply is rejected whole.
pub(super) fn read(bytes: &[u8], asked: &Selection) -> Option<Facts> {
    let report = IncidentReport::parse(bytes)?;
    Facts::of(&report, asked)
}

/// What the user typed or the check returned.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Evidence {
    /// The user says the original PC cannot be consulted.
    Unavailable,
    /// The check failed or its reply was not trustworthy. Not safe.
    Unreadable,
    /// A verified local record.
    Record(Facts),
}

/// How the user described the situation in step 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    /// Read one local repository, read-only.
    Local,
    /// The original PC is gone; nothing is run.
    Unavailable,
}

/// The three screens of the guide.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Step {
    /// What the user knows.
    #[default]
    Choose,
    /// Plain actions for that evidence.
    Actions,
    /// Local reminders and the user-click link.
    Checklist,
}

impl Step {
    /// 1-based position for display.
    pub(super) fn number(self) -> u32 {
        match self {
            Self::Choose => 1,
            Self::Actions => 2,
            Self::Checklist => 3,
        }
    }
}

/// Which reminders are ticked, by bit.
#[derive(Clone, Copy, Default)]
struct Marks(u32);

/// Choice, evidence, step and ticks. Every reset drops the ticks.
#[derive(Default)]
pub(super) struct Flow {
    /// Explicit choice of step 1; None until the user clicks one.
    choice: Option<Choice>,
    /// Current screen.
    step: Step,
    /// Present only for a choice that has produced it.
    evidence: Option<Evidence>,
    /// Local reminders.
    marks: Marks,
}

impl Flow {
    /// The explicit choice, if any.
    pub(super) fn choice(&self) -> Option<Choice> {
        self.choice
    }

    /// The screen shown now.
    pub(super) fn step(&self) -> Step {
        self.step
    }

    /// The evidence so far.
    pub(super) fn evidence(&self) -> Option<&Evidence> {
        self.evidence.as_ref()
    }

    /// Selects a choice. A different choice drops everything earlier; the
    /// "original unavailable" choice has its evidence at once and runs nothing.
    pub(super) fn choose(&mut self, choice: Choice) {
        if self.choice != Some(choice) {
            self.reset(Some(choice));
        }
    }

    /// Input or context changed: drops evidence, ticks and progress, keeps the
    /// choice so the form stays.
    pub(super) fn invalidate(&mut self) {
        self.reset(self.choice);
    }

    /// Leaving: back to nothing chosen.
    pub(super) fn clear(&mut self) {
        self.reset(None);
    }

    /// Fresh state for a choice.
    fn reset(&mut self, choice: Option<Choice>) {
        *self = Self {
            choice,
            evidence: (choice == Some(Choice::Unavailable)).then_some(Evidence::Unavailable),
            ..Self::default()
        };
    }

    /// Stores the outcome of the local check. Only for the Local choice, once.
    pub(super) fn record(&mut self, evidence: Evidence) {
        if self.choice == Some(Choice::Local)
            && self.evidence.is_none()
            && !matches!(evidence, Evidence::Unavailable)
        {
            self.evidence = Some(evidence);
            self.marks = Marks::default();
        }
    }

    /// Step 1 can go on once there is evidence of some kind.
    pub(super) fn can_continue(&self) -> bool {
        self.step == Step::Choose && self.evidence.is_some()
    }

    /// Forward one screen; step 2 needs evidence.
    pub(super) fn next(&mut self) {
        self.step = match self.step {
            Step::Choose if self.evidence.is_some() => Step::Actions,
            Step::Actions => Step::Checklist,
            other => other,
        };
    }

    /// Back one screen; evidence stays.
    pub(super) fn back(&mut self) {
        self.step = match self.step {
            Step::Checklist => Step::Actions,
            _ => Step::Choose,
        };
    }

    /// Whether a reminder is ticked.
    pub(super) fn marked(&self, check: Check) -> bool {
        self.marks.0 & check.bit() != 0
    }

    /// Ticks or unticks a reminder. Local only.
    pub(super) fn set_mark(&mut self, check: Check, on: bool) {
        if on {
            self.marks.0 |= check.bit();
        } else {
            self.marks.0 &= !check.bit();
        }
    }

    /// How many of the listed reminders are ticked.
    pub(super) fn ticked(&self, list: &[Check]) -> usize {
        list.iter().filter(|check| self.marked(**check)).count()
    }
}
