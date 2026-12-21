//! Rendering for the R6 new-PC recovery wizard. All transitions live in
//! `recover`; this file only draws explicit steps and forwards clicks.

use super::form::pick_path;
use super::recover::{
    pool_state, recover_destination, recover_request, restore_destination, restore_matches,
    restore_request, Block, Flow, Phase, Step,
};
use super::report;
use crate::gui::i18n::tr;
use crate::gui::theme;
use crate::protection::restic::Problem;
use eframe::egui;
use std::sync::atomic::Ordering;

/// Generic on purpose: the reason a record fails must not act as an oracle.
fn verify_text(problem: Problem) -> &'static str {
    match problem {
        Problem::Disabled => tr("This operation is disabled in this build."),
        _ => tr("The recovery record could not be verified. Check the record, the key file and their permissions."),
    }
}

/// Short, typed explanations for a step that cannot be offered.
fn block_text(block: Block) -> &'static str {
    match block {
        Block::Disabled => tr("This operation is disabled in this build."),
        Block::NoPool => tr("Select a saved pool in Target first. Nothing will run."),
        Block::PoolMismatch => tr("The recorded pool does not match the selected saved pool. Choose the matching pool in Target. Nothing will run."),
        Block::Selection => tr("The verified record is incomplete. Start over."),
        Block::Inputs => tr("Complete every input with absolute paths and a 64-digit executable digest."),
        Block::NotRecovered => tr("No matching recovery result is available. Restore stays blocked."),
        Block::WrongReceipt => tr("The recovery result does not match the verified record. Restore is blocked."),
        Block::Overlap => tr("The restore folder overlaps the recovered repository. Choose another parent folder."),
    }
}

/// Pool problems are already explained by the pool step.
fn show_block(ui: &mut egui::Ui, block: Block) {
    if !matches!(block, Block::NoPool | Block::PoolMismatch) {
        super::super::warn_text(ui, block_text(block));
    }
}

/// Selectable full path, never shortened or normalized for display.
fn path_label(ui: &mut egui::Ui, path: &std::path::Path) {
    ui.add(
        egui::Label::new(path.display().to_string())
            .wrap()
            .selectable(true),
    );
}

impl Flow {
    /// Draws the wizard. `pool` is empty unless a configured pool is selected;
    /// `other_busy` is true while the ordinary restic card has a job.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, rclone: &str, pool: &str, other_busy: bool) {
        theme::hint(ui, tr("Recover on a new PC in separate, explicit steps. Nothing is imported automatically or saved."));
        self.running(ui);
        if !self.previous.is_empty() {
            super::super::warn_text(ui, tr("Previous selection only. Review this outcome before continuing with different inputs."));
            for (_, result) in &self.previous {
                report::show(ui, result);
            }
            if ui.small_button(tr("Clear")).clicked() {
                self.previous.clear();
            }
            return;
        }
        let idle = !self.busy() && !other_busy;
        if other_busy {
            theme::hint(
                ui,
                tr("Another restic operation is running. Wait for it to finish."),
            );
        }
        match self.step() {
            Step::Record => self.record_step(ui, idle),
            step => {
                self.summary(ui, pool);
                if step == Step::Recover {
                    self.recover_step(ui, rclone, pool, idle);
                } else {
                    self.restore_step(ui, rclone, pool, idle);
                }
                ui.separator();
                if ui
                    .add_enabled(idle, egui::Button::new(tr("Start over")))
                    .clicked()
                {
                    self.reset();
                }
                theme::hint(ui, tr("Starting over discards the verified record, inputs and approvals. Earlier results stay visible for review."));
            }
        }
    }

    /// Progress of whichever worker is active, with cooperative cancel.
    fn running(&self, ui: &mut egui::Ui) {
        if self.verifying.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(tr("Verifying recovery record…"));
            });
        }
        if let Some(job) = self.job.as_ref().filter(|job| !job.settled) {
            let cancelling = job.cancel.load(Ordering::Relaxed);
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(if cancelling {
                    tr("Cancelling restic operation…")
                } else {
                    tr("Running restic operation…")
                });
                if ui
                    .add_enabled(!cancelling, egui::Button::new(tr("Cancel")))
                    .clicked()
                {
                    job.cancel();
                }
            });
        }
    }

    /// Step 1: explicit file selection and an explicit verify click.
    fn record_step(&mut self, ui: &mut egui::Ui, idle: bool) {
        ui.strong(tr("Step 1 · Verify the recovery record"));
        theme::hint(ui, tr("Choose the protected recovery record and its independent key file. Nothing is read until you verify."));
        let mut changed = false;
        ui.add_enabled_ui(idle, |ui| {
            changed |= pick_path(ui, tr("Recovery record file"), &mut self.record, false);
            changed |= pick_path(ui, tr("Independent record key file"), &mut self.key, false);
        });
        if changed {
            self.edited();
        }
        let ready = idle && self.record.is_some() && self.key.is_some();
        if ui
            .add_enabled(ready, egui::Button::new(tr("Verify record")))
            .clicked()
        {
            self.begin_verify();
            ui.ctx().request_repaint();
        }
        if let Some(problem) = self.verify_problem {
            super::super::warn_text(ui, verify_text(problem));
        }
    }

    /// Verified facts (never the ticket) and Step 2, the pool comparison.
    fn summary(&self, ui: &mut egui::Ui, pool: &str) {
        let Some(selection) = &self.selection else {
            return;
        };
        ui.strong(tr("Verified recovery record"));
        theme::hint(ui, tr("This record does not authenticate this PC or the storage server. Compare the pool, archive and snapshot with an independent copy."));
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Recorded pool"));
            ui.strong(selection.pool.as_str());
        });
        report::identifier(ui, tr("Archive"), &selection.archive);
        report::identifier(ui, tr("Snapshot ID"), &selection.snapshot);
        ui.separator();
        ui.strong(tr("Step 2 · Confirm the pool"));
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Selected pool"));
            ui.strong(if pool.is_empty() {
                tr("Select pool")
            } else {
                pool
            });
        });
        match pool_state(selection, pool) {
            Ok(()) => theme::hint(ui, tr("The recorded pool matches the selected saved pool.")),
            Err(block) => super::super::warn_text(ui, block_text(block)),
        }
    }

    /// Step 3: independent inputs, separate approval, R4 hand-off.
    fn recover_step(&mut self, ui: &mut egui::Ui, rclone: &str, pool: &str, idle: bool) {
        ui.separator();
        ui.strong(tr("Step 3 · Recover the repository"));
        if let Some((_, result)) = &self.recover_shown {
            report::show(ui, result);
        }
        if self.recover != Phase::Open {
            if self.recover == Phase::Spent {
                super::super::warn_text(ui, tr("Recovery was already attempted for this record. This wizard will not repeat it. Review the result, then start over if needed."));
            }
            return;
        }
        theme::hint(ui, tr("Recovery reads the repository from the selected pool and creates a new local encrypted repository. Files are restored only in the next step."));
        let mut changed = false;
        ui.add_enabled_ui(idle, |ui| {
            let inputs = &mut self.inputs;
            changed |= pick_path(ui, tr("Trusted restic 0.20.0 executable"), &mut inputs.executable, false);
            ui.horizontal_wrapped(|ui| {
                ui.label(tr("Executable SHA-256"));
                changed |= ui.text_edit_singleline(&mut inputs.sha256).changed();
            });
            theme::hint(ui, tr("Enter the 64 hexadecimal digits for this executable from an independent trusted source. Do not trust a digest computed from the file you just selected."));
            changed |= pick_path(ui, tr("Protected password file"), &mut inputs.password_file, false);
            changed |= pick_path(ui, tr("Protected SFTP route file (absolute path)"), &mut inputs.routes, false);
            changed |= pick_path(ui, tr("Existing protected parent folder"), &mut inputs.repo_parent, true);
        });
        if changed {
            self.edited();
        }
        let Some(selection) = &self.selection else {
            return;
        };
        ui.label(tr("New destination (must not exist; no overwrite)"));
        if let Some(path) = recover_destination(&self.inputs, selection) {
            path_label(ui, &path);
        }
        let plan = recover_request(selection, &self.inputs, pool);
        let mut reviewed = plan
            .as_ref()
            .is_ok_and(|request| self.target_review.as_ref() == Some(request));
        if !reviewed {
            self.target_review = None;
        }
        if ui.add_enabled(
            idle && plan.is_ok(),
            egui::Checkbox::new(
                &mut reviewed,
                tr("I independently checked this computer, the destination and the selected server trust settings for this recovery."),
            ),
        ).changed() {
            self.target_review = plan.as_ref().ok().filter(|_| reviewed).cloned();
        }
        let approved = reviewed && plan
            .as_ref()
            .is_ok_and(|request| self.recover_consent.as_ref() == Some(request));
        if !approved {
            self.recover_consent = None;
        }
        if let Err(block) = &plan {
            show_block(ui, *block);
        }
        let mut armed = approved;
        if ui
            .add_enabled(
                idle && reviewed && plan.is_ok(),
                egui::Checkbox::new(
                    &mut armed,
                    tr("I approve recovering a separate repository at the new path shown above."),
                ),
            )
            .changed()
        {
            self.recover_consent = match (&plan, armed) {
                (Ok(request), true) => Some(request.clone()),
                _ => None,
            };
        }
        if ui
            .add_enabled(
                idle && armed,
                egui::Button::new(tr("Recover repository from RPool")),
            )
            .clicked()
        {
            if let Ok(request) = plan {
                if self.recover_consent.take().as_ref() == Some(&request) {
                    self.start(request, rclone);
                    ui.ctx().request_repaint();
                }
            }
        }
    }

    /// Step 4: only reachable with a matching receipt; separate approval.
    fn restore_step(&mut self, ui: &mut egui::Ui, rclone: &str, pool: &str, idle: bool) {
        ui.separator();
        if let Some((_, result)) = &self.recover_shown {
            report::show(ui, result);
        }
        ui.strong(tr("Step 4 · Restore files"));
        if let Some((_, result)) = &self.restore_shown {
            report::show(ui, result);
            if let (Ok(done), Some(selection)) = (result, &self.selection) {
                if !restore_matches(selection, &done.data) {
                    super::super::warn_text(ui, tr("The restored snapshot does not match the verified record. Do not rely on this result."));
                }
            }
        }
        if self.restore != Phase::Open {
            if self.restore == Phase::Spent {
                super::super::warn_text(ui, tr("Restore was already attempted. This wizard will not repeat it or reuse its folder. Start over to restore elsewhere."));
            }
            return;
        }
        theme::hint(ui, tr("Choose a fresh parent folder outside the recovered repository. Files are restored from that exact snapshot only."));
        let mut changed = false;
        ui.add_enabled_ui(idle, |ui| {
            changed |= pick_path(
                ui,
                tr("Existing protected parent folder"),
                &mut self.inputs.restore_parent,
                true,
            );
        });
        if changed {
            self.edited();
        }
        let Some(selection) = &self.selection else {
            return;
        };
        ui.label(tr("New destination (must not exist; no overwrite)"));
        if let Some(path) = restore_destination(&self.inputs, selection) {
            path_label(ui, &path);
        }
        let plan = restore_request(selection, &self.inputs, pool, self.receipt.as_ref());
        let approved = plan
            .as_ref()
            .is_ok_and(|request| self.restore_consent.as_ref() == Some(request));
        if !approved {
            self.restore_consent = None;
        }
        if let Err(block) = &plan {
            show_block(ui, *block);
        }
        let mut armed = approved;
        if ui
            .add_enabled(
                idle && plan.is_ok(),
                egui::Checkbox::new(
                    &mut armed,
                    tr("I approve restoring this exact snapshot to the new folder shown above."),
                ),
            )
            .changed()
        {
            self.restore_consent = match (&plan, armed) {
                (Ok(request), true) => Some(request.clone()),
                _ => None,
            };
        }
        if ui
            .add_enabled(idle && armed, egui::Button::new(tr("Restore files")))
            .clicked()
        {
            if let Ok(request) = plan {
                if self.restore_consent.take().as_ref() == Some(&request) {
                    self.start(request, rclone);
                    ui.ctx().request_repaint();
                }
            }
        }
    }
}
