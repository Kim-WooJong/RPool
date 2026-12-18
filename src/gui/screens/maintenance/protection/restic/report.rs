//! Displays a historical restic result, never an rpool health assessment.

use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::protection::restic::{Data, Problem, Report};
use eframe::egui;

/// Shows only typed results, with the check time and no identifying metadata
/// besides full snapshot IDs and times. Called for exactly matching inputs.
pub(super) fn show(ui: &mut egui::Ui, result: &Result<Report, Problem>) {
    ui.separator();
    let report = match result {
        Ok(report) => report,
        Err(problem) => {
            super::super::warn_text(ui, problem_text(*problem));
            return;
        }
    };
    ui.label(trf(
        "Restic {version} · Completed: {time}",
        &[
            ("version", &report.version),
            ("time", &checked_time(report.checked_at)),
        ],
    ));
    theme::hint(ui, tr("This result describes only that run, not current repository health or restore readiness."));
    match &report.data {
        Data::Snapshots { entries } => {
            ui.label(trf(
                "Restic snapshots: {count}",
                &[("count", &entries.len())],
            ));
            if !entries.is_empty() {
                egui::ScrollArea::vertical()
                    .id_salt("restic-snapshot-list")
                    .max_height(180.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for snapshot in entries {
                            ui.add(
                                egui::Label::new(egui::RichText::new(&snapshot.id).monospace())
                                    .wrap()
                                    .selectable(true),
                            );
                            ui.add(
                                egui::Label::new(snapshot.time.as_str())
                                    .wrap()
                                    .selectable(true),
                            );
                        }
                    });
            }
        }
        Data::Check {
            read_data,
            suggest_prune,
        } => {
            ui.label(if *read_data {
                tr("Full restic check completed, including all packs.")
            } else {
                tr("Restic structure check completed; pack data was not fully checked.")
            });
            if *suggest_prune {
                theme::hint(
                    ui,
                    tr("Restic reported that pruning may be useful. Nothing was pruned."),
                );
            }
        }
        Data::Preview {
            files_new,
            files_changed,
            files_unmodified,
            total_bytes_processed,
            data_added,
            data_added_packed,
        } => {
            ui.label(trf(
                "Files: {new} new · {changed} changed · {unmodified} unchanged",
                &[
                    ("new", files_new),
                    ("changed", files_changed),
                    ("unmodified", files_unmodified),
                ],
            ));
            ui.label(trf(
                "Source bytes processed: {bytes}",
                &[("bytes", total_bytes_processed)],
            ));
            ui.label(trf(
                "Estimated added bytes: {bytes} · Estimated packed bytes: {packed}",
                &[("bytes", data_added), ("packed", data_added_packed)],
            ));
            theme::hint(
                ui,
                tr("Preview estimates only, not bytes actually written or transferred."),
            );
        }
    }
}

/// Formats the backend's Unix seconds as an explicit UTC timestamp.
fn checked_time(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map_or_else(
            || tr("Completion time unavailable").to_owned(),
            |time| time.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        )
}

/// Translates only the backend's typed error, never subprocess diagnostics.
fn problem_text(problem: Problem) -> &'static str {
    match problem {
        Problem::Path => tr("Restic requires valid absolute local paths."),
        Problem::Binary => {
            tr("The restic executable could not be verified against the trusted SHA-256.")
        }
        Problem::Password => tr(
            "Restic could not use the protected password file. Check the file and its permissions.",
        ),
        Problem::Busy => {
            tr("The restic repository appears busy. Stop other writers before trying again.")
        }
        Problem::Version => tr("The selected executable must be restic 0.20.0."),
        Problem::Incomplete => {
            tr("Restic did not complete the requested operation. No result is available.")
        }
        Problem::Cancelled => tr("Restic operation cancelled."),
        Problem::Timeout => tr("The restic operation timed out."),
        Problem::Limit => tr("The restic operation exceeded a safety limit."),
        Problem::Output => tr("Restic returned unexpected output. No result is available."),
        Problem::Failed => tr("The restic operation failed."),
    }
}
