//! Manual, disabled-by-default status card for the local schedule record and the
//! recovery record. Everything here is read-only and session-only.
//!
//! Two human CLI calls are offered, each only after a click and as a bounded
//! child (time limit, output ceiling, cancel) through the shared protection
//! runner, so no file access happens on the UI thread:
//! protection readiness schedule --repo PATH
//! protection readiness recovery --record RECORD_PATH --key-file KEY_FILE_PATH
//! --expect-pool POOL --expect-archive ID --expect-snapshot FULL_ID
//! Neither call starts a backup, writes a record or arms a schedule. The key
//! file is passed by path only; its content, the expected IDs and the command's
//! own messages never reach the screen. Entries are never persisted. Any edit,
//! mode change or leaving the screen cancels a running child and discards the
//! shown result, so a late reply can never describe different inputs.
//!
//! Optional, temporary monitoring (schedule mode only): after an explicit
//! start, the same schedule query repeats about every 60 s, never overlapping,
//! only while this card is shown. It is off by default and never persisted. An
//! edit, mode change, pause, cancel, disabling the card or leaving the screen
//! stops it and discards its state. It only shows a local in-app attention
//! message: no backup is started and no OS or external notification is sent.
//! Repeat warnings are deduplicated per episode (see `watch`).

mod watch;

use super::request::Spec;
use super::runner::Failure;
use super::{field, running_status, theme, tr, warn_text, Job};
use crate::gui::i18n::trf;
use crate::gui::widgets::{status_badge, StatusTone};
use crate::protection::readiness::{AlertKind, Clock, Phase, Report, ScheduleReport};
use eframe::egui;
use std::ffi::OsString;
use std::path::{Component, Path};
use std::time::{Duration, Instant};
use watch::{Pace, Reading, Seen, Tracker};

/// Child output ceiling; both reports are tiny.
const OUTPUT_CAP: usize = 16 * 1024;
/// Longest accepted archive or snapshot identifier.
const TOKEN_MAX: usize = 128;

/// Which of the two fixed checks the form describes.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    /// Local schedule record of one repository.
    #[default]
    Schedule,
    /// Authenticated recovery record against expected identifiers.
    Recovery,
}

/// The exact inputs a result is bound to. Compared on every frame; a change
/// invalidates the running query and the shown result. No Debug: it holds paths.
#[derive(Clone, PartialEq, Eq)]
enum Selection {
    Schedule {
        repo: String,
    },
    Recovery {
        record: String,
        key_file: String,
        pool: String,
        archive: String,
        snapshot: String,
    },
}

/// Absolute, bounded, unambiguous local path. Pure string checks only: the UI
/// thread never touches the file system.
fn local_path(value: &str) -> bool {
    let path = Path::new(value);
    value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
        && path.is_absolute()
        && path.file_name().is_some()
        && !path.components().any(|c| c == Component::ParentDir)
}

/// A single exact identifier: printable ASCII, no spaces, never option-like.
fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= TOKEN_MAX
        && !value.starts_with('-')
        && value.bytes().all(|b| b.is_ascii_graphic())
}

/// "--name=value": a value is never read as an option.
fn assign(name: &str, value: &str) -> OsString {
    let mut text = OsString::from(name);
    text.push("=");
    text.push(value);
    text
}

impl Selection {
    /// The bounded child invocation, or None when any entry is not valid.
    fn spec(&self) -> Option<Spec> {
        let mut args = vec![OsString::from("protection"), OsString::from("readiness")];
        let timeout = match self {
            Self::Schedule { repo } => {
                if !local_path(repo) {
                    return None;
                }
                args.extend([OsString::from("schedule"), assign("--repo", repo)]);
                30
            }
            Self::Recovery {
                record,
                key_file,
                pool,
                archive,
                snapshot,
            } => {
                if !local_path(record)
                    || !local_path(key_file)
                    || !crate::protection::readiness::valid_recovery_pool(pool)
                    || !token(archive)
                    || !token(snapshot)
                {
                    return None;
                }
                args.extend([
                    OsString::from("recovery"),
                    assign("--record", record),
                    assign("--key-file", key_file),
                    assign("--expect-pool", pool),
                    assign("--expect-archive", archive),
                    assign("--expect-snapshot", snapshot),
                ]);
                120
            }
        };
        Some(Spec {
            args,
            timeout: Duration::from_secs(timeout),
            stdout_cap: OUTPUT_CAP,
        })
    }

    /// Only the exact schedule selection can be monitored.
    fn watchable(&self) -> bool {
        matches!(self, Self::Schedule { .. })
    }

    /// Whether a parsed reply is the variant this selection asked for.
    fn expects(&self, report: &Report) -> bool {
        matches!(
            (self, report),
            (Self::Schedule { .. }, Report::Schedule(_))
                | (Self::Recovery { .. }, Report::Recovery)
        )
    }
}

/// Temporary monitoring bound to one exact schedule selection. Never stored.
struct Watch {
    selection: Selection,
    pace: Pace,
    tracker: Tracker,
    /// When the latest check ended (Unix seconds); shown as explicit UTC.
    last_check: Option<u64>,
}

impl Watch {
    fn new(selection: Selection, now: Instant) -> Self {
        Self {
            selection,
            pace: Pace::starting(now),
            tracker: Tracker::default(),
            last_check: None,
        }
    }
}

/// Session-only card. Default is hidden, empty and starts nothing.
#[derive(Default)]
pub(super) struct Card {
    /// Explicit opt-in, initially off.
    enabled: bool,
    mode: Mode,
    repo: String,
    record: String,
    /// Path of the key file, never key text.
    key_file: String,
    pool: String,
    archive: String,
    snapshot: String,
    /// Binding of the pending or displayed outcome; None once invalidated.
    selection: Option<Selection>,
    /// Held until the child is reaped, also while it is being cancelled.
    job: Option<Job<Report>>,
    /// A validated report of the expected kind, or a content-free failure.
    result: Option<Result<Report, ()>>,
    /// Explicitly started monitoring; None means off.
    watch: Option<Watch>,
}

impl Card {
    /// Human navigation to a blank, read-only form. Never substitute a former
    /// record selection or a diagnostic result for the operator's own pins.
    pub(super) fn open_recovery_check(&mut self) {
        if !self.busy() {
            *self = Self {
                enabled: true,
                mode: Mode::Recovery,
                ..Self::default()
            };
        }
    }

    /// Whether the application must keep collecting the child.
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Cancels an obsolete query, stops monitoring and drops the shown result.
    /// Entries stay.
    pub(super) fn leave(&mut self) {
        if let Some(job) = &self.job {
            job.cancel();
        }
        self.selection = None;
        self.result = None;
        self.watch = None;
    }

    /// Collects a finished child without blocking, even while hidden. True
    /// while one is still running.
    pub(super) fn poll(&mut self) -> bool {
        if let Some(done) = self.job.as_ref().and_then(Job::poll) {
            self.job = None;
            // A cancelled child says nothing about the schedule.
            if !matches!(done.result, Err(Failure::Cancelled)) {
                self.accept(done.result.ok(), done.finished_unix, Instant::now());
            }
        }
        self.busy()
    }

    /// Takes a finished query's reply (None: failed or untrustworthy) only if
    /// its selection is still the bound one. Feeds monitoring from it too.
    fn accept(&mut self, report: Option<Report>, finished_unix: u64, now: Instant) {
        let Some(selection) = &self.selection else {
            return;
        };
        let outcome = report.filter(|r| selection.expects(r)).ok_or(());
        if let Some(watch) = self
            .watch
            .as_mut()
            .filter(|watch| &watch.selection == selection)
        {
            let reading = match &outcome {
                Ok(Report::Schedule(schedule)) => Some(Reading::of(schedule)),
                _ => None,
            };
            watch.tracker.observe(reading);
            watch.pace.finished(now);
            watch.last_check = Some(finished_unix);
        }
        self.result = Some(outcome);
    }

    /// Starts one bounded child for exactly this selection.
    fn start_job(&mut self, rclone: &str, selection: Selection, spec: Spec) {
        let expected = selection.clone();
        self.selection = Some(selection);
        self.job = Some(Job::spawn(rclone.to_owned(), spec, move |bytes| {
            Report::parse(bytes)
                .filter(|report| expected.expects(report))
                .ok_or("Invalid readiness reply")
        }));
    }

    fn current(&self) -> Selection {
        match self.mode {
            Mode::Schedule => Selection::Schedule {
                repo: self.repo.clone(),
            },
            Mode::Recovery => Selection::Recovery {
                record: self.record.clone(),
                key_file: self.key_file.clone(),
                pool: self.pool.clone(),
                archive: self.archive.clone(),
                snapshot: self.snapshot.clone(),
            },
        }
    }

    fn any_entry(&self) -> bool {
        match self.mode {
            Mode::Schedule => !self.repo.is_empty(),
            Mode::Recovery => ![
                &self.record,
                &self.key_file,
                &self.pool,
                &self.archive,
                &self.snapshot,
            ]
            .iter()
            .all(|v| v.is_empty()),
        }
    }

    /// Draws the card. blocked is true while another task or query runs.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, rclone: &str, blocked: bool) {
        // Compact attention indicator in the header; a copy, so the body can
        // borrow the card mutably.
        let badge = self.enabled.then(|| self.header_badge()).flatten();
        theme::card_section(
            ui,
            tr("Manual schedule and recovery record check"),
            Some(tr("Off by default and read-only. Nothing runs until you click, and nothing is written, scheduled or started.")),
            |ui| {
                if let Some((label, tone)) = badge {
                    status_badge(ui, label, tone);
                }
            },
            |ui| self.body(ui, rclone, blocked),
        );
    }

    /// Label and tone for the header while monitoring; None when it is off.
    fn header_badge(&self) -> Option<(&'static str, StatusTone)> {
        let watch = self.watch.as_ref()?;
        let Some(status) = watch.tracker.status() else {
            return Some((tr("Schedule monitor on"), StatusTone::Neutral));
        };
        Some(if !status.seen.needs_attention() {
            (tr("Schedule monitor on"), StatusTone::Neutral)
        } else if watch.tracker.unseen() {
            (tr("New attention needed"), seen_tone(status.seen))
        } else {
            (tr("Attention needed"), seen_tone(status.seen))
        })
    }

    /// Start/pause for the temporary monitor, and its due check. Only for the
    /// exact schedule selection on screen; each check is the same bounded query.
    fn monitor(&mut self, ui: &mut egui::Ui, rclone: &str, selection: &Selection, blocked: bool) {
        theme::hint(
            ui,
            tr("Optional temporary monitoring: while this card is open, the schedule record is read again about every 60 seconds. Off by default and never saved. It only shows a message here, never starts a backup and sends no system notification."),
        );
        let watching = self.watch.is_some();
        let can_start =
            !blocked && !self.busy() && selection.watchable() && selection.spec().is_some();
        let (mut start, mut pause) = (false, false);
        ui.horizontal_wrapped(|ui| {
            if watching {
                pause = ui.button(tr("Pause monitoring")).clicked();
            } else {
                start = ui
                    .add_enabled(can_start, egui::Button::new(tr("Start monitoring")))
                    .clicked();
            }
        });
        if pause {
            // A running check is cancelled and its late reply discarded.
            if self.busy() {
                self.leave();
            } else {
                self.watch = None;
            }
        }
        if start {
            self.watch = Some(Watch::new(selection.clone(), Instant::now()));
            self.selection = Some(selection.clone());
            self.result = None;
        }
        let Some(wait) = self
            .watch
            .as_ref()
            .map(|watch| watch.pace.due_in(Instant::now()))
        else {
            return;
        };
        if self.job.is_some() {
            return;
        }
        if wait.is_zero() && !blocked {
            match selection.spec() {
                Some(spec) => {
                    self.start_job(rclone, selection.clone(), spec);
                    ui.ctx().request_repaint();
                }
                None => self.watch = None,
            }
        } else {
            // Wake up for the next check; while blocked, look again shortly.
            ui.ctx()
                .request_repaint_after(wait.max(Duration::from_secs(1)));
        }
    }

    fn body(&mut self, ui: &mut egui::Ui, rclone: &str, blocked: bool) {
        ui.checkbox(&mut self.enabled, tr("Show manual readiness checks"));
        if !self.enabled {
            self.leave();
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.mode, Mode::Schedule, tr("Schedule status"));
            ui.selectable_value(&mut self.mode, Mode::Recovery, tr("Recovery record"));
        });
        match self.mode {
            Mode::Schedule => {
                field(
                    ui,
                    tr("Repository folder"),
                    &mut self.repo,
                    tr("Absolute path of the local repository to inspect"),
                );
            }
            Mode::Recovery => {
                field(
                    ui,
                    tr("Recovery record file"),
                    &mut self.record,
                    tr("Absolute path of the recovery record"),
                );
                field(
                    ui,
                    tr("Key file path"),
                    &mut self.key_file,
                    tr("Absolute path of the key file, never the key text"),
                );
                field(
                    ui,
                    tr("Expected pool"),
                    &mut self.pool,
                    tr("Exact pool name"),
                );
                field(
                    ui,
                    tr("Expected archive ID"),
                    &mut self.archive,
                    tr("Exact archive ID"),
                );
                field(
                    ui,
                    tr("Expected snapshot ID (full)"),
                    &mut self.snapshot,
                    tr("Full snapshot ID, not shortened"),
                );
            }
        }
        theme::hint(
            ui,
            tr("Entries stay in memory for this session only. Changing them or leaving this screen discards the result below."),
        );

        let selection = self.current();
        if self.selection.as_ref().is_some_and(|old| old != &selection)
            || self
                .watch
                .as_ref()
                .is_some_and(|w| w.selection != selection)
        {
            self.leave();
        }
        let spec = selection.spec();
        let label = match self.mode {
            Mode::Schedule => tr("Check schedule status"),
            Mode::Recovery => tr("Verify recovery record"),
        };
        ui.horizontal_wrapped(|ui| {
            let enabled = !blocked && !self.busy() && spec.is_some();
            if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                if let Some(spec) = spec {
                    self.result = None;
                    self.start_job(rclone, selection.clone(), spec);
                    ui.ctx().request_repaint();
                }
            }
        });
        if !self.busy() && selection.spec().is_none() && self.any_entry() {
            warn_text(
                ui,
                tr("Check the entries: paths must be absolute and the other values exact, without spaces."),
            );
        }
        if self.mode == Mode::Schedule {
            self.monitor(ui, rclone, &selection, blocked);
        }
        let cancelling = self.job.is_some() && self.selection.is_none();
        let mut cancel = false;
        if let Some(job) = &self.job {
            if cancelling {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.small(tr("Stopping the check…"));
                });
            } else {
                ui.horizontal(|ui| running_status(ui, Some(job.elapsed()), &mut cancel));
            }
        }
        if cancel {
            self.leave();
        }

        if let Some(watch) = &mut self.watch {
            show_watch(ui, watch);
        }

        match (&self.selection, &self.result) {
            (Some(_), Some(Ok(report))) => {
                ui.separator();
                match report {
                    Report::Schedule(schedule) => show_schedule(ui, schedule),
                    Report::Recovery => show_recovery(ui),
                }
            }
            (Some(Selection::Schedule { .. }), Some(Err(()))) => {
                ui.separator();
                warn_text(
                    ui,
                    tr("No trustworthy schedule status. The command's own message is not shown. Treat the schedule as unknown."),
                );
            }
            (Some(Selection::Recovery { .. }), Some(Err(()))) => {
                ui.separator();
                warn_text(
                    ui,
                    tr("No authenticated record match. The record, key file or an expected value did not check out, or the check could not finish. No details are shown."),
                );
            }
            _ => {}
        }
    }
}

fn phase_text(phase: Phase) -> &'static str {
    match phase {
        Phase::Ready => tr("Ready"),
        Phase::Preparing => tr("Preparing"),
        Phase::Intent => tr("Intent recorded"),
        Phase::PreviewFailed => tr("Preview failed"),
        Phase::PolicyChanged => tr("Policy changed"),
        Phase::ClockBackwards => tr("Clock went backwards"),
        Phase::BootChanged => tr("Boot changed"),
        Phase::ClockUnavailable => tr("Clock unavailable"),
        Phase::Uncertain => tr("Uncertain"),
        Phase::ScopeHeld => tr("Scope held for review"),
    }
}

fn phase_tone(phase: Phase) -> StatusTone {
    match phase {
        Phase::Ready => StatusTone::Info,
        Phase::Preparing => StatusTone::Neutral,
        _ => StatusTone::Warning,
    }
}

fn clock_text(clock: Clock) -> &'static str {
    match clock {
        Clock::Current => tr("Current"),
        Clock::Backwards => tr("Went backwards"),
        Clock::BootChanged => tr("Boot changed"),
        Clock::Unavailable => tr("Unavailable"),
        Clock::WindowOpen => tr("Inside the allowed UTC time window"),
        Clock::OutsideWindow => tr("Outside the allowed UTC time window"),
        Clock::Expired => tr("Scope expired"),
    }
}

/// Whether the time itself can be trusted. The scoped observations (window
/// open, outside the window, expired) are trusted current times, not clock
/// failures; only a step back, a changed boot or an unreadable clock are.
fn clock_trusted(clock: Clock) -> bool {
    match clock {
        Clock::Current | Clock::WindowOpen | Clock::OutsideWindow | Clock::Expired => true,
        Clock::Backwards | Clock::BootChanged | Clock::Unavailable => false,
    }
}

/// Whether a run can be due under this clock. Never outside the window and
/// never once the scope has expired.
fn clock_allows_due(clock: Clock) -> bool {
    match clock {
        Clock::Current | Clock::WindowOpen => true,
        Clock::OutsideWindow
        | Clock::Expired
        | Clock::Backwards
        | Clock::BootChanged
        | Clock::Unavailable => false,
    }
}

/// A whole number of the largest exact unit.
fn interval_text(seconds: u64) -> String {
    if seconds == 0 {
        trf("{n} second(s)", &[("n", &0)])
    } else if seconds % 86_400 == 0 {
        trf("{n} day(s)", &[("n", &(seconds / 86_400))])
    } else if seconds % 3_600 == 0 {
        trf("{n} hour(s)", &[("n", &(seconds / 3_600))])
    } else if seconds % 60 == 0 {
        trf("{n} minute(s)", &[("n", &(seconds / 60))])
    } else {
        trf("{n} second(s)", &[("n", &seconds)])
    }
}

/// Unix seconds as an explicit UTC time.
fn utc(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map_or_else(
            || tr("Time unavailable").to_owned(),
            |time| time.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        )
}

/// Every field is shown, including zero counts; nothing is folded into one
/// verdict, and a current clock is never read as healthy.
fn show_schedule(ui: &mut egui::Ui, report: &ScheduleReport) {
    let uncertain = matches!(report.phase, Phase::Intent | Phase::Uncertain);
    // An unconfirmed run outranks every other message; a held scope is next.
    // Neither one is ever read as a reason to retry.
    if uncertain {
        warn_text(ui, seen_message(Seen::Alert(AlertKind::Unconfirmed)));
    } else if report.phase == Phase::ScopeHeld {
        warn_text(ui, seen_message(Seen::Alert(AlertKind::ScopeHeld)));
        ui.label(scope_review_note());
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(tr("Phase"));
        status_badge(ui, phase_text(report.phase), phase_tone(report.phase));
    });
    ui.label(trf(
        "Clock: {state}",
        &[("state", &clock_text(report.clock))],
    ));
    ui.label(trf(
        "Interval: {value}",
        &[("value", &interval_text(report.interval_seconds))],
    ));
    let trusted = clock_trusted(report.clock);
    let may_be_due = clock_allows_due(report.clock);
    if trusted {
        if may_be_due {
            ui.label(trf("Next due: {time}", &[("time", &utc(report.next_due))]));
        } else {
            // Outside the window or expired: a slot time, but nothing can run.
            ui.label(trf(
                "Next slot (not runnable now): {time}",
                &[("time", &utc(report.next_due))],
            ));
        }
        ui.label(if report.due && may_be_due {
            tr("Due now: yes")
        } else {
            tr("Due now: no")
        });
    } else {
        ui.label(tr(
            "Next due and due state are not reliable while the clock is not current.",
        ));
    }
    ui.label(match report.last_saved_slot {
        Some(slot) => trf("Last saved slot: {time}", &[("time", &utc(slot))]),
        None => tr("Last saved slot: none recorded").to_owned(),
    });
    // The two counts are separate and add up; neither one hides the other.
    let skipped = report
        .missed_slots
        .saturating_add(report.unrecorded_missed_slots);
    ui.label(trf("Missed slots: {n}", &[("n", &report.missed_slots)]));
    ui.label(trf(
        "Missed slots with no record: {n}",
        &[("n", &report.unrecorded_missed_slots)],
    ));
    ui.label(trf("Missed slots in total: {n}", &[("n", &skipped)]));

    let scoped = matches!(
        report.clock,
        Clock::WindowOpen | Clock::OutsideWindow | Clock::Expired
    );
    if uncertain && scoped {
        ui.label(tr("Scope and time-window information here is secondary. Settle the unconfirmed run first; do not retry because of it."));
    }
    if report.phase != Phase::Ready && !uncertain && report.phase != Phase::ScopeHeld {
        warn_text(ui, tr("The schedule is not in the Ready phase. Treat it as needing attention and decide yourself."));
    }
    if !trusted {
        warn_text(
            ui,
            tr("The clock is not current, so timing in this status cannot be trusted."),
        );
    }
    match report.clock {
        Clock::Expired => warn_text(ui, seen_message(Seen::Alert(AlertKind::Expired))),
        Clock::OutsideWindow => {
            ui.label(seen_message(Seen::Alert(AlertKind::OutsideWindow)));
        }
        Clock::Current
        | Clock::WindowOpen
        | Clock::Backwards
        | Clock::BootChanged
        | Clock::Unavailable => {}
    }
    if skipped > 0 {
        warn_text(
            ui,
            tr("Slots were missed. A current clock does not make up for skipped slots."),
        );
    }
    if may_be_due && report.due {
        warn_text(
            ui,
            tr("A run is due. This panel never starts it; decide and run it yourself."),
        );
    }
    theme::hint(
        ui,
        tr("This is not a health verdict. It describes only the local schedule record, not whether a backup ran, remote data is present or a restore works."),
    );
}

fn seen_tone(seen: Seen) -> StatusTone {
    match seen {
        Seen::Unreadable => StatusTone::Warning,
        Seen::Alert(kind) => match kind {
            AlertKind::PreviewFailed | AlertKind::Unconfirmed => StatusTone::Error,
            AlertKind::PolicyChanged | AlertKind::Clock | AlertKind::Missed => StatusTone::Warning,
            AlertKind::ScopeHeld | AlertKind::Expired => StatusTone::Warning,
            AlertKind::Due | AlertKind::Clear => StatusTone::Info,
            AlertKind::Preparing | AlertKind::OutsideWindow => StatusTone::Neutral,
        },
    }
}

fn seen_label(seen: Seen) -> &'static str {
    match seen {
        Seen::Unreadable => tr("Schedule status unknown"),
        Seen::Alert(kind) => match kind {
            AlertKind::PreviewFailed => tr("Preview failed"),
            AlertKind::Unconfirmed => tr("Outcome unconfirmed"),
            AlertKind::PolicyChanged => tr("Policy changed"),
            AlertKind::Clock => tr("Clock problem"),
            AlertKind::Missed => tr("Missed slots"),
            AlertKind::Due => tr("Run due"),
            AlertKind::Preparing => tr("Preparing"),
            AlertKind::ScopeHeld => tr("Scope held for review"),
            AlertKind::Expired => tr("Scope expired"),
            AlertKind::OutsideWindow => tr("Outside allowed UTC window"),
            AlertKind::Clear => tr("No warning"),
        },
    }
}

/// One fixed, content-free sentence that says what to do. Failures and
/// unknowns never suggest a retry; due and preparing are not called failures.
fn seen_message(seen: Seen) -> &'static str {
    match seen {
        Seen::Unreadable => tr("The schedule record could not be read just now, so the status is unknown, not fine. Check that the repository folder and its journal are available. Nothing was retried or started."),
        Seen::Alert(kind) => match kind {
            AlertKind::PreviewFailed => tr("A preview failed and is held. Find out why before anything runs. This panel never retries or starts a backup."),
            AlertKind::Unconfirmed => tr("The outcome of an earlier run is unconfirmed. Inspect the repository and its logs first. Do not retry blindly: a retry could repeat or conflict with what may already have happened."),
            AlertKind::PolicyChanged => tr("The schedule policy changed after the record was made. Review the policy and decide yourself; nothing was run."),
            AlertKind::Clock => tr("The clock went backwards, the machine restarted or the time cannot be read, so due times cannot be trusted. Check the system time before relying on this schedule."),
            AlertKind::Missed => tr("Scheduled slots were missed. Look into why the backup did not run; this panel does not make them up."),
            AlertKind::Due => tr("A run is due. This is not a failure. This panel never starts it; decide and run it yourself."),
            AlertKind::Preparing => tr("A run is being prepared. This is normal activity, not a failure."),
            AlertKind::ScopeHeld => tr("A scope limit was exceeded, so the schedule is held for human review. The hold can come before a run started or after a save was already recorded, so do not assume that nothing was saved, or that a save is complete or within limits. This view does not retry, resume or widen anything."),
            AlertKind::Expired => tr("This schedule's scope has expired, so no new run will start. Expiry only limits new starts: a save begun earlier may still be running or unconfirmed. The schedule is not protecting new data now. Settle anything unconfirmed, held or missed first. A scope review or renew-after-boot cannot renew it, and the authorization is immutable. Nothing here renews or widens it."),
            AlertKind::OutsideWindow => tr("The time is outside the allowed UTC window of this schedule's scope, so no new run will start. The window only limits new starts: a save begun earlier may still be running or unconfirmed. This is expected, not a failure, but it is not an all-clear, and earlier records are not cleared."),
            AlertKind::Clear => tr("No warning in the local schedule record. This is not a health verdict."),
        },
    }
}

/// Guidance for a held scope, shown next to its message. A person must assess
/// it; nothing here reviews, releases, resumes or widens anything.
fn scope_review_note() -> &'static str {
    tr("To assess a scope hold: do not start or retry a backup. Compare the last saved slot with what you expect and, if unsure, check the original output first. Then decide yourself why the limit was exceeded. A review never widens the scope and nothing resumes automatically. This panel cannot review, release or resume it.")
}

/// Compact local attention message for the running monitor. Fixed texts and
/// counts only; no path, identifier or command output.
fn show_watch(ui: &mut egui::Ui, watch: &mut Watch) {
    ui.separator();
    let Some(status) = watch.tracker.status() else {
        ui.small(tr("Monitoring is on. Waiting for the first check…"));
        return;
    };
    let unseen = watch.tracker.unseen();
    ui.horizontal_wrapped(|ui| {
        status_badge(ui, seen_label(status.seen), seen_tone(status.seen));
        if unseen {
            status_badge(ui, tr("New"), StatusTone::Warning);
        }
    });
    if status.seen.needs_attention() {
        warn_text(ui, seen_message(status.seen));
    } else {
        ui.label(seen_message(status.seen));
    }
    if status.seen == Seen::Alert(AlertKind::ScopeHeld) {
        ui.label(scope_review_note());
    }
    if status.seen != Seen::Unreadable && status.missed > 0 {
        ui.label(trf("Missed slots in total: {n}", &[("n", &status.missed)]));
    }
    if status.new_missed > 0 {
        warn_text(
            ui,
            &trf(
                "{n} new missed slot(s) since the previous check",
                &[("n", &status.new_missed)],
            ),
        );
    }
    if status.unreadable > 1 {
        ui.label(trf(
            "Unreadable for {n} checks in a row",
            &[("n", &status.unreadable)],
        ));
    }
    if unseen && ui.small_button(tr("Mark as seen")).clicked() {
        watch.tracker.dismiss();
    }
    if let Some(time) = watch.last_check {
        ui.small(trf("Last check: {time}", &[("time", &utc(time))]));
    }
}

/// The unit report means only: the record authenticated and matched.
fn show_recovery(ui: &mut egui::Ui) {
    status_badge(ui, tr("Authenticated record match"), StatusTone::Info);
    ui.label(tr("The record authenticated with your key file and matched the pool, archive and snapshot you expected."));
    theme::hint(
        ui,
        tr("This is a match of the local record only. Remote presence was not checked and no restore was run, so it does not prove the data can be restored."),
    );
    if crate::protection::restic::POOL_WRITES {
        theme::hint(ui, tr("For a separate recovery, open Restic operations → New PC recovery wizard. Recheck both IDs before approving a new repository, then choose a different new folder for files."));
    }
}

#[cfg(test)]
#[test]
fn incident_navigation_opens_an_empty_recovery_check_without_starting_a_job() {
    let mut card = Card {
        repo: "previous".into(),
        pool: "unrelated".into(),
        key_file: "previous-key-path".into(),
        archive: "previous-archive".into(),
        snapshot: "previous-snapshot".into(),
        record: "previous-record".into(),
        result: Some(Ok(Report::Recovery)),
        ..Default::default()
    };
    card.open_recovery_check();
    assert!(card.enabled && card.mode == Mode::Recovery && !card.any_entry());
    assert!(card.repo.is_empty() && card.selection.is_none() && card.result.is_none());
    assert!(!card.busy() && card.watch.is_none() && card.current().spec().is_none());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recovery() -> Selection {
        Selection::Recovery {
            record: "/tmp/r.rec".into(),
            key_file: "/tmp/k.key".into(),
            pool: "pool".into(),
            archive: "arch".into(),
            snapshot: "snap".into(),
        }
    }

    #[test]
    fn schedule_spec_is_the_fixed_human_command() {
        let spec = Selection::Schedule {
            repo: "/tmp/repo".into(),
        }
        .spec()
        .unwrap();
        assert_eq!(
            spec.args,
            ["protection", "readiness", "schedule", "--repo=/tmp/repo"]
        );
        for bad in ["", "repo", "/", "/tmp/../x", " /tmp/x", "/tmp/x\n"] {
            assert!(
                Selection::Schedule { repo: bad.into() }.spec().is_none(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn recovery_spec_passes_paths_only_and_rejects_bad_entries() {
        let spec = recovery().spec().unwrap();
        assert_eq!(spec.args[..3], ["protection", "readiness", "recovery"]);
        assert!(spec.args.iter().any(|a| a == "--key-file=/tmp/k.key"));
        let Selection::Recovery {
            record,
            key_file,
            pool,
            archive,
            snapshot,
        } = recovery()
        else {
            unreachable!()
        };
        for variant in [
            Selection::Recovery {
                record: String::new(),
                key_file: key_file.clone(),
                pool: pool.clone(),
                archive: archive.clone(),
                snapshot: snapshot.clone(),
            },
            Selection::Recovery {
                record: record.clone(),
                key_file: "k.key".into(),
                pool: pool.clone(),
                archive: archive.clone(),
                snapshot: snapshot.clone(),
            },
            Selection::Recovery {
                record: record.clone(),
                key_file: key_file.clone(),
                pool: pool.clone(),
                archive: "-x".into(),
                snapshot: snapshot.clone(),
            },
            Selection::Recovery {
                record,
                key_file,
                pool,
                archive,
                snapshot: "a b".into(),
            },
        ] {
            assert!(variant.spec().is_none());
        }
    }

    fn schedule() -> Selection {
        Selection::Schedule {
            repo: "/tmp/repo".into(),
        }
    }

    fn report(phase: Phase) -> ScheduleReport {
        ScheduleReport {
            phase,
            clock: Clock::Current,
            interval_seconds: 3_600,
            next_due: 36_000,
            last_saved_slot: Some(32_400),
            missed_slots: 0,
            unrecorded_missed_slots: 0,
            due: false,
        }
    }

    /// A card as it is right after an explicit start on the schedule selection.
    fn watching() -> Card {
        let mut card = Card::default();
        card.selection = Some(schedule());
        card.watch = Some(Watch::new(schedule(), Instant::now()));
        card
    }

    fn unseen(card: &Card) -> bool {
        card.watch.as_ref().unwrap().tracker.unseen()
    }

    #[test]
    fn monitoring_is_off_by_default_and_schedule_only() {
        let card = Card::default();
        assert!(card.watch.is_none() && !card.enabled && !card.busy());
        assert!(card.header_badge().is_none());
        assert!(schedule().watchable());
        assert!(!recovery().watchable());
    }

    #[test]
    fn a_reply_without_a_bound_selection_is_discarded() {
        let mut card = Card::default();
        card.accept(
            Some(Report::Schedule(report(Phase::PreviewFailed))),
            1,
            Instant::now(),
        );
        assert!(card.result.is_none() && card.watch.is_none());
    }

    #[test]
    fn leaving_stops_monitoring_and_drops_a_late_reply() {
        let mut card = watching();
        card.leave();
        assert!(card.watch.is_none() && card.selection.is_none());
        card.accept(
            Some(Report::Schedule(report(Phase::PreviewFailed))),
            1,
            Instant::now(),
        );
        assert!(card.result.is_none() && card.watch.is_none());
    }

    #[test]
    fn a_reply_feeds_the_monitor_once_and_deduplicates() {
        let mut card = watching();
        let now = Instant::now();
        card.accept(
            Some(Report::Schedule(report(Phase::PreviewFailed))),
            100,
            now,
        );
        assert!(matches!(card.result, Some(Ok(_))) && unseen(&card));
        let watch = card.watch.as_ref().unwrap();
        assert_eq!(watch.last_check, Some(100));
        // The next check waits a full interval, so none can overlap.
        assert!(!watch.pace.due_in(now).is_zero());
        card.watch.as_mut().unwrap().tracker.dismiss();
        card.accept(
            Some(Report::Schedule(report(Phase::PreviewFailed))),
            200,
            now,
        );
        assert!(!unseen(&card));
    }

    #[test]
    fn a_failed_or_wrong_kind_reply_is_unknown_not_clear() {
        for reply in [None, Some(Report::Recovery)] {
            let mut card = watching();
            card.accept(reply, 5, Instant::now());
            assert!(matches!(card.result, Some(Err(()))));
            let status = card.watch.as_ref().unwrap().tracker.status().unwrap();
            assert_eq!(status.seen, Seen::Unreadable);
            assert!(unseen(&card));
            assert!(card
                .header_badge()
                .is_some_and(|(_, tone)| tone == StatusTone::Warning));
        }
    }

    #[test]
    fn a_reply_for_another_watch_selection_does_not_feed_the_monitor() {
        let mut card = watching();
        card.watch = Some(Watch::new(
            Selection::Schedule {
                repo: "/tmp/other".into(),
            },
            Instant::now(),
        ));
        card.accept(
            Some(Report::Schedule(report(Phase::PreviewFailed))),
            1,
            Instant::now(),
        );
        assert!(card.watch.as_ref().unwrap().tracker.status().is_none());
    }

    #[test]
    fn every_alert_has_a_distinct_label_and_a_message() {
        let kinds = [
            AlertKind::PreviewFailed,
            AlertKind::Unconfirmed,
            AlertKind::PolicyChanged,
            AlertKind::Clock,
            AlertKind::Missed,
            AlertKind::Due,
            AlertKind::Preparing,
            AlertKind::Clear,
        ];
        let mut labels: Vec<&str> = kinds.iter().map(|k| seen_label(Seen::Alert(*k))).collect();
        labels.push(seen_label(Seen::Unreadable));
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), kinds.len() + 1);
        for kind in kinds {
            assert!(!seen_message(Seen::Alert(kind)).is_empty());
        }
        // Due and preparing are activity, not failure.
        assert_eq!(
            seen_tone(Seen::Alert(AlertKind::Preparing)),
            StatusTone::Neutral
        );
        assert_eq!(seen_tone(Seen::Alert(AlertKind::Due)), StatusTone::Info);
        assert_eq!(
            seen_tone(Seen::Alert(AlertKind::Unconfirmed)),
            StatusTone::Error
        );
    }

    #[test]
    fn selections_of_other_modes_never_compare_equal() {
        assert!(
            recovery()
                != Selection::Schedule {
                    repo: "/tmp/repo".into()
                }
        );
    }
}
