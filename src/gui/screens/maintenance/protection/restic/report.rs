//! Displays a historical restic result, never an rpool health assessment.

use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::protection::restic::{Data, Problem, Report};
use eframe::egui;

/// Shows typed results for exactly matching inputs, never subprocess output.
pub(super) fn show(ui: &mut egui::Ui, result: &Result<Report, Problem>) {
    ui.separator();
    let report = match result {
        Ok(report) => report,
        Err(problem) => {
            super::super::warn_text(ui, problem_text(*problem));
            if let Problem::Space(crate::backup::transfer::space::Fault::Short {
                required,
                available,
            }) = *problem
            {
                ui.label(trf(
                    "At the time of the check: {required} required, {available} available. Short by {missing} bytes.",
                    &[
                        ("required", &crate::presentation::format_bytes(required)),
                        ("available", &crate::presentation::format_bytes(available)),
                        ("missing", &required.saturating_sub(available)),
                    ],
                ));
            }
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
            ..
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
            if crate::protection::restic::LOCAL_WRITES {
                let added = (*data_added).max(*data_added_packed);
                match added.checked_add(crate::backup::transfer::space::margin(added)) {
                    Some(need) => {
                        ui.label(trf(
                            "Estimated minimum added local space: {size} ({bytes} bytes)",
                            &[
                                ("size", &crate::presentation::format_bytes(need)),
                                ("bytes", &need),
                            ],
                        ));
                        theme::hint(
                            ui,
                            tr("This is the larger of the two estimates plus a safety margin. It is not reserved and is rechecked when a backup starts. Other repository overhead may need more."),
                        );
                    }
                    None => theme::hint(
                        ui,
                        tr("The minimum added local space estimate is unavailable because the size is too large to calculate."),
                    ),
                }
            }
        }
        Data::Saved {
            snapshot,
            files,
            bytes,
            data_added_packed,
        } => {
            ui.strong(tr("Backup saved"));
            counts(ui, snapshot, *files, *bytes);
            ui.label(trf(
                "Packed bytes added: {bytes}",
                &[("bytes", data_added_packed)],
            ));
        }
        Data::Restored {
            snapshot,
            files,
            bytes,
        } => {
            ui.strong(tr("Files restored"));
            counts(ui, snapshot, *files, *bytes);
        }
        Data::PoolPlan {
            ticket: code,
            archive,
            snapshot,
            snapshots,
            files,
            bytes,
        } => {
            ui.strong(tr("Whole repository plan"));
            identifier(ui, tr("Archive"), archive);
            ui.label(trf("Restic snapshots: {count}", &[("count", snapshots)]));
            counts(ui, snapshot, *files, *bytes);
            ticket(ui, code);
        }
        Data::Delivered {
            ticket: code,
            archive,
            snapshot,
            resumed,
        } => {
            ui.strong(if *resumed {
                tr("Resumed delivery completed")
            } else {
                tr("Repository delivered")
            });
            identifier(ui, tr("Archive"), archive);
            identifier(ui, tr("Snapshot ID"), snapshot);
            ticket(ui, code);
        }
        Data::Recovered { archive, snapshot } => {
            ui.strong(tr(
                "Repository recovered. Restore files separately by snapshot ID.",
            ));
            identifier(ui, tr("Archive"), archive);
            identifier(ui, tr("Snapshot ID"), snapshot);
        }
    }
}

/// Renders opaque, selectable values without truncation or automatic copying.
pub(super) fn identifier(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.label(label);
    ui.add(
        egui::Label::new(egui::RichText::new(value).monospace())
            .wrap()
            .selectable(true),
    );
}

/// Displays the exact snapshot and the backend's operation totals.
fn counts(ui: &mut egui::Ui, snapshot: &str, files: u64, bytes: u64) {
    identifier(ui, tr("Snapshot ID"), snapshot);
    ui.label(trf(
        "Files: {files} · Bytes: {bytes}",
        &[("files", &files), ("bytes", &bytes)],
    ));
}

/// Remains available after a failed send, but never seeds the resume input.
pub(super) fn ticket(ui: &mut egui::Ui, value: &str) {
    identifier(ui, tr("Delivery ticket"), value);
    if ui.button(tr("Copy delivery ticket")).clicked() {
        ui.ctx().copy_text(value.to_owned());
    }
    theme::hint(
        ui,
        tr("Save this ticket separately before sending. You need it to resume or recover."),
    );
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
pub(super) fn problem_text(problem: Problem) -> &'static str {
    match problem {
        Problem::Disabled => tr("This operation is disabled in this build."),
        Problem::Consent => tr("Approval is missing or invalid. Review the operation again."),
        Problem::Changed => tr("Inputs changed. Review the source and create a new preview or plan."),
        Problem::Unconfirmed => tr("Writes may have occurred. Check the repository and destination before taking any further action. Do not retry blindly."),
        Problem::PartialRestore => tr("Recovery is unconfirmed. Keep any rpool-incomplete folder or partial target. Do not reuse it."),
        Problem::PartialBackup => tr("Some files could not be read. A partial snapshot may exist. Check the list before proceeding."),
        Problem::Transfer => tr("RPool transfer failed. Check the destination and saved ticket before continuing."),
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
        Problem::Space(crate::backup::transfer::space::Fault::Short { .. }) => tr(
            "There is not enough free local disk space for this operation. Free up space yourself and review again. Nothing was cleaned up automatically.",
        ),
        Problem::Space(crate::backup::transfer::space::Fault::Unknown) => tr(
            "Free local disk space could not be read, so the operation was not allowed to continue. Check disk space yourself and review again.",
        ),
    }
}
