//! Step 1: say what changed, pick the pool and create the plan
//! (pool migrate plan) in a background thread. The few choices that matter sit
//! in front; probe depth, drive, placement and speed options are folded under
//! Advanced options, open when they are in use. Nothing here changes data:
//! planning only reads.
use super::state::MigrationForm;
use crate::gui::i18n::tr;
use crate::gui::state::GuiState;
use crate::gui::task::TaskRunner;
use crate::gui::theme;
use eframe::egui;

/// Whether an option under Advanced options differs from the plain default, so
/// the fold starts open and nothing set there stays hidden.
fn advanced_in_use(form: &MigrationForm) -> bool {
    form.probe_full
        || !form.include_drive.0
        || form.minimal_transfer
        || form.reapply_placement
        || form.measure_speed
        || form.download_mib_s > 0.0
        || form.upload_mib_s > 0.0
}

/// Probe depth, drive, placement and speed: the options behind the intent.
fn advanced(ui: &mut egui::Ui, form: &mut MigrationForm) {
    ui.label(egui::RichText::new(tr("Check shards")).strong());
    ui.horizontal_wrapped(|ui| {
        ui.radio_value(&mut form.probe_full, false, tr("Quick (sizes)"));
        ui.radio_value(&mut form.probe_full, true, tr("Full (hash)"))
            .on_hover_text(tr(
                "Reads and hashes every shard of affected archives. Slower, finds corrupt shards.",
            ));
    });
    ui.add_space(theme::SUBSECTION_GAP);
    ui.label(egui::RichText::new(tr("Drive")).strong());
    ui.checkbox(&mut form.include_drive.0, tr("Include the drive"))
        .on_hover_text(tr("Plans the drive's visible files too. They get new archives during the run and switch to a new drive layout when you adopt it."));
    ui.add_space(theme::SUBSECTION_GAP);
    ui.label(egui::RichText::new(tr("Placement")).strong());
    ui.checkbox(
        &mut form.minimal_transfer,
        tr("Minimal transfer (immutable shared objects)"),
    );
    if form.minimal_transfer {
        form.reapply_placement = false;
        ui.checkbox(
            &mut form.all_pcs_upgraded,
            tr("All PCs upgraded; older clients must not reconnect"),
        );
        ui.checkbox(
            &mut form.all_pcs_stopped,
            tr("All PCs stopped (mounts, uploads and migrations)"),
        );
        theme::hint(ui, tr("Shared originals remain protected; no reclaimed space is promised. Layout changes are blocked, never silently re-encoded."));
    }
    if ui
        .checkbox(&mut form.rebalance, tr("Rebalance existing data"))
        .on_hover_text(tr("Moves shards when account limits call for it, then spreads each coding group's data shards evenly over the accounts (faster reads), then closes sufficiently large free-space ratio gaps without undoing that spread. The plan notes show every account before and after."))
        .changed()
        && form.rebalance
    {
        form.reapply_placement = false;
    }
    if ui
        .checkbox(&mut form.reapply_placement, tr("Reapply placement (re-upload all files)"))
        .on_hover_text(tr("Restores and fully re-uploads every nonempty selected file using the pool's saved placement. This can transfer all data and needs temporary local disk and additional cloud space until originals are retired."))
        .changed()
        && form.reapply_placement
    {
        form.rebalance = false;
    }
    ui.add_space(theme::SUBSECTION_GAP);
    ui.label(egui::RichText::new(tr("Speed")).strong());
    ui.checkbox(&mut form.measure_speed, tr("Measure speed"))
        .on_hover_text(tr("Writes, reads back and deletes one 8 MiB test object per account under .rpool-sync/bench/."));
    ui.horizontal_wrapped(|ui| {
        ui.label(tr("Download MiB/s"));
        ui.add(
            egui::DragValue::new(&mut form.download_mib_s)
                .range(0.0..=100_000.0)
                .speed(0.5),
        );
        ui.label(tr("Upload MiB/s"));
        ui.add(
            egui::DragValue::new(&mut form.upload_mib_s)
                .range(0.0..=100_000.0)
                .speed(0.5),
        );
    });
    theme::hint(
        ui,
        if form.measure_speed {
            tr("Measured speeds replace the fields; the fields are used when a measurement fails. 0 = unknown.")
        } else {
            tr("0 = unknown: the plan then shows no time estimate.")
        },
    );
}

/// Renders step 1: what changed, the pool, the folded options and "Create
/// plan", which starts planning in the background (inputs disabled while
/// planning).
pub(super) fn show(ui: &mut egui::Ui, state: &mut GuiState, task: &mut TaskRunner) {
    // An interrupted migration is continued, not planned again: the banner
    // starts it only on its button, with the resume guards.
    super::intent_view::unfinished_banner(ui, state, task);
    let planning = state.migration.planning();
    ui.add_enabled_ui(!planning, |ui| {
        super::intent_view::intent_picker(ui, &mut state.migration);
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(tr("Pool")).strong());
            let mut chosen = state.migration.pool.clone();
            egui::ComboBox::from_id_salt("migration-pool")
                .selected_text(if chosen.is_empty() {
                    tr("Select pool")
                } else {
                    chosen.as_str()
                })
                .show_ui(ui, |ui| {
                    for name in &state.pool_names {
                        ui.selectable_value(&mut chosen, name.clone(), name.as_str());
                    }
                });
            if chosen != state.migration.pool {
                state.migration.select_pool(&chosen);
            }
        });
        let open = advanced_in_use(&state.migration);
        egui::CollapsingHeader::new(tr("Advanced options"))
            .id_salt("migration-plan-advanced")
            .default_open(open)
            .show(ui, |ui| advanced(ui, &mut state.migration));
    });
    super::intent_view::option_summary(ui, &state.migration);
    ui.horizontal_wrapped(|ui| {
        let can = !planning && !state.migration.pool.is_empty();
        if theme::primary_button(ui, can, tr("Create plan"))
            .on_hover_text(tr(
                "Checks every archive without changing its data, then saves the plan in the cloud journal.",
            ))
            .clicked()
        {
            let remotes = state
                .pool_definitions
                .get(&state.migration.pool)
                .map(|p| p.remotes.clone())
                .unwrap_or_default();
            state
                .migration
                .start_plan(&state.settings.rclone, remotes, state.settings.workers);
        }
        if planning {
            ui.spinner();
            ui.label(if state.migration.measure_speed {
                tr("Measuring speed and planning… this can take a while.")
            } else {
                tr("Planning… this can take a while.")
            });
        } else if state.migration.pool.is_empty() {
            theme::hint(ui, tr("Select a pool to plan."));
        }
    });
    if state.pool_names.is_empty() {
        theme::hint(
            ui,
            tr("No pool is saved yet; create one under Storage › Pools."),
        );
    }
}
