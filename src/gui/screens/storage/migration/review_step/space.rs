//! Read-only review of the frozen plan, without giving credit for future retirement.
use super::*;
use crate::migration::storage_budget::{DiskStoragePreview, StoragePreview};

fn size(value: Option<u64>) -> String {
    value
        .map(format_bytes)
        .unwrap_or_else(|| tr("unknown").into())
}

fn margin(value: Option<i128>) -> (String, StatusTone) {
    let Some(bytes) = value else {
        return (tr("Headroom unknown").into(), StatusTone::Neutral);
    };
    let value = u64::try_from(bytes.unsigned_abs())
        .map(format_bytes)
        .unwrap_or_else(|_| format!("{} B", bytes.unsigned_abs()));
    if bytes < 0 {
        (
            trf("Short by {size}", &[("size", &value)]),
            StatusTone::Error,
        )
    } else {
        (
            trf("Remaining at peak: {size}", &[("size", &value)]),
            StatusTone::Info,
        )
    }
}

pub(super) fn show(ui: &mut egui::Ui, preview: &StoragePreview) {
    ui.label(tr(
        "Physical peak preview (originals retained; retire credit 0)",
    ));
    ui.label(trf(
        "Peak local scratch: {size}",
        &[("size", &size(preview.local_scratch_peak_bytes))],
    ));
    let mut disks: Vec<_> = preview.disks.iter().collect();
    // Show a measured deficit first, then unknowns, then the smallest known surplus.
    disks.sort_by_key(|disk| order(disk.headroom_bytes));
    // One row per account: what is free, what the copies add at the peak, and
    // what is left; the space of the replaced originals comes back only at
    // clean-up (the used column shows both).
    // Six short columns; the scroll area only protects narrow windows.
    egui::ScrollArea::horizontal()
        .id_salt("migration-space-scroll")
        .show(ui, |ui| space_table(ui, &disks));
    // Reasons that block an account stay visible; only the extra detail folds.
    for disk in &disks {
        for reason in &disk.blocked_reasons {
            theme::hint(ui, reason);
        }
    }
    egui::CollapsingHeader::new(tr("Details per account"))
        .id_salt("migration-space-details")
        .show(ui, |ui| details(ui, &disks));
    for reason in &preview.blocked_reasons {
        theme::hint(ui, reason);
    }
}

/// One row per account (sorted by the caller).
fn space_table(ui: &mut egui::Ui, disks: &[&DiskStoragePreview]) {
    egui::Grid::new("migration-space-grid")
        .striped(true)
        .num_columns(6)
        .spacing([16.0, 4.0])
        .show(ui, |ui| {
            for head in [
                tr("Account"),
                tr("Free now"),
                tr("Extra at the peak"),
                tr("Room at the peak"),
                tr("Used now → after clean-up"),
                tr("Data in / out"),
            ] {
                ui.strong(head);
            }
            ui.end_row();
            for disk in disks {
                ui.strong(&disk.capacity_domain);
                ui.label(size(disk.current_free_bytes));
                ui.label(size(disk.additional_created_bytes));
                let (label, tone) = margin(disk.headroom_bytes);
                status_badge(ui, &label, tone);
                ui.label(format!(
                    "{} → {}",
                    size(disk.current_used_bytes),
                    size(disk.logical_after_retire_used_bytes)
                ));
                ui.label(format!(
                    "+{} / −{}",
                    size(disk.logical_move_in_bytes),
                    size(disk.logical_move_out_bytes)
                ));
                ui.end_row();
            }
        });
}

/// The per-account detail lines (copy and reserve).
fn details(ui: &mut egui::Ui, disks: &[&DiskStoragePreview]) {
    for disk in disks {
        ui.horizontal_wrapped(|ui| {
            ui.strong(&disk.capacity_domain);
            let (label, tone) = margin(disk.headroom_bytes);
            status_badge(ui, &label, tone);
            ui.label(trf(
                "Free {free} · extra {extra} · copy {copy}",
                &[
                    ("free", &size(disk.current_free_bytes)),
                    ("extra", &size(disk.additional_created_bytes)),
                    ("copy", &size(disk.actual_copy_bytes)),
                ],
            ));
        });
        theme::hint(ui, &trf("Used {used} → after retirement {after} · in/out {added}/{removed} · reserved {reserved}", &[
            ("used", &size(disk.current_used_bytes)),
            ("after", &size(disk.logical_after_retire_used_bytes)),
            ("added", &size(disk.logical_move_in_bytes)),
            ("removed", &size(disk.logical_move_out_bytes)),
            ("reserved", &format_bytes(disk.reserved_bytes)),
        ]));
    }
}

fn order(value: Option<i128>) -> (u8, i128) {
    match value {
        Some(n) if n < 0 => (0, n),
        None => (1, 0),
        Some(n) => (2, n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pressure_keeps_unknown_distinct_and_never_displays_a_deficit_as_free() {
        let mut values = [Some(70), Some(-1), None, Some(0), Some(-81)];
        values.sort_by_key(|&v| order(v));
        assert_eq!(values, [Some(-81), Some(-1), None, Some(0), Some(70)]);
        assert!(matches!(margin(Some(i128::MIN)).1, StatusTone::Error));
        assert!(matches!(margin(None).1, StatusTone::Neutral));
        assert!(matches!(margin(Some(0)).1, StatusTone::Info));
    }
}
