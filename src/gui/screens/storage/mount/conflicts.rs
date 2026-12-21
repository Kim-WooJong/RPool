//! Pool-sync conflicts from the last synchronized metadata.
use super::form::MountForm;
use crate::gui::i18n::{tr, trf};
use eframe::egui;

/// Collapsible list of pool-sync conflicts from the session's last
/// `pool-sync-status.json`; hidden when no status was read.
pub(super) fn show(ui: &mut egui::Ui, form: &MountForm) {
    let Some(status) = &form.session.pool_status else {
        return;
    };
    let title = if status.conflicts.is_empty() {
        tr("Pool sync · no conflicts").to_string()
    } else {
        trf(
            "Pool sync · {n} conflict groups",
            &[("n", &status.conflicts.len())],
        )
    };
    egui::CollapsingHeader::new(title)
        .id_salt("mount-conflicts")
        .default_open(!status.conflicts.is_empty())
        .show(ui, |ui| {
            ui.small(tr("Last sync snapshot, not a live cloud view."));
            if let Some(spec) = &form.session.spec {
                ui.monospace(&spec.pool);
            }
            ui.small(trf(
                "{roots} metadata destinations",
                &[("roots", &status.roots.len())],
            ));
            for conflict in &status.conflicts {
                ui.collapsing(&conflict.path, |ui| {
                    let deletion = conflict.branches.iter().any(|b| b.file.is_none());
                    if deletion {
                        ui.strong(tr("Edit and deletion — neither is applied automatically."));
                    }
                    if conflict.path_collision || conflict.original_unavailable || conflict.ambiguous_original {
                        ui.weak(tr("No single safe original. Save the edits and review the paths manually."));
                    }
                    for original in &conflict.originals {
                        ui.horizontal(|ui| {
                            ui.label(trf("Original: {path}", &[("path", original)]));
                            if ui.small_button(tr("Copy path")).clicked() {
                                ui.ctx().copy_text(original.clone());
                            }
                        });
                    }
                    if conflict.original_unavailable {
                        ui.label(tr(
                            "No common original (for example, created concurrently).",
                        ));
                    }
                    if conflict.ambiguous_original {
                        ui.label(tr("Several common originals — review manually."));
                    }
                    for branch in &conflict.branches {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(format!(
                                "{} · {}",
                                branch.worker,
                                branch.file.as_deref().unwrap_or(tr("Deletion request"))
                            ));
                            if let Some(path) = &branch.file {
                                if ui.small_button(tr("Copy path")).clicked() {
                                    ui.ctx().copy_text(path.clone());
                                }
                            }
                            if ui.small_button(tr("Copy revision ID"))
                                .on_hover_text(&branch.revision)
                                .clicked()
                            {
                                ui.ctx().copy_text(branch.revision.clone());
                            }
                        });
                    }
                    ui.small(tr("Open Versions in Explorer to save the listed edits or review eligible published versions."));
                    ui.small(tr(
                        "All variants are kept; nothing is merged or discarded automatically.",
                    ));
                });
            }
        });
}
