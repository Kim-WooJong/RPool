//! Incoming metadata is neither a publication receipt nor a peer acknowledgement.
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::monitor::format::retry_time;
use crate::monitor::model::{NetStatus, RemoteTraffic};
use crate::monitor::reception::Issue;
use eframe::egui;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct View {
    lines: Vec<String>,
    warning: bool,
}

fn reason(issue: Issue, remotes: &[RemoteTraffic]) -> String {
    let cause = tr(issue.cause.description());
    match issue.location(remotes) {
        Some(location) => trf(
            "Metadata store {store}: {reason}",
            &[("store", &location), ("reason", &cause)],
        ),
        None => cause.into(),
    }
}

pub(crate) fn startup_failure(issue: Issue) -> String {
    trf(
        "Cannot open the remote file list. {reason}. Local work is retained.",
        &[("reason", &reason(issue, &[]))],
    )
}

fn age(at: u64, now: u64) -> String {
    match now.checked_sub(at) {
        Some(s) => trf("{elapsed} ago", &[("elapsed", &super::format::duration(s))]),
        None => tr("Check the system clock").into(),
    }
}

impl View {
    pub(super) fn from_status(status: &NetStatus, now: u64) -> Self {
        let Some(pull) = &status.reception else {
            return Self {
                lines: vec![tr("Incoming metadata status unavailable").into()],
                warning: false,
            };
        };
        let warning = pull.stale(now);
        let mut lines = Vec::new();
        if warning {
            lines.push(tr("The file list on this PC may be out of date.").into());
        }
        lines.push(match pull.last_success_unix {
            Some(t) => trf(
                "Last complete list refresh: {age}",
                &[("age", &age(t, now))],
            ),
            None => tr("No complete list refresh recorded").into(),
        });
        if let Some(start) = pull.in_progress_since_unix {
            lines.push(trf(
                "Checking the remote list · started {age}",
                &[("age", &age(start, now))],
            ));
        }
        if let Some(failure) = &pull.failure {
            lines.push(trf(
                "Incomplete refreshes: {count} · first failure {age}",
                &[
                    ("count", &failure.consecutive),
                    ("age", &age(failure.since_unix, now)),
                ],
            ));
            if failure.partial {
                lines.push(tr("Some records could not be applied.").into());
            }
            lines.extend(
                failure
                    .issues
                    .iter()
                    .filter(|issue| !pull.read_waits.iter().any(|w| w.issue == **issue && w.not_before_unix > now))
                    .map(|issue| reason(*issue, &status.remotes)),
            );
        }
        for wait in pull.read_waits.iter().filter(|w| w.not_before_unix > now) {
            lines.push(trf(
                "{reason} · automatic read paused until {time}",
                &[
                    ("reason", &reason(wait.issue, &status.remotes)),
                    ("time", &retry_time(wait.not_before_unix)),
                ],
            ));
        }
        if let Some(t) = pull.next_retry_unix.filter(|&t| t > now) {
            lines.push(trf(
                "Earliest automatic refresh retry: {time} (in {wait})",
                &[("time", &retry_time(t)), ("wait", &super::format::duration(t - now))],
            ));
        }
        Self { lines, warning }
    }

    pub(super) fn show(&self, ui: &mut egui::Ui) {
        let color = if self.warning {
            theme::warning_colors(ui.visuals().dark_mode).1
        } else {
            theme::pal(ui).text
        };
        for text in &self.lines {
            ui.add(egui::Label::new(egui::RichText::new(text).color(color)).wrap());
        }
    }
}
