//! Diagnostic measurements. Never present overlapping intervals as savings.
use super::{caption, wrapped};
use crate::gui::i18n::{tr, trf};
use crate::storage::rclone::route_cost::Report;
use eframe::egui;

pub(super) fn show(ui: &mut egui::Ui, r: &Report) {
    ui.add_space(8.);
    ui.separator();
    wrapped(ui, egui::RichText::new(tr("Adapter calls")).strong());
    let mut any = false;
    for (label, row) in [
        (tr("CLI launch"), r.spawn),
        (tr("CLI file listing"), r.files_only),
        (tr("Resident stat"), r.rc_stat),
        (tr("Resident read"), r.rc_read),
        (tr("Resident list"), r.rc_list),
        (tr("Resident upload"), r.rc_upload),
    ] {
        if row.calls == 0 {
            continue;
        }
        any = true;
        let text = if let Some(o) = row.outcomes {
            trf("Calls {n} · OK {ok} · not found {missing} · fallback signals {fallback} · p95 {p95}", &[
                ("n", &row.calls), ("ok", &o.ok), ("missing", &o.missing), ("fallback", &row.fallback), ("p95", &row.p95()),
            ])
        } else {
            trf(
                "Calls {n} · errors {errors} · fallback signals {fallback} · p95 {p95}",
                &[
                    ("n", &row.calls),
                    ("errors", &row.errors),
                    ("fallback", &row.fallback),
                    ("p95", &row.p95()),
                ],
            )
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(label);
            ui.add(egui::Label::new(text).wrap());
            if row.calls < 20 {
                ui.small(tr("Few samples"));
            }
        });
        if let Some(o) = row.outcomes {
            if row.errors > o.missing {
                caption(ui, trf("Denied {denied} · rate limited {limited} · timeout {timeout} · I/O {io} · cancelled {cancel} · exists {exists} · uncertain {unknown} · other {other}", &[
                    ("denied", &o.denied), ("limited", &o.limited), ("timeout", &o.timeout), ("io", &o.transient),
                    ("cancel", &o.cancelled), ("exists", &o.existing), ("unknown", &o.unknown), ("other", &o.other),
                ]));
            }
        }
    }
    if any {
        if [r.rc_stat, r.rc_read, r.rc_list, r.rc_upload]
            .iter()
            .any(|row| row.outcomes.is_none() && row.errors > 0)
        {
            caption(ui, tr("Older resident counters include not-found replies and cancellations in errors. Their breakdown is unavailable."));
        }
        caption(ui, tr("Launch measures process creation only. Listing includes remote time. These times overlap; a fallback signal does not confirm a retry."));
    } else {
        caption(ui, tr("No transport samples yet."));
    }
}
