use super::{job::RowState, Mode, Panel, Review, Rules};
use crate::collections::organize::{Problem, Row, LAB};
use crate::gui::i18n::{tr, trf};
use crate::gui::{theme, widgets::section_header};
use crate::presentation::format_bytes;
use eframe::egui;

pub(super) enum Intent {
    None,
    Close,
    Plan,
    Apply,
}

pub(super) fn message(e: Problem) -> &'static str {
    match e {
        Problem::Input => tr("Check the folder, filters, label or destination."),
        Problem::Unavailable => tr("Organizer unavailable. No automatic retry."),
        Problem::Workspace => tr("Workspace unavailable or ambiguous. Refresh Explorer."),
        Problem::Destination => {
            tr("Destination folder not found. Check the exact path and letter case.")
        }
        Problem::Stale => tr("Preview expired or changed. Request a new preview."),
        Problem::Selection => tr("Invalid selection. Request a new preview."),
        Problem::Consumed => tr("Approval already used. Check the result before starting again."),
        Problem::Blocked => tr("Operation blocked. Check the current file state."),
    }
}

fn field(ui: &mut egui::Ui, title: &str, text: &mut String) -> bool {
    ui.horizontal_wrapped(|ui| {
        ui.label(title);
        ui.push_id(title, |ui| ui.text_edit_singleline(text).changed())
            .inner
    })
    .inner
}

impl Rules {
    fn edit(&mut self, ui: &mut egui::Ui, writable: bool) -> bool {
        let old = self.mode;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.mode, Mode::Auto, tr("Label by type (extension)"));
            ui.selectable_value(&mut self.mode, Mode::Project, tr("Label by project"));
            ui.selectable_value(&mut self.mode, Mode::Year, tr("Label by year"));
            ui.selectable_value(&mut self.mode, Mode::Custom, tr("Custom label"));
            if LAB {
                ui.selectable_value(
                    &mut self.mode,
                    Mode::Content,
                    tr("Label by text content (experimental)"),
                );
                ui.add_enabled_ui(writable, |ui| {
                    ui.selectable_value(&mut self.mode, Mode::Move, tr("Move one file"))
                        .on_disabled_hover_text(tr(
                            "Moving requires one writable Explorer or native workspace.",
                        ));
                });
            }
        });
        if self.mode != Mode::Move {
            theme::hint(
                ui,
                tr("These labels are shared. File paths will not change."),
            );
        }
        let mut changed = old != self.mode;
        changed |= ui
            .checkbox(&mut self.recursive, tr("Include subfolders"))
            .changed();
        changed |= field(ui, tr("Name contains"), &mut self.contains);
        changed |= field(ui, tr("Extension"), &mut self.extension);
        match self.mode {
            Mode::Auto => theme::hint(
                ui,
                tr(
                    "Shared labels for documents, images, slides and data stay the same across languages.",
                ),
            ),
            Mode::Project => theme::hint(
                ui,
                tr(
                    "Use the first subfolder below this folder when subfolders are included, or a [Project] prefix on the file name.",
                ),
            ),
            Mode::Year => theme::hint(
                ui,
                tr(
                    "Use a single unambiguous year in the path below this folder or in the file name.",
                ),
            ),
            Mode::Content => (),
            Mode::Custom => {
                changed |= field(ui, tr("Shared label"), &mut self.label);
                theme::hint(
                    ui,
                    tr(
                        "Enter a label and at least one filter. Both filters must match if specified.",
                    ),
                );
            }
            Mode::Move => {
                changed |= field(ui, tr("Destination folder"), &mut self.destination);
                theme::hint(
                    ui,
                    tr(
                        "Enter an existing folder in this pool, not the root. Select exactly one file.",
                    ),
                );
            }
        }
        self.reset_consent_on_edit(changed);
        if LAB && self.mode == Mode::Content {
            theme::hint(
                ui,
                tr(
                    "This reads only small, published .txt and .md files using deterministic local rules. Reading may contact the pool, including when changes are applied.",
                ),
            );
            changed |= ui
                .add_enabled(
                    !changed,
                    egui::Checkbox::new(
                        &mut self.content_consent,
                        tr("Allow organizer to read eligible file contents for these settings"),
                    ),
                )
                .changed();
        }
        changed
    }
}

fn row_identity(ui: &mut egui::Ui, row: &Row) {
    ui.monospace(&row.path);
    ui.monospace(format!(
        "→ {}",
        row.destination
            .as_deref()
            .or(row.label.as_deref())
            .unwrap_or("—")
    ));
    ui.small(&row.revision);
}

impl Panel {
    pub(super) fn report(&mut self, ui: &mut egui::Ui, pool: &str, folder: &str) {
        let Some(receipt) = self.receipts.get(pool) else {
            return;
        };
        if receipt.folder != folder {
            theme::hint(
                ui,
                tr(
                    "An organizer result is pending for this pool. Return to the folder where you started to review it.",
                ),
            );
            return;
        }
        let dismissed = ui
            .group(|ui| {
                ui.strong(if receipt.moving {
                    tr("File move result")
                } else {
                    tr("Shared label result")
                });
                ui.monospace(format!("{} /{}", pool, receipt.folder));
                match &receipt.result {
                    Some(Ok(out)) => {
                        ui.label(trf("Verified: {rows}", &[("rows", &out.confirmed.len())]));
                        if out.moved {
                            ui.label(tr("Move accepted locally. Remote sync is not verified."));
                        }
                    }
                    Some(Err(e)) => { ui.label(message(*e)); }
                    None => { ui.label(tr("Worker disconnected. The operation may have changed files or labels.")); }
                }
                if receipt.selected.is_empty() {
                    return ui.button(tr("Dismiss")).clicked();
                }
                theme::hint(ui, tr("Compare each source path, revision and proposed target with the current state before starting again."));
                egui::ScrollArea::vertical()
                    .id_salt("organizer-receipt")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for row in &receipt.selected {
                            ui.group(|ui| {
                                let status = match receipt.row_state(row.number) {
                                    RowState::Verified => tr("Verified item"),
                                    RowState::NotAttempted => tr("Not attempted"),
                                    RowState::Unknown => tr("Outcome unknown"),
                                };
                                ui.strong(format!("#{} · {}", row.number, status));
                                row_identity(ui, row);
                            });
                        }
                    });
                ui.button(tr("Acknowledge after checking")).clicked()
            })
            .inner;
        if dismissed {
            self.receipts.remove(pool);
        }
    }

    pub(super) fn draw(&mut self, ui: &mut egui::Ui) -> Intent {
        let Some(scope) = &self.scope else {
            return Intent::Close;
        };
        section_header(
            ui,
            tr("Organize this folder…"),
            Some(tr(
                "On request only. Up to 64 suggestions. Nothing will be deleted.",
            )),
        );
        ui.monospace(format!("{} /{}", scope.pool, scope.folder));
        if ui.button(tr("Close")).clicked() {
            return Intent::Close;
        }
        let pool = scope.pool.clone();
        let folder = scope.folder.clone();
        let writable = scope.writable();
        self.report(ui, &pool, &folder);
        let Some(scope) = &self.scope else {
            return Intent::Close;
        };
        if self.receipts.contains_key(&pool) {
            return Intent::None;
        }
        let armed = self.review.as_ref().is_some_and(|r| r.armed);
        let requested = self.review.as_ref().map(|r| r.requested);
        if let Some(at) = requested {
            ui.ctx().request_repaint_after(
                std::time::Duration::from_secs(600).saturating_sub(at.elapsed()),
            );
        }
        egui::ScrollArea::vertical()
            .id_salt(("organize", requested, armed))
            .show(ui, |ui| {
                if !armed && self.rules.edit(ui, writable) {
                    self.review = None;
                    self.problem = None;
                }
                let query = self.rules.query(scope);
                if self
                    .review
                    .as_ref()
                    .is_some_and(|r| !r.valid(query.as_ref()))
                {
                    self.review = None;
                    self.problem = Some(Problem::Stale);
                    ui.ctx().request_repaint();
                }
                if !armed
                    && ui
                        .add_enabled(
                            query.is_some(),
                            egui::Button::new(if self.rules.mode == Mode::Content {
                                tr("Read eligible text and preview")
                            } else {
                                tr("Fetch published metadata and preview")
                            }),
                        )
                        .clicked()
                {
                    return Intent::Plan;
                }
                if let Some(e) = self.problem {
                    ui.label(message(e));
                }
                if let Some(r) = &mut self.review {
                    return r.draw(ui);
                }
                Intent::None
            })
            .inner
    }
}

impl Review {
    fn draw(&mut self, ui: &mut egui::Ui) -> Intent {
        let moving = self.query.move_to.is_some();
        ui.separator();
        if self.armed {
            ui.strong(if moving {
                tr("This changes the actual file path in this pool.")
            } else {
                tr("These labels are shared. File paths will not change.")
            });
        } else {
            ui.label(trf(
                "Held: {held} · Already organized: {already} · More: {more}",
                &[
                    ("held", &self.plan.held),
                    ("already", &self.plan.already),
                    ("more", &self.plan.more),
                ],
            ));
            theme::hint(
                ui,
                tr(
                    "Unknown, sensitive or ambiguous items are held. Preview expires in 10 minutes.",
                ),
            );
        }
        for row in &self.plan.rows {
            let mut checked = self.selected.contains(&row.number);
            if self.armed && !checked {
                continue;
            }
            ui.group(|ui| {
                let title = format!("#{}  {}", row.number, format_bytes(row.size));
                if self.armed {
                    ui.strong(title);
                } else if ui
                    .add_enabled(
                        !moving || checked || self.selected.is_empty(),
                        egui::Checkbox::new(&mut checked, title),
                    )
                    .changed()
                {
                    if checked {
                        self.selected.insert(row.number);
                    } else {
                        self.selected.remove(&row.number);
                    }
                }
                row_identity(ui, row);
                if row.duplicate {
                    ui.label(tr("Possible duplicate. Nothing will be deleted."));
                }
            });
        }
        ui.strong(trf(
            "Selected for approval: {n}",
            &[("n", &self.selected.len())],
        ));
        if self.armed {
            if ui.button(tr("Cancel")).clicked() {
                self.armed = false;
            } else if ui
                .button(if moving {
                    tr("Approve once and move file")
                } else {
                    tr("Approve once and add shared labels")
                })
                .clicked()
            {
                return Intent::Apply;
            }
        } else if ui
            .add_enabled(
                !self.selected.is_empty() && (!moving || self.selected.len() == 1),
                egui::Button::new(tr("Review selected changes…")),
            )
            .clicked()
        {
            self.armed = true;
            ui.ctx().request_repaint();
        }
        Intent::None
    }
}
