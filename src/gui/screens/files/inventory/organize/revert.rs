//! Undo of shared labels added by one confirmed organizer batch. The local
//! reference only resolves a proposal: the user sees exact removals, selects
//! them by hand, arms once and approves once. No automatic or repeated retry.
use super::side::{Kind, LIFETIME, MAX_ROWS};
use super::{view, Action, Panel, Tab};
use crate::collections::organize::{undo, Outcome, Problem, Row};
use crate::gui::i18n::{tr, trf};
use crate::gui::{theme, widgets::section_header};
use crate::presentation::format_bytes;
use eframe::egui;
use std::collections::BTreeSet;
use std::time::Instant;

/// Opaque; only length and printable characters are checked locally.
const MAX_REFERENCE: usize = 256;

fn reference_input(input: &str) -> Option<&str> {
    let r = input.trim();
    (!r.is_empty() && r.len() <= MAX_REFERENCE && r.chars().all(|c| c.is_ascii_graphic()))
        .then_some(r)
}

pub(super) enum Issue {
    Problem(Problem),
    /// The reference is for another folder in this pool; its names are not shown.
    Elsewhere,
}

struct Loaded {
    reference: String,
    // Private exact proposal: rows and approval id. No Debug.
    preview: undo::Preview,
    requested: Instant,
    selected: BTreeSet<usize>,
    armed: bool,
}

impl Loaded {
    fn valid(&self, input: &str) -> bool {
        reference_input(input) == Some(self.reference.as_str())
            && self.requested.elapsed() < LIFETIME
    }
}

#[derive(Default)]
pub(super) struct State {
    pub(super) input: String,
    reveal: bool,
    preview: Option<Loaded>,
    pub(super) issue: Option<Issue>,
}

impl State {
    pub(super) fn loaded(&mut self, reference: String, preview: undo::Preview, requested: Instant) {
        self.issue = None;
        // Never auto-select, not even a single row.
        self.preview = Some(Loaded {
            reference,
            preview,
            requested,
            selected: BTreeSet::new(),
            armed: false,
        });
    }

    pub(super) fn drop_preview(&mut self) {
        self.preview = None;
    }
}

pub(super) enum Ended {
    Done(Outcome),
    /// Rejected on the worker before the removal service was called.
    NotSent(Problem),
    /// The service reported an error; it may have run partly.
    Failed(Problem),
    /// The worker disconnected without a reply.
    Lost,
}

#[derive(PartialEq, Eq)]
enum RowState {
    Removed,
    NotAttempted,
    Unknown,
}

pub(super) struct Receipt {
    folder: String,
    rows: Vec<Row>,
    ended: Ended,
}

impl Receipt {
    pub(super) fn new(folder: String, rows: Vec<Row>, ended: Ended) -> Self {
        let mut receipt = Self {
            folder,
            rows,
            ended,
        };
        // A fully verified removal needs no retained identities.
        if let Ended::Done(out) = &receipt.ended {
            if out.uncertain.is_none()
                && out.remaining.is_empty()
                && receipt
                    .rows
                    .iter()
                    .all(|r| receipt.state(r.number) == RowState::Removed)
            {
                receipt.rows.clear();
            }
        }
        receipt
    }

    fn state(&self, number: usize) -> RowState {
        match &self.ended {
            Ended::Done(out) if out.uncertain == Some(number) => RowState::Unknown,
            Ended::Done(out) if out.confirmed.contains(&number) => RowState::Removed,
            Ended::Done(out) if out.remaining.contains(&number) => RowState::NotAttempted,
            Ended::NotSent(_) => RowState::NotAttempted,
            // Without a service guarantee, an error is not proof of no change.
            _ => RowState::Unknown,
        }
    }
}

fn removal(ui: &mut egui::Ui, row: &Row) {
    ui.monospace(&row.path);
    ui.monospace(format!("− {}", row.label.as_deref().unwrap_or("—")));
    ui.small(&row.revision);
}

impl Panel {
    /// Removal result for this pool. True while it awaits acknowledgement.
    pub(super) fn report_undo(&mut self, ui: &mut egui::Ui, pool: &str, folder: &str) -> bool {
        let Some(receipt) = self.undone.get(pool) else {
            return false;
        };
        if receipt.folder != folder {
            theme::hint(
                ui,
                tr(
                    "A label removal result is pending for this pool. Return to the folder where you started to review it.",
                ),
            );
            return true;
        }
        let done = ui
            .group(|ui| {
                ui.strong(tr("Label removal result"));
                ui.monospace(format!("{} /{}", pool, receipt.folder));
                match &receipt.ended {
                    Ended::Done(out) => {
                        ui.label(trf("Removed: {rows}", &[("rows", &out.confirmed.len())]));
                    }
                    Ended::NotSent(e) => {
                        ui.label(view::message(*e));
                        ui.label(tr("Nothing was sent."));
                    }
                    Ended::Failed(e) => {
                        ui.label(view::message(*e));
                        ui.label(tr("Some labels may have been removed."));
                    }
                    Ended::Lost => {
                        ui.label(tr(
                            "Worker disconnected. Some labels may have been removed.",
                        ));
                    }
                }
                if receipt.rows.is_empty() {
                    return ui.button(tr("Dismiss")).clicked();
                }
                theme::hint(
                    ui,
                    tr("Compare each path, label and revision with the current shared labels before requesting a new undo preview. Nothing is retried automatically."),
                );
                egui::ScrollArea::vertical()
                    .id_salt("organizer-undo-receipt")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for row in &receipt.rows {
                            ui.group(|ui| {
                                let status = match receipt.state(row.number) {
                                    RowState::Removed => tr("Label removed"),
                                    RowState::NotAttempted => tr("Not attempted"),
                                    RowState::Unknown => tr("Outcome unknown"),
                                };
                                ui.strong(format!("#{} · {}", row.number, status));
                                removal(ui, row);
                            });
                        }
                    });
                ui.button(tr("Acknowledge after checking")).clicked()
            })
            .inner;
        if done {
            self.undone.remove(pool);
        }
        self.undone.contains_key(pool)
    }

    /// Undo entry for the confirmed batch shown in this exact pool folder.
    /// True when the user asked to review its removals.
    pub(super) fn offer(&mut self, ui: &mut egui::Ui, pool: &str, folder: &str, ready: bool) -> bool {
        let pending = self.undone.contains_key(pool);
        let Some(receipt) = self.receipts.get_mut(pool) else {
            return false;
        };
        let Some(reference) = receipt.reference.as_deref() else {
            return false;
        };
        if receipt.folder != folder {
            return false;
        }
        ui.group(|ui| {
            ui.strong(tr("Undo this batch"));
            theme::hint(
                ui,
                tr(
                    "Only shared labels that this batch added and that are still present can be removed. You choose each one. Files and paths do not change.",
                ),
            );
            theme::hint(
                ui,
                tr(
                    "The undo reference is private and local to this computer. Copy it before acknowledging the result if you want to undo later.",
                ),
            );
            ui.horizontal_wrapped(|ui| {
                let toggle = if receipt.reveal {
                    tr("Hide undo reference")
                } else {
                    tr("Show undo reference")
                };
                if ui.button(toggle).clicked() {
                    receipt.reveal = !receipt.reveal;
                }
                if receipt.reveal && ui.button(tr("Copy undo reference")).clicked() {
                    ui.ctx().copy_text(reference.to_owned());
                }
            });
            if receipt.reveal {
                ui.monospace(reference);
            }
            ui.add_enabled(
                ready && !pending,
                egui::Button::new(tr("Review undo for this batch…")),
            )
            .clicked()
        })
        .inner
    }

    /// Prefill the undo tab with the reference of this folder's batch.
    pub(super) fn open_batch(&mut self) {
        let Some(scope) = &self.scope else {
            return;
        };
        let reference = self
            .receipts
            .get(&scope.pool)
            .filter(|r| r.folder == scope.folder)
            .and_then(|r| r.reference.clone());
        let Some(reference) = reference else {
            return;
        };
        self.switch(Tab::Undo);
        self.revert = State {
            input: reference,
            ..Default::default()
        };
    }

    pub(super) fn draw_undo(&mut self, ui: &mut egui::Ui) -> Action {
        let Some(scope) = &self.scope else {
            return Action::Close;
        };
        section_header(
            ui,
            tr("Undo shared labels"),
            Some(tr(
                "Remove labels added by one confirmed organizer batch. Files are not moved or deleted.",
            )),
        );
        ui.monospace(format!("{} /{}", scope.pool, scope.folder));
        theme::hint(ui, tr("Let all PCs sync first. A simultaneous addition of the same shared label may also be hidden by a removal. Review only the listed rows."));
        if ui.button(tr("Close")).clicked() {
            return Action::Close;
        }
        if let Some(at) = self.revert.preview.as_ref().map(|p| p.requested) {
            ui.ctx()
                .request_repaint_after(LIFETIME.saturating_sub(at.elapsed()));
        }
        let armed = self.revert.preview.as_ref().is_some_and(|p| p.armed);
        egui::ScrollArea::vertical()
            .id_salt(("organize-undo", armed))
            .show(ui, |ui| self.undo_body(ui, armed))
            .inner
    }

    fn undo_body(&mut self, ui: &mut egui::Ui, armed: bool) -> Action {
        let state = &mut self.revert;
        if !armed {
            ui.label(tr("Undo reference"));
            let edited = ui
                .add(
                    egui::TextEdit::singleline(&mut state.input)
                        .password(!state.reveal)
                        .char_limit(MAX_REFERENCE),
                )
                .changed();
            if edited {
                state.preview = None;
                state.issue = None;
            }
            ui.checkbox(&mut state.reveal, tr("Show reference"));
            theme::hint(
                ui,
                tr(
                    "Use a reference from a confirmed batch in this pool and folder. Keep it private.",
                ),
            );
        }
        if state
            .preview
            .as_ref()
            .is_some_and(|p| !p.valid(&state.input))
        {
            state.preview = None;
            state.issue = Some(Issue::Problem(Problem::Stale));
            ui.ctx().request_repaint();
        }
        if !armed
            && ui
                .add_enabled(
                    reference_input(&state.input).is_some(),
                    egui::Button::new(tr("Show proposed removals")),
                )
                .clicked()
        {
            return Action::Preview;
        }
        match &state.issue {
            Some(Issue::Problem(e)) => {
                ui.label(view::message(*e));
            }
            Some(Issue::Elsewhere) => {
                ui.label(tr(
                    "This reference belongs to another folder. Open that folder in Explorer first.",
                ));
            }
            None => (),
        }
        let Some(loaded) = &mut state.preview else {
            return Action::None;
        };
        ui.separator();
        let total = loaded.preview.rows.len();
        if total == 0 {
            ui.label(tr(
                "No label from this batch is still present. There is nothing to undo.",
            ));
            return Action::None;
        }
        if loaded.armed {
            ui.strong(tr("These shared labels will be removed for everyone using this pool."));
        } else {
            ui.strong(trf("Proposed removals: {n}", &[("n", &total)]));
            theme::hint(
                ui,
                tr(
                    "Only labels that this batch added and that are still present are listed. Other labels stay. Nothing is selected automatically. Preview expires in 10 minutes.",
                ),
            );
        }
        for row in &loaded.preview.rows {
            let mut checked = loaded.selected.contains(&row.number);
            if loaded.armed && !checked {
                continue;
            }
            ui.group(|ui| {
                let title = format!("#{}  {}", row.number, format_bytes(row.size));
                if loaded.armed {
                    ui.strong(title);
                } else if ui.checkbox(&mut checked, title).changed() {
                    if checked {
                        loaded.selected.insert(row.number);
                    } else {
                        loaded.selected.remove(&row.number);
                    }
                }
                removal(ui, row);
            });
        }
        let selected = loaded.selected.len();
        ui.strong(trf("Selected for removal: {n}", &[("n", &selected)]));
        if selected == total {
            theme::hint(
                ui,
                &trf(
                    "All {n} displayed label changes are selected. Unavailable or changed entries are not included.",
                    &[("n", &total)],
                ),
            );
        } else if selected > 0 {
            theme::hint(ui, tr("Unselected labels stay."));
        }
        if loaded.armed {
            if ui.button(tr("Cancel")).clicked() {
                loaded.armed = false;
            } else if theme::danger_button(ui, true, tr("Approve once and remove selected labels"))
                .clicked()
            {
                return Action::Revert;
            }
        } else if ui
            .add_enabled(
                selected > 0 && selected <= MAX_ROWS,
                egui::Button::new(tr("Review selected removals…")),
            )
            .clicked()
        {
            loaded.armed = true;
            ui.ctx().request_repaint();
        }
        Action::None
    }

    pub(super) fn submit_preview(&mut self, ctx: &egui::Context) {
        let Some(reference) = reference_input(&self.revert.input).map(str::to_owned) else {
            return;
        };
        let Some(pool) = self.scope.as_ref().map(|s| s.pool.clone()) else {
            return;
        };
        self.revert.drop_preview();
        self.revert.issue = None;
        if self.pending_undo(&pool) {
            return;
        }
        if !self.start(ctx, Kind::Preview(reference), Instant::now()) {
            self.revert.issue = Some(Issue::Problem(Problem::Unavailable));
        }
    }

    /// One armed, unexpired, hand-picked subset consumes one approval.
    pub(super) fn submit_revert(&mut self, ctx: &egui::Context) {
        let Some(pool) = self.scope.as_ref().map(|s| s.pool.clone()) else {
            return;
        };
        if self.busy() || self.pending_undo(&pool) {
            return;
        }
        // Taken: the same preview can never be submitted twice.
        let Some(loaded) = self.revert.preview.take() else {
            return;
        };
        if !loaded.armed
            || !loaded.valid(&self.revert.input)
            || loaded.selected.is_empty()
            || loaded.selected.len() > MAX_ROWS
            || !loaded
                .selected
                .iter()
                .all(|n| loaded.preview.rows.iter().any(|row| row.number == *n))
        {
            self.revert.issue = Some(Issue::Problem(Problem::Stale));
            return;
        }
        let rows = loaded
            .preview
            .rows
            .into_iter()
            .filter(|row| loaded.selected.contains(&row.number))
            .collect();
        let kind = Kind::Revert {
            reference: loaded.reference,
            confirm: loaded.preview.id,
            rows,
        };
        if !self.start(ctx, kind, loaded.requested) {
            // Not spawned, so nothing was sent; a new preview is required.
            self.revert.issue = Some(Issue::Problem(Problem::Unavailable));
        }
    }

    fn pending_undo(&self, pool: &str) -> bool {
        self.undone.contains_key(pool)
    }
}
