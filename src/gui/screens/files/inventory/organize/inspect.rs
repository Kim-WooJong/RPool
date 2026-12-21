//! Opt-in local text inspection. One explicit permission allows exactly one
//! request for exactly one folder and filter set. Findings are suggestions:
//! nothing is labeled, moved, saved, copied or logged from here.
use super::side::{Kind, LIFETIME};
use super::{view, Action, Panel};
use crate::collections::organize::{content, By, Problem, Query};
use crate::gui::i18n::{tr, trf};
use crate::gui::{theme, widgets::section_header};
use crate::presentation::format_bytes;
use eframe::egui;
use std::time::Instant;

struct Found {
    query: Query,
    // Private: no Debug, clipboard or persistence.
    report: content::Report,
    requested: Instant,
}

#[derive(Default)]
pub(super) struct State {
    // Consumed by one request; any edit or context change revokes it.
    consent: Option<Query>,
    found: Option<Found>,
    pub(super) problem: Option<Problem>,
}

impl State {
    pub(super) fn found(&mut self, query: Query, report: content::Report, requested: Instant) {
        self.problem = None;
        self.found = Some(Found {
            query,
            report,
            requested,
        });
    }

    fn revoke(&mut self) {
        self.consent = None;
        self.found = None;
        self.problem = None;
    }
}

fn field(ui: &mut egui::Ui, title: &str, text: &mut String) -> bool {
    ui.horizontal_wrapped(|ui| {
        ui.label(title);
        ui.push_id(("inspect", title), |ui| ui.text_edit_singleline(text).changed())
            .inner
    })
    .inner
}

impl Panel {
    /// The label rules' explicit scope and filters with type evidence only:
    /// never a custom label or move target.
    pub(super) fn inspect_query(&self) -> Option<Query> {
        let scope = self.scope.as_ref()?;
        let field = |s: &str| (!s.trim().is_empty()).then(|| s.to_owned());
        Some(Query {
            pool: scope.pool.clone(),
            folder: scope.folder.clone(),
            recursive: self.rules.recursive,
            contains: field(&self.rules.contains),
            extension: field(&self.rules.extension),
            by: By::Type,
            label: None,
            move_to: None,
        })
    }

    pub(super) fn draw_inspect(&mut self, ui: &mut egui::Ui) -> Action {
        let Some(scope) = &self.scope else {
            return Action::Close;
        };
        section_header(
            ui,
            tr("Inspect text contents"),
            Some(tr(
                "On request only. Suggestions only: nothing is labeled, moved or deleted.",
            )),
        );
        ui.monospace(format!("{} /{}", scope.pool, scope.folder));
        if ui.button(tr("Close")).clicked() {
            return Action::Close;
        }
        if let Some(at) = self.inspect.found.as_ref().map(|f| f.requested) {
            ui.ctx()
                .request_repaint_after(LIFETIME.saturating_sub(at.elapsed()));
        }
        egui::ScrollArea::vertical()
            .id_salt("organize-inspect")
            .show(ui, |ui| self.inspect_body(ui))
            .inner
    }

    fn inspect_body(&mut self, ui: &mut egui::Ui) -> Action {
        let mut changed = ui
            .checkbox(&mut self.rules.recursive, tr("Include subfolders"))
            .changed();
        changed |= field(ui, tr("Name contains"), &mut self.rules.contains);
        changed |= field(ui, tr("Extension"), &mut self.rules.extension);
        if changed {
            self.rules.reset_consent_on_edit(true);
            self.review = None;
            self.inspect.revoke();
        }
        let Some(query) = self.inspect_query() else {
            return Action::Close;
        };
        if self
            .inspect
            .found
            .as_ref()
            .is_some_and(|f| f.query != query || f.requested.elapsed() >= LIFETIME)
        {
            self.inspect.found = None;
            self.inspect.problem = Some(Problem::Stale);
            ui.ctx().request_repaint();
        }
        ui.separator();
        ui.strong(tr("This leaves metadata-only mode for one request."));
        theme::hint(
            ui,
            tr(
                "RPool downloads small, verified plain-text files that match this folder and these filters from the pool to this computer and reads their text locally to suggest a category. The text is not sent to any assistant, AI service or other destination. Each request needs a new permission.",
            ),
        );
        let mut allowed = self.inspect.consent.as_ref() == Some(&query);
        if ui
            .checkbox(
                &mut allowed,
                tr("Allow one local text read for this folder and these filters"),
            )
            .changed()
        {
            self.inspect.consent = allowed.then(|| query.clone());
        }
        let mut action = Action::None;
        if ui
            .add_enabled(
                allowed,
                egui::Button::new(tr("Read text locally and inspect")),
            )
            .clicked()
        {
            action = Action::Inspect;
        }
        if let Some(e) = self.inspect.problem {
            ui.label(view::message(e));
        }
        if let Some(found) = &self.inspect.found {
            let report = &found.report;
            ui.separator();
            ui.label(trf(
                "Suggestions: {rows} · Held: {held} · More: {more} · Read locally: {bytes}",
                &[
                    ("rows", &report.rows.len()),
                    ("held", &report.held),
                    ("more", &report.more),
                    ("bytes", &format_bytes(report.bytes)),
                ],
            ));
            theme::hint(
                ui,
                tr(
                    "Suggestions only. To add labels, use Shared labels and review a fresh preview. Results expire in 10 minutes.",
                ),
            );
            for finding in &report.rows {
                ui.group(|ui| {
                    ui.monospace(&finding.path);
                    ui.monospace(format!("→ {}", finding.category));
                    ui.small(format_bytes(finding.size));
                });
            }
        }
        action
    }

    /// Consume the one permission granted for exactly the current query.
    pub(super) fn submit_inspect(&mut self, ctx: &egui::Context) {
        let Some(query) = self.inspect_query() else {
            return;
        };
        let consent = self.inspect.consent.take();
        self.inspect.found = None;
        if consent.as_ref() != Some(&query) {
            self.inspect.problem = Some(Problem::Stale);
            return;
        }
        self.inspect.problem = None;
        if !self.start(ctx, Kind::Inspect(query), Instant::now()) {
            self.inspect.problem = Some(Problem::Unavailable);
        }
    }
}
