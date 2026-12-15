//! Per-stage histograms; rows can overlap and must not be summed.
use super::{caption, wrapped};
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::monitor::phase::{Kind, Row, Snapshot};
use eframe::egui;

// Below 20 observations this histogram's nearest-rank p95 is its maximum.
const MIN_P95_OBSERVATIONS: u64 = 20;

pub(super) fn show(ui: &mut egui::Ui, snapshot: Option<&Snapshot>) {
    let Some(snapshot) = snapshot else {
        caption(ui, tr("Phase timings unavailable"));
        return;
    };
    caption(
        ui,
        tr(
            "Per phase since monitor start. Counts include failures and partial results. Phases can overlap; do not add their durations.",
        ),
    );
    caption(
        ui,
        tr("p95 is a duration bucket, not an exact time, transfer speed, or count of stalls."),
    );
    if snapshot.first_read_untracked != 0 {
        caption(
            ui,
            trf(
                "First-read tracking skipped {n} read calls (bounded table)",
                &[("n", &snapshot.first_read_untracked)],
            ),
        );
    }
    if let Some(report) = &snapshot.routes {
        super::routes::show(ui, report);
    }
    use Kind::*;
    let groups: [(&str, &[Kind]); 5] = [
        (tr("First read"), &[FirstCloudRead, VfsReadPin]),
        (tr("Publication"), &[PublishPass]),
        (tr("Reception"), &[Pull]),
        (
            tr("Packing and upload"),
            &[
                PackGather,
                PackStage,
                PackUpload,
                IncrementalUpload,
                FullUpload,
            ],
        ),
        (tr("Local confirmation"), &[LocalSeal, LocalCommit]),
    ];
    for (title, kinds) in groups {
        ui.add_space(theme::SUBSECTION_GAP);
        wrapped(ui, egui::RichText::new(title).strong());
        if kinds.contains(&FirstCloudRead) {
            caption(
                ui,
                tr(
                    "The first observed cloud-revision read may use cache; it is not time to first byte.",
                ),
            );
        }
        for &kind in kinds {
            let row = snapshot.rows.iter().find(|row| row.kind == kind);
            phase_row(ui, tr(kind.label()), row);
        }
    }
    if snapshot
        .rows
        .iter()
        .any(|r| matches!(r.kind, FileReplica | FolderReplica))
    {
        ui.add_space(theme::SUBSECTION_GAP);
        ui.collapsing(tr("Publication replicas"), |ui| {
            caption(
                ui,
                tr("Replica numbers identify publication transports, not account rows."),
            );
            for row in snapshot
                .rows
                .iter()
                .filter(|r| matches!(r.kind, FileReplica | FolderReplica))
            {
                let ordinal = row.replica.map_or_else(|| "17+".into(), |n| n.to_string());
                let label = trf(
                    "{phase} #{ordinal}",
                    &[("phase", &tr(row.kind.label())), ("ordinal", &ordinal)],
                );
                phase_row(ui, &label, Some(row));
            }
        });
    }
}

fn phase_row(ui: &mut egui::Ui, label: &str, row: Option<&Row>) {
    ui.horizontal_wrapped(|ui| {
        wrapped(ui, egui::RichText::new(label).small());
        let Some(row) = row.filter(|r| r.completed != 0) else {
            caption(ui, tr("Not observed"));
            return;
        };
        if row.completed < MIN_P95_OBSERVATIONS {
            caption(ui, tr("Too few observations for p95"));
        } else {
            let band = row.p95_text();
            wrapped(
                ui,
                egui::RichText::new(trf("p95 {band}", &[("band", &band)]))
                    .monospace()
                    .strong(),
            );
        }
        let counts = trf(
            "{n} observations · {failed} failed · {partial} partial",
            &[
                ("n", &row.completed),
                ("failed", &row.failed),
                ("partial", &row.partial),
            ],
        );
        if row.failed != 0 || row.partial != 0 {
            let color = theme::warning_colors(ui.visuals().dark_mode).1;
            wrapped(ui, egui::RichText::new(counts).small().color(color));
        } else {
            caption(ui, counts);
        }
    });
}
