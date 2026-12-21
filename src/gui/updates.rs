//! Settings › General: the automatic-update choice, its checks and the banner.
//!
//! Everything that touches the disk or the network (`update::preferences`,
//! `set_mode`, `check`) runs on one short-lived worker thread at a time; the frame
//! loop only polls a channel. The worker wakes the UI when it ends. Nothing is
//! read at construction: `Panel::default()` does no IO and `start` only records
//! that the first `tick` should load the saved choice.
//!
//! The mode changes only when the user presses Save. Scheduled checks run only
//! for a saved mode other than Off, never while RPool is busy and never right
//! after a login start; the backend decides whether a check is due and what is
//! safe to stage. This file never installs, restarts or removes anything.
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::update::{self, Mode, Outcome};
use eframe::egui;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// First scheduled check after a normal GUI start.
const START_DELAY: Duration = Duration::from_secs(30);
/// First scheduled check after a start from the login item.
const LOGIN_DELAY: Duration = Duration::from_secs(10 * 60);
/// Time between scheduled attempts in a long-running GUI (the backend still
/// decides whether a check is due, so most attempts do nothing).
const POLL: Duration = Duration::from_secs(6 * 3600);
/// Retry after the backend reported it was busy.
const RETRY_BUSY: Duration = Duration::from_secs(15 * 60);
/// Retry after a failed check.
const RETRY_ERROR: Duration = Duration::from_secs(3600);
/// Re-test a due check while RPool is busy (safety net; the end of busy work
/// normally repaints on its own).
const BUSY_RECHECK: Duration = Duration::from_secs(30);
/// Retry reading the saved choice if that worker died.
const LOAD_RETRY: Duration = Duration::from_secs(5 * 60);
/// Longest backend error text shown, in characters.
const ERROR_MAX: usize = 300;

/// Where the user can fetch a release by hand.
const RELEASES_URL: &str = "https://github.com/Kim-WooJong/RPool/releases/latest";

/// Saved choice, its last timestamp and whether Automatic can work here.
#[derive(Clone, Copy)]
struct Prefs {
    mode: Mode,
    /// Unix seconds of the last scheduled check (0 = never).
    last: u64,
    supported: bool,
}

/// What the worker thread does.
#[derive(Clone, Copy, PartialEq)]
enum Job {
    Load,
    Save(Mode),
    Check { manual: bool },
}

/// A check result in GUI terms (the backend value is never kept).
#[derive(Clone, PartialEq, Eq)]
enum Status {
    Current,
    Available(String),
    Staged(String),
    Manual(String),
    Disabled,
    NotDue,
    RolledBack,
    InvalidRelease,
    Busy,
    Failed(String),
}

/// What the worker sends back; preferences are re-read after every job.
struct Report {
    prefs: Prefs,
    error: Option<String>,
    status: Option<Status>,
}

/// The running worker.
struct Worker {
    job: Job,
    rx: Receiver<Report>,
}

/// Repaints the UI when dropped, so the result (or a panic) is noticed
/// without polling.
struct Wake(egui::Context);
impl Drop for Wake {
    fn drop(&mut self) {
        self.0.request_repaint();
    }
}

/// Update controls and state; held by `gui::app`.
#[derive(Default)]
pub(crate) struct Panel {
    /// `start` was called.
    started: bool,
    /// The GUI was started by the login item.
    login: bool,
    started_at: Option<Instant>,
    /// The first load is still to be launched.
    load_due: bool,
    retry_load: Option<Instant>,
    prefs: Option<Prefs>,
    /// The choice shown in the form; saved only by the Save button.
    draft: Mode,
    worker: Option<Worker>,
    /// Result of the last finished check.
    status: Option<Status>,
    /// Last result worth keeping on screen (shown in the banner).
    sticky: Option<Status>,
    dismissed: bool,
    /// Outcome of the last save: (success, text).
    note: Option<(bool, String)>,
    next_auto: Option<Instant>,
    /// RPool reported unrelated work as running at the last tick.
    busy: bool,
}

impl Panel {
    /// Records the start; the saved choice is read by the first `tick`.
    /// `from_login`: the GUI was launched by the login item, so scheduled
    /// checks wait much longer.
    pub(crate) fn start(&mut self, from_login: bool) {
        if self.started {
            return;
        }
        self.started = true;
        self.login = from_login;
        self.started_at = Some(Instant::now());
        self.load_due = true;
    }

    /// Per-frame logic: collects a finished worker and launches a due scheduled
    /// check. `busy`: other app, CLI or mount work is running.
    pub(crate) fn tick(&mut self, ctx: &egui::Context, busy: bool) {
        self.busy = busy;
        if !self.started {
            return;
        }
        if let Some(worker) = self.worker.take() {
            match worker.rx.try_recv() {
                Ok(report) => self.finish(worker.job, report),
                Err(TryRecvError::Empty) => {
                    self.worker = Some(worker);
                    return;
                }
                Err(TryRecvError::Disconnected) => self.fail(
                    worker.job,
                    tr("The update worker stopped unexpectedly.").into(),
                ),
            }
        }
        if self.load_due {
            self.load_due = false;
            self.launch(ctx, Job::Load);
            return;
        }
        if let Some(at) = self.retry_load {
            let now = Instant::now();
            if now >= at {
                self.retry_load = None;
                self.launch(ctx, Job::Load);
            } else {
                ctx.request_repaint_after(at - now);
            }
            return;
        }
        if self.worker.is_some() || self.prefs.is_none() {
            return;
        }
        if !self.enabled() {
            self.next_auto = None;
            return;
        }
        let Some(due) = self.next_auto else {
            return;
        };
        let now = Instant::now();
        if now < due {
            ctx.request_repaint_after(due - now);
        } else if busy {
            ctx.request_repaint_after(BUSY_RECHECK);
        } else {
            self.launch(ctx, Job::Check { manual: false });
        }
    }

    /// The Settings › General card.
    pub(crate) fn show(&mut self, ui: &mut egui::Ui) {
        theme::card_section(
            ui,
            tr("Software updates"),
            Some(tr("Choose whether RPool looks for new releases on GitHub and prepares them. Nothing changes until you save.")),
            |_| {},
            |ui| self.body(ui),
        );
    }

    /// A notice under the rclone banner for a new, staged or rolled-back
    /// release; dismissable.
    pub(crate) fn banner(&mut self, ui: &mut egui::Ui) {
        if self.dismissed {
            return;
        }
        let Some(status) = self.sticky.as_ref() else {
            return;
        };
        let (tone, message) = message(status);
        let (fill, text) = tone_colors(tone, ui.visuals().dark_mode);
        egui::Panel::top("update-banner")
            .frame(
                egui::Frame::new()
                    .fill(fill)
                    .inner_margin(egui::Margin::symmetric(16, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(text, message);
                    if ui.small_button(tr("Dismiss notice")).clicked() {
                        self.dismissed = true;
                    }
                });
            });
    }

    /// Scheduled checks apply to the saved mode only.
    fn enabled(&self) -> bool {
        match self.prefs {
            Some(p) => match p.mode {
                Mode::Off => false,
                Mode::Notify => true,
                Mode::Automatic => p.supported,
            },
            None => false,
        }
    }

    /// Starts the worker for `job` (one at a time).
    fn launch(&mut self, ctx: &egui::Context, job: Job) {
        if self.worker.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let wake = Wake(ctx.clone());
        let spawned = std::thread::Builder::new()
            .name("rpool-update".into())
            .spawn(move || {
                let _wake = wake;
                let _ = tx.send(run(job));
            });
        match spawned {
            Ok(_) => self.worker = Some(Worker { job, rx }),
            Err(error) => self.fail(job, error_text(&error.to_string())),
        }
    }

    /// The worker could not run or died without a report.
    fn fail(&mut self, job: Job, error: String) {
        match job {
            Job::Load => self.retry_load = Some(Instant::now() + LOAD_RETRY),
            Job::Save(_) => {
                self.note = Some((
                    false,
                    trf(
                        "Could not save the update setting: {error}",
                        &[("error", &error)],
                    ),
                ))
            }
            Job::Check { .. } => {
                self.status = Some(Status::Failed(error));
                if self.enabled() {
                    self.next_auto = Some(Instant::now() + RETRY_ERROR);
                }
            }
        }
    }

    /// Applies a finished job.
    fn finish(&mut self, job: Job, report: Report) {
        let now = Instant::now();
        let Report {
            prefs,
            error,
            status,
        } = report;
        self.prefs = Some(prefs);
        match job {
            Job::Load => {
                self.draft = prefs.mode;
                if let Some(ref status) = status {
                    self.remember(status);
                    self.status = Some(status.clone());
                }
                let wait = if self.login { LOGIN_DELAY } else { START_DELAY };
                let ready = self.started_at.unwrap_or(now) + wait;
                self.next_auto = self.enabled().then(|| ready.max(now));
            }
            Job::Save(mode) => match error {
                None if prefs.mode == mode => {
                    self.draft = prefs.mode;
                    self.status = None;
                    self.sticky = None;
                    self.dismissed = false;
                    self.note = Some((true, tr("Update setting saved for this computer.").into()));
                    self.next_auto = self.enabled().then(|| now + START_DELAY);
                }
                None => {
                    self.note = Some((false, tr("The update setting was not applied.").into()));
                }
                Some(error) => {
                    self.note = Some((
                        false,
                        trf(
                            "Could not save the update setting: {error}",
                            &[("error", &error)],
                        ),
                    ));
                }
            },
            Job::Check { .. } => {
                let status = status
                    .or_else(|| error.map(Status::Failed))
                    .unwrap_or_else(|| {
                        Status::Failed(tr("The update worker stopped unexpectedly.").into())
                    });
                self.remember(&status);
                let wait = match status {
                    Status::Busy => RETRY_BUSY,
                    Status::Failed(_) => RETRY_ERROR,
                    _ => POLL,
                };
                self.next_auto = self.enabled().then(|| now + wait);
                self.status = Some(status);
            }
        }
    }

    /// Keeps results the user should still see after later, quieter checks.
    fn remember(&mut self, status: &Status) {
        if matches!(status, Status::Current) {
            self.sticky = None;
            return;
        }
        let keep = match (&self.sticky, status) {
            (_, Status::Staged(_)) => true,
            (Some(Status::Staged(old)), Status::Available(new) | Status::Manual(new)) => old != new,
            (_, Status::Available(_) | Status::Manual(_) | Status::RolledBack) => true,
            _ => false,
        };
        if keep && self.sticky.as_ref() != Some(status) {
            self.sticky = Some(status.clone());
            self.dismissed = false;
        }
    }

    fn body(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let working = self.worker.as_ref().map(|w| w.job);
        ui.label(trf(
            "Installed version: {version}",
            &[("version", &env!("CARGO_PKG_VERSION"))],
        ));
        let Some(prefs) = self.prefs else {
            if working.is_some() || self.load_due || !self.started {
                ui.horizontal(|ui| {
                    ui.spinner();
                    theme::hint(ui, tr("Loading update settings…"));
                });
                if self.started {
                    ctx.request_repaint_after(Duration::from_millis(200));
                }
            } else {
                theme::hint(
                    ui,
                    tr("Update settings could not be read yet. RPool will try again shortly."),
                );
            }
            return;
        };
        if prefs.last == 0 {
            theme::hint(ui, tr("No scheduled check has run on this computer yet."));
        } else {
            let age = age_text(now_unix().saturating_sub(prefs.last));
            theme::hint(ui, &trf("Last check: {age}", &[("age", &age)]));
        }
        ui.add_space(6.0);

        let idle = working.is_none();
        let options = [
            (
                Mode::Off,
                tr("Updates off"),
                tr("RPool never contacts GitHub on its own."),
            ),
            (
                Mode::Notify,
                tr("Notify me"),
                tr("RPool checks for new releases on a schedule and tells you when one is available. It installs nothing."),
            ),
            (
                Mode::Automatic,
                tr("Update automatically"),
                tr("RPool checks on a schedule, verifies a new release and stages it. It takes effect only after you restart RPool with rpool-gui."),
            ),
        ];
        for (mode, label, note) in options {
            let enabled = idle && (mode != Mode::Automatic || prefs.supported);
            let radio = egui::RadioButton::new(self.draft == mode, label);
            if ui.add_enabled(enabled, radio).clicked() {
                self.draft = mode;
                self.note = None;
            }
            ui.indent(("update-mode", label), |ui| {
                theme::hint(ui, note);
                if mode == Mode::Automatic && !prefs.supported {
                    theme::hint(
                        ui,
                        tr("Not available here: development builds and unsigned installs cannot update themselves."),
                    );
                }
            });
        }
        if prefs.mode == Mode::Automatic && !prefs.supported {
            ui.colored_label(
                tone_colors(Tone::Warn, ui.visuals().dark_mode).1,
                tr("Automatic updates are not available on this install, so RPool will not update itself. Choose Notify me or Updates off."),
            );
        }

        ui.add_space(6.0);
        ui.label(tr("Update checks contact only GitHub (api.github.com and github.com, releases of Kim-WooJong/RPool). Nothing about your pools, files or accounts is sent; like any web request, GitHub can see your IP address."));
        theme::hint(
            ui,
            tr("A check happens only on a schedule while a mode other than Off is saved, or when you press Check for updates now."),
        );
        theme::hint(
            ui,
            tr("This setting is saved on this computer for your user only. It is not synced to pools or other PCs, and it changes only when you save."),
        );
        theme::hint(
            ui,
            tr("Automatic updates need a signed release build. Releases that fail verification are ignored."),
        );
        if self.busy && self.enabled() {
            theme::hint(
                ui,
                tr("RPool is busy with other work, so scheduled checks wait until it has finished."),
            );
        }

        ui.add_space(6.0);
        let dirty = self.draft != prefs.mode;
        let can_save = idle && dirty && (self.draft != Mode::Automatic || prefs.supported);
        ui.horizontal_wrapped(|ui| {
            if theme::primary_button(ui, can_save, tr("Save update setting")).clicked() {
                self.note = None;
                self.launch(&ctx, Job::Save(self.draft));
            }
            if dirty
                && ui
                    .add_enabled(idle, egui::Button::new(tr("Discard changes")))
                    .clicked()
            {
                self.draft = prefs.mode;
            }
            if ui
                .add_enabled(idle, egui::Button::new(tr("Check for updates now")))
                .clicked()
            {
                self.launch(&ctx, Job::Check { manual: true });
            }
            if let Some(job) = working {
                ui.spinner();
                match job {
                    Job::Load => theme::hint(ui, tr("Loading update settings…")),
                    Job::Save(_) => theme::hint(ui, tr("Saving update setting…")),
                    Job::Check { .. } => theme::hint(ui, tr("Checking GitHub for a new release…")),
                }
            }
        });

        let dark = ui.visuals().dark_mode;
        if let Some((ok, text)) = &self.note {
            let tone = if *ok { Tone::Good } else { Tone::Bad };
            ui.colored_label(tone_colors(tone, dark).1, text);
        }
        let mut manual = false;
        for status in [self.sticky.as_ref(), self.status.as_ref()]
            .into_iter()
            .flatten()
            .fold(Vec::<&Status>::new(), |mut all, s| {
                if !all.contains(&s) {
                    all.push(s);
                }
                all
            })
        {
            let (tone, text) = message(status);
            ui.colored_label(tone_colors(tone, dark).1, text);
            manual |= matches!(status, Status::Manual(_) | Status::Available(_));
        }
        if manual {
            ui.hyperlink_to(tr("Open the GitHub releases page"), RELEASES_URL);
        }
    }
}

/// The worker body: one job, then a fresh read of the saved choice.
fn run(job: Job) -> Report {
    let mut error = None;
    let mut status = None;
    match job {
        Job::Load => status = update::queued_notice().map(status_of),
        Job::Save(mode) => {
            if let Err(e) = update::set_mode(mode) {
                error = Some(error_text(&format!("{e:#}")));
            }
        }
        Job::Check { manual } => match update::check(manual) {
            Ok(outcome) => status = Some(status_of(outcome)),
            Err(e) => error = Some(error_text(&format!("{e:#}"))),
        },
    }
    let (mode, last) = update::preferences();
    Report {
        prefs: Prefs {
            mode,
            last,
            supported: update::automatic_supported(),
        },
        error,
        status,
    }
}

fn status_of(outcome: Outcome) -> Status {
    match outcome {
        Outcome::Current => Status::Current,
        Outcome::Available(v) => Status::Available(version_text(&v)),
        Outcome::Staged(v) => Status::Staged(version_text(&v)),
        Outcome::Manual(v) => Status::Manual(version_text(&v)),
        Outcome::Disabled => Status::Disabled,
        Outcome::NotDue => Status::NotDue,
        Outcome::RolledBack => Status::RolledBack,
        Outcome::InvalidRelease => Status::InvalidRelease,
        Outcome::Busy => Status::Busy,
    }
}

/// A release tag as shown: no leading `v`, only version characters, bounded.
fn version_text(raw: &str) -> String {
    let shown: String = raw
        .trim()
        .trim_start_matches(['v', 'V'])
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        .take(40)
        .collect();
    if shown.is_empty() {
        "?".into()
    } else {
        shown
    }
}

/// Backend error text, single-line and bounded.
fn error_text(raw: &str) -> String {
    let line: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = line.trim();
    if line.chars().count() > ERROR_MAX {
        let cut: String = line.chars().take(ERROR_MAX).collect();
        format!("{cut}…")
    } else {
        line.to_string()
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// "5 min ago" style age.
fn age_text(seconds: u64) -> String {
    if seconds < 60 {
        tr("just now").into()
    } else if seconds < 3600 {
        trf("{n} min ago", &[("n", &(seconds / 60))])
    } else if seconds < 86_400 {
        trf("{n} h ago", &[("n", &(seconds / 3600))])
    } else {
        trf("{n} d ago", &[("n", &(seconds / 86_400))])
    }
}

#[derive(Clone, Copy)]
enum Tone {
    Good,
    Info,
    Neutral,
    Warn,
    Bad,
}

fn tone_colors(tone: Tone, dark: bool) -> (egui::Color32, egui::Color32) {
    match tone {
        Tone::Good => theme::success_colors(dark),
        Tone::Info => theme::info_colors(dark),
        Tone::Neutral => theme::neutral_colors(dark),
        Tone::Warn => theme::warning_colors(dark),
        Tone::Bad => theme::error_colors(dark),
    }
}

/// What a result says, and how serious it looks.
fn message(status: &Status) -> (Tone, String) {
    match status {
        Status::Current => (Tone::Good, tr("RPool is up to date.").into()),
        Status::Available(v) => (
            Tone::Info,
            trf("Version {version} is available.", &[("version", v)]),
        ),
        Status::Staged(v) => (
            Tone::Info,
            trf(
                "Version {version} is ready. To finish, close RPool, make sure no RPool app, command-line or mount work is running, then start RPool again with rpool-gui.",
                &[("version", v)],
            ),
        ),
        Status::Manual(v) => (
            Tone::Info,
            trf(
                "Version {version} is available, but this install cannot update itself. Install it yourself from the GitHub releases page.",
                &[("version", v)],
            ),
        ),
        Status::Disabled => (
            Tone::Neutral,
            tr("Nothing was requested because updates are turned off or not available.").into(),
        ),
        Status::NotDue => (
            Tone::Neutral,
            tr("No check was needed yet: the next scheduled check is not due.").into(),
        ),
        Status::RolledBack => (
            Tone::Warn,
            tr("An earlier update was rolled back and the previous version was kept.").into(),
        ),
        Status::InvalidRelease => (
            Tone::Warn,
            tr("The latest release is not valid or could not be verified, so it was ignored.").into(),
        ),
        Status::Busy => (
            Tone::Neutral,
            tr("Another update step is already running. Try again later.").into(),
        ),
        Status::Failed(e) => (
            Tone::Bad,
            trf("The update check failed: {error}", &[("error", e)]),
        ),
    }
}
