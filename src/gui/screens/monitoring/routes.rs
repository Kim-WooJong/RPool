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
        let text = trf(
            "Calls {n} · errors {errors} · fallback signals {fallback} · p95 {p95}",
            &[
                ("n", &row.calls),
                ("errors", &row.errors),
                ("fallback", &row.fallback),
                ("p95", &row.p95()),
            ],
        );
        ui.horizontal_wrapped(|ui| {
            ui.strong(label);
            ui.add(egui::Label::new(text).wrap());
            if row.calls < 20 {
                ui.small(tr("Few samples"));
            }
        });
    }
    if any {
        caption(ui, tr("Launch measures process creation only. Listing includes remote time. These times overlap; a fallback signal does not confirm a retry."));
    } else {
        caption(ui, tr("No transport samples yet."));
    }
}
