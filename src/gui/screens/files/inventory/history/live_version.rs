//! Current *observed* revision metadata from the Explorer's listing, not
//! a claim that an offline PC or an open editor has no newer bytes.
use crate::gui::i18n::{tr, trf};
use crate::pool::browse::{FileVersion, LocalChange};
use eframe::egui;

pub(crate) fn short_id(id: &str) -> &str {
    &id[..id.char_indices().nth(10).map_or(id.len(), |(i, _)| i)]
}

pub(crate) fn summary(ui: &mut egui::Ui, file: &FileVersion) {
    if let Some(local) = file.pending {
        ui.weak(tr(match local {
            LocalChange::Saved => "Local save waiting to upload",
            LocalChange::Unpublished => "Revision waiting to publish",
            LocalChange::Deleted => "Local deletion not yet published",
        }));
    }
    if let Some(conflict) = &file.conflict {
        if conflict.path_collision && conflict.branches.len() == 1 {
            ui.strong(tr("Version conflict"));
        } else {
            ui.strong(tr("Concurrent versions — no single latest"));
        }
    } else if let Some(v) = &file.visible {
        ui.weak(trf(
            "Observed revision {id} · {pc}",
            &[("id", &short_id(&v.id)), ("pc", &v.worker)],
        ))
        .on_hover_text(&v.id);
    }
}

#[derive(Default)]
pub(super) struct Actions {
    pub(super) copy: Option<String>,
    pub(super) resolve: Option<(String, String)>,
}

pub(super) fn panel(
    ui: &mut egui::Ui,
    file: Option<&FileVersion>,
    can_save: bool,
    resolve_ready: bool,
) -> Actions {
    let Some(file) = file else {
        ui.weak(tr("No file is currently listed at this path."));
        return Actions::default();
    };
    summary(ui, file);
    let Some(group) = &file.conflict else {
        let copy = file
            .visible
            .as_ref()
            .filter(|_| file.pending.is_none())
            .and_then(|v| {
                ui.add_enabled(
                    can_save,
                    egui::Button::new(tr("Save observed revision as a local copy…")),
                )
                .clicked()
                .then(|| v.id.clone())
            });
        return Actions {
            copy,
            resolve: None,
        };
    };
    let mut actions = Actions::default();
    let eligible = resolve_ready
        && file.pending.is_none()
        && !group.path_collision
        && !group.original_unavailable
        && group.branches.len() >= 2
        && group.branches.iter().all(|branch| branch.file.is_some());
    egui::CollapsingHeader::new(tr("Concurrent changes"))
        .id_salt((&group.path, "live-conflict"))
        .default_open(true)
        .show(ui, |ui| {
            for path in &group.originals {
                ui.label(trf("Common original: {path}", &[("path", path)]));
            }
            for branch in &group.branches {
                let kind = match &branch.file {
                    Some(path) => trf("Conflict copy: {path}", &[("path", path)]),
                    None => tr("Deletion from another edit").to_owned(),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{} · {} · {}",
                        branch.worker,
                        short_id(&branch.revision),
                        kind
                    ))
                    .on_hover_text(&branch.revision);
                    if branch.file.is_some()
                        && ui
                            .add_enabled(can_save, egui::Button::new(tr("Save local copy…")))
                            .clicked()
                    {
                        actions.copy = Some(branch.revision.clone());
                    }
                    if !group.path_collision
                        && branch.file.is_some()
                        && group.branches.len() >= 2
                        && ui
                            .add_enabled(
                                eligible,
                                egui::Button::new(tr("Use selected version as canonical…")),
                            )
                            .on_disabled_hover_text(tr(
                                "Select a published edit of the same file to preview resolution.",
                            ))
                            .clicked()
                    {
                        actions.resolve = Some((group.path.clone(), branch.revision.clone()));
                    }
                });
            }
        });
    actions
}
