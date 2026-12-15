//! Search box and coding filter above the Library › Uploaded archives table.

use super::query::Query;
use super::state::{CodingFilter, InventoryForm};
use crate::gui::i18n::tr;
use eframe::egui;

/// Draws the filter bar: free-text search (name, archive ID, manifest, pool,
/// remotes), the Reed-Solomon / plain coding filter and a Clear button.
/// Called by `inventory::archives` above the table.
pub(crate) fn show(ui: &mut egui::Ui, form: &mut InventoryForm) {
    ui.horizontal_wrapped(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut form.query)
                .hint_text(tr("Search files, archive IDs, remotes…"))
                .desired_width(280.0),
        );

        egui::ComboBox::from_id_salt("inventory-coding-filter")
            .selected_text(form.coding_filter.label())
            .show_ui(ui, |ui| {
                for filter in [
                    CodingFilter::All,
                    CodingFilter::ReedSolomon,
                    CodingFilter::Plain,
                ] {
                    ui.selectable_value(&mut form.coding_filter, filter, filter.label());
                }
            });

        if (!form.query.is_empty() || form.coding_filter != CodingFilter::All)
            && ui.button(tr("Clear")).clicked()
        {
            form.query.clear();
            form.coding_filter = CodingFilter::All;
        }
        search_help(ui, false);
        if Query::archives(&form.query).is_none() {
            ui.label(tr("Invalid search filter or range. See Search tips."));
        }
    });
}

/// Both search fields use the same operators, but not the same data sources.
pub(super) fn search_help(ui: &mut egui::Ui, drive: bool) {
    ui.menu_button(tr("Search tips"), |ui| {
        ui.set_max_width(360.0);
        let tip = |ui: &mut egui::Ui, text: &'static str| {
            ui.add(egui::Label::new(text).wrap());
        };
        tip(ui, tr("Keep spaces in a phrase. Combine filters with spaces; all must match."));
        ui.monospace("name:\"2026 Q1\" ext:pdf min:1KiB max:5MiB");
        tip(ui, tr("name: searches file names only. ext: matches the last extension. Logical size: whole bytes, KiB, MiB, GiB or TiB."));
        ui.monospace("from:2026-01-01 to:2026-12-31");
        tip(ui, tr("Stored copy creation date (UTC), not file modification time. Both limits are inclusive."));
        if drive {
            tip(ui, tr("Search direct children or check Search all folders for this drive. Empty searches stay in the current folder."));
            tip(ui, tr("dup:yes finds equal file hashes and sizes within the results. Date and duplicate filters skip pending, conflicting or unconfirmed versions."));
            tip(ui, tr("Logical totals count matching files once per path, not reclaimable disk space."));
        } else {
            tip(ui, tr("Plain text also searches IDs, manifests, pools and remotes. Sizes refer to original files."));
        }
    });
}
