//! Shared collections of the selected pool in File Explorer: a typed label
//! registered for one exact published file revision. The panel only adds,
//! lists and removes registrations (and repairs incomplete ones on request).
//! It never opens host files and never changes ordinary drive paths.
//!
//! Service calls run on one background thread at a time. Every result is
//! bound to the pool it was started for and is dropped when another pool is
//! shown. A change whose outcome is not confirmed hides the registrations and
//! is never retried automatically: the user reloads first.

use crate::collections::{self, Member, Preview, View};
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::presentation::format_bytes;
use eframe::egui;
use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, TryRecvError};

/// Longest accepted collection label, in characters.
const MAX_LABEL: usize = 80;
/// A cross-locale collection name, not a file pin or a new storage format.
const FAVORITE: &str = "★";

/// The explorer's single selection, as the latest listing of the pool shows it.
pub(crate) enum Selection {
    /// Nothing, several entries, or a folder.
    None,
    /// A file without one current published revision (local change,
    /// conflict, or the listing is not current).
    Unpublished(String),
    /// A file showing exactly this published revision.
    Ready { path: String, revision: String },
}

/// What the explorer should do for the panel.
pub(crate) enum Intent {
    /// Select the file at `path`, only if the listing still shows `revision`.
    Reveal { path: String, revision: String },
}

enum Kind {
    Load,
    Add,
    Remove,
    Repair,
    Preview { member: Member, path: String },
}

impl Kind {
    /// Changes registrations: never dropped, never retried automatically.
    fn writes(&self) -> bool {
        matches!(self, Kind::Add | Kind::Remove | Kind::Repair)
    }
}

enum Reply {
    View(View),
    Preview(Preview),
}

struct Job {
    pool: String,
    kind: Kind,
    rx: Receiver<Result<Reply, String>>,
}

struct Notice {
    pool: String,
    text: String,
}

/// One user request per frame, applied after drawing.
enum Act {
    Close,
    Reload,
    Repair,
    Add {
        label: String,
        path: String,
        revision: String,
    },
    AskRemove(Member),
    ConfirmRemove,
    CancelRemove,
    Preview {
        member: Member,
        path: String,
    },
    ClosePreview,
    Reveal {
        path: String,
        revision: String,
    },
    Dismiss,
}

#[derive(Default)]
pub(crate) struct SharedCollections {
    /// Pool the panel is open for.
    open: Option<String>,
    /// Registrations of `open`, only while they are known to be current.
    view: Option<View>,
    /// The single running service call.
    job: Option<Job>,
    /// Load as soon as the running call ends.
    wants_load: bool,
    /// Typed collection label for Add.
    label: String,
    filter: String,
    favorites_only: bool,
    /// Registration awaiting an explicit removal confirmation.
    removing: Option<Member>,
    /// Verified preview of one registered revision.
    preview: Option<(Member, Preview)>,
    /// Last outcome or error, shown only for its pool.
    notice: Option<Notice>,
}

impl std::fmt::Debug for SharedCollections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedCollections")
            .field("open", &self.open)
            .field("loaded", &self.view.is_some())
            .field("running", &self.job.is_some())
            .finish_non_exhaustive()
    }
}

/// Runs `work` off the UI thread; errors become display text.
fn spawn<E: std::fmt::Display>(
    ctx: &egui::Context,
    work: impl FnOnce() -> Result<Reply, E> + Send + 'static,
) -> std::io::Result<Receiver<Result<Reply, String>>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name("rpool-shared-collections".into())
        .spawn(move || {
            let _ = tx.send(work().map_err(|error| format!("{error:#}")));
            ctx.request_repaint();
        })?;
    Ok(rx)
}

/// A drive path as the explorer keys it (no leading `/`).
fn clean(path: &str) -> &str {
    path.trim_start_matches('/')
}

/// The typed label, trimmed, when it is acceptable.
fn valid_label(input: &str) -> Option<&str> {
    let label = input.trim();
    (!label.is_empty()
        && label.len() <= MAX_LABEL
        && !label
            .chars()
            .any(|c| c.is_control() || c == '/' || c == char::from(92)))
    .then_some(label)
}

fn same(a: &Member, b: &Member) -> bool {
    a.collection == b.collection && a.revision == b.revision
}

fn short(revision: &str) -> String {
    revision.chars().take(12).collect()
}

impl SharedCollections {
    pub(crate) fn is_open(&self, pool: &str) -> bool {
        self.open.as_deref() == Some(pool)
    }

    /// Opens the panel for `pool` and loads its registrations.
    pub(crate) fn open(&mut self, ctx: &egui::Context, pool: &str, rclone: &str) {
        if pool.is_empty() {
            return;
        }
        self.close();
        self.notice = None;
        self.open = Some(pool.to_owned());
        self.wants_load = true;
        self.start_load(ctx, rclone);
    }

    /// Hides the panel and forgets what it showed. A running change keeps
    /// running and still reports its outcome; a running read is dropped.
    pub(crate) fn close(&mut self) {
        self.open = None;
        self.view = None;
        self.wants_load = false;
        self.label.clear();
        self.filter.clear();
        self.favorites_only = false;
        self.removing = None;
        self.preview = None;
        if self.job.as_ref().is_some_and(|job| !job.kind.writes()) {
            self.job = None;
        }
    }

    /// Collect a running mutation without starting a deferred load on an ambiguous mount.
    pub(crate) fn suspend(&mut self) {
        self.close();
        let _ = self.poll();
    }

    /// Paths whose current published revision the panel compares against.
    pub(crate) fn watched_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self
            .view
            .iter()
            .flat_map(|view| view.entries.iter())
            .filter_map(|entry| entry.path.as_deref())
            .chain(
                self.preview
                    .iter()
                    .map(|(_, preview)| preview.path.as_str()),
            )
            .map(|path| clean(path).to_owned())
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }

    /// A message for `pool` (outcomes, errors, a refused reveal).
    pub(crate) fn report(&mut self, pool: &str, text: impl Into<String>) {
        self.notice = Some(Notice {
            pool: pool.to_owned(),
            text: text.into(),
        });
    }

    fn start_load(&mut self, ctx: &egui::Context, rclone: &str) {
        let Some(pool) = self.open.clone() else {
            return;
        };
        // Old registrations are never shown while they are being re-read.
        self.view = None;
        self.preview = None;
        self.removing = None;
        if self.job.is_some() {
            self.wants_load = true;
            return;
        }
        self.wants_load = false;
        let (rclone, target) = (rclone.to_owned(), pool.clone());
        self.launch(ctx, pool, Kind::Load, move || {
            collections::load(&rclone, &target).map(Reply::View)
        });
    }

    fn launch<E: std::fmt::Display>(
        &mut self,
        ctx: &egui::Context,
        pool: String,
        kind: Kind,
        work: impl FnOnce() -> Result<Reply, E> + Send + 'static,
    ) {
        match spawn(ctx, work) {
            Ok(rx) => self.job = Some(Job { pool, kind, rx }),
            // Nothing started, so nothing is uncertain.
            Err(error) => self.report(
                &pool,
                trf(
                    "Could not start the shared collection task: {error}",
                    &[("error", &error)],
                ),
            ),
        }
    }

    /// Collects a finished call. Returns whether a deferred load is due.
    fn poll(&mut self) -> bool {
        let Some(job) = &self.job else {
            return false;
        };
        let result = match job.rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => {
                Err(tr("The shared collection task stopped unexpectedly.").to_owned())
            }
        };
        let job = self.job.take().expect("polled job");
        self.finish(job.pool, job.kind, result);
        self.wants_load && self.open.is_some()
    }

    fn finish(&mut self, pool: String, kind: Kind, result: Result<Reply, String>) {
        let here = self.open.as_deref() == Some(pool.as_str());
        let writes = kind.writes();
        match (kind, result) {
            (Kind::Load, Ok(Reply::View(view))) => {
                if here {
                    self.view = Some(view);
                }
            }
            (Kind::Load, Err(error)) => {
                if here {
                    self.view = None;
                    self.report(
                        &pool,
                        trf(
                            "Could not load shared collections: {error}",
                            &[("error", &error)],
                        ),
                    );
                }
            }
            (Kind::Preview { member, path }, Ok(Reply::Preview(preview))) => {
                let listed = self.view.as_ref().is_some_and(|view| {
                    view.entries.iter().any(|entry| {
                        same(&entry.member, &member)
                            && entry.path.as_deref().map(clean) == Some(clean(&path))
                    })
                });
                if here && listed && clean(&preview.path) == clean(&path) {
                    self.preview = Some((member, preview));
                } else if here {
                    self.report(
                        &pool,
                        tr("The preview no longer matches the registration; it was not shown."),
                    );
                }
            }
            (Kind::Preview { .. }, Err(error)) => {
                if here {
                    self.report(
                        &pool,
                        trf("Could not preview the file: {error}", &[("error", &error)]),
                    );
                }
            }
            (kind, Ok(Reply::View(view))) if kind.writes() => {
                if here {
                    if matches!(kind, Kind::Add) {
                        self.label.clear();
                    }
                    self.view = Some(view);
                    self.removing = None;
                }
                let text = match kind {
                    Kind::Add => tr("Registration added."),
                    Kind::Remove => tr("Registration removed. The file itself was not changed."),
                    _ => tr("Shared collections repaired."),
                };
                self.report(&pool, text);
            }
            (_, result) => {
                // A change without a confirmed outcome, or an unexpected reply.
                let error = match result {
                    Err(error) => error,
                    Ok(_) => tr("Unexpected reply.").to_owned(),
                };
                if here {
                    self.view = None;
                    self.preview = None;
                    self.removing = None;
                }
                self.report(
                    &pool,
                    if writes {
                        trf(
                            "The change was not confirmed: {error}. Reload to see the current state before trying again.",
                            &[("error", &error)],
                        )
                    } else {
                        error
                    },
                );
            }
        }
    }

    /// Draws the notice and, when open for `pool`, the panel. `current` maps
    /// watched paths to the published revision the latest listing of `pool`
    /// shows; `selection` is the explorer's single selection.
    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        pool: &str,
        rclone: &str,
        selection: &Selection,
        current: &BTreeMap<String, String>,
        reveal_allowed: bool,
    ) -> Option<Intent> {
        if self.open.as_deref().is_some_and(|open| open != pool) {
            self.close();
        }
        if self.poll() {
            self.start_load(ui.ctx(), rclone);
        }
        if self.preview.as_ref().is_some_and(|(member, preview)| {
            current.get(clean(&preview.path)) != Some(&member.revision)
        }) {
            self.preview = None;
            self.report(
                pool,
                tr("The file changed or its listing is not current; the preview was closed."),
            );
        }
        let mut act = None;
        if let Some(notice) = self.notice.as_ref().filter(|notice| notice.pool == pool) {
            ui.horizontal_wrapped(|ui| {
                ui.label(notice.text.as_str());
                if ui.small_button("×").on_hover_text(tr("Close")).clicked() {
                    act = Some(Act::Dismiss);
                }
            });
        }
        if self.is_open(pool) {
            // The label is edited in place; the rest of the panel is read-only.
            let mut label = std::mem::take(&mut self.label);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                self.panel(
                    ui,
                    pool,
                    selection,
                    current,
                    reveal_allowed,
                    &mut label,
                    &mut act,
                );
            });
            self.label = label;
            ui.add_space(theme::SUBSECTION_GAP);
        }
        self.apply(ui.ctx(), pool, rclone, act)
    }

    #[allow(clippy::too_many_arguments)]
    fn panel(
        &mut self,
        ui: &mut egui::Ui,
        pool: &str,
        selection: &Selection,
        current: &BTreeMap<String, String>,
        reveal_allowed: bool,
        label: &mut String,
        act: &mut Option<Act>,
    ) {
        let idle = self.job.is_none();
        ui.horizontal(|ui| {
            ui.strong(trf("Shared collections of {pool}", &[("pool", &pool)]));
            if ui
                .add_enabled(idle, egui::Button::new(tr("Refresh")))
                .clicked()
            {
                *act = Some(Act::Reload);
            }
            if ui.button(tr("Close")).clicked() {
                *act = Some(Act::Close);
            }
        });
        ui.weak(tr(
            "Registrations name exact published revisions. Adding or removing one never changes the file.",
        ));
        if let Some(job) = &self.job {
            if job.pool != pool {
                ui.label(trf(
                    "A shared collection change for {pool} is still running.",
                    &[("pool", &job.pool)],
                ));
            } else {
                ui.label(match job.kind {
                    Kind::Load => tr("Loading shared collections…"),
                    Kind::Preview { .. } => tr("Loading preview…"),
                    _ => tr("Saving the change…"),
                });
            }
        }
        let Some(view) = &self.view else {
            if idle {
                theme::hint(ui, tr("Not loaded. Refresh to show the registrations."));
            }
            return;
        };
        let absent = view.entries.iter().filter(|e| e.path.is_none()).count();
        let blocked = view.pending > 0;
        let writable = idle && !blocked;
        if blocked || absent > 0 {
            let color = theme::warning_colors(ui.visuals().dark_mode).1;
            if view.pending > 0 {
                ui.colored_label(
                    color,
                    trf(
                        "{n} registration changes are incomplete.",
                        &[("n", &view.pending)],
                    ),
                );
            }
            if absent > 0 {
                ui.colored_label(
                    color,
                    trf(
                        "{n} registered revisions were not found.",
                        &[("n", &absent)],
                    ),
                );
            }
        }
        if blocked {
            ui.horizontal_wrapped(|ui| {
                ui.label(tr("Adding and removing are disabled until you repair."));
                if ui
                    .add_enabled(idle, egui::Button::new(tr("Repair")))
                    .clicked()
                {
                    *act = Some(Act::Repair);
                }
            });
        }

        ui.add_space(theme::SUBSECTION_GAP);
        add_row(ui, selection, writable, label, act);
        ui.add_space(theme::SUBSECTION_GAP);

        if view.entries.is_empty() {
            if !blocked {
                theme::hint(ui, tr("No registrations yet."));
            }
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.favorites_only, tr("Favorites only"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter)
                        .hint_text(tr("Filter collection labels or paths"))
                        .char_limit(250)
                        .desired_width(220.0),
                );
            });
            let term = self.filter.trim().to_lowercase();
            let mut order: Vec<usize> = (0..view.entries.len())
                .filter(|&i| {
                    let e = &view.entries[i];
                    visible_label(
                        &e.member.collection,
                        e.path.as_deref(),
                        &term,
                        self.favorites_only,
                    )
                })
                .collect();
            if order.is_empty() {
                theme::hint(ui, tr("No matching registrations."));
            }
            order.sort_by(|&a, &b| {
                let (a, b) = (&view.entries[a], &view.entries[b]);
                (&a.member.collection, &a.path, &a.member.revision).cmp(&(
                    &b.member.collection,
                    &b.path,
                    &b.member.revision,
                ))
            });
            egui::ScrollArea::vertical()
                .id_salt("shared-collections-rows")
                .max_height(220.0)
                .show(ui, |ui| {
                    egui::Grid::new("shared-collections-grid")
                        .striped(true)
                        .num_columns(4)
                        .show(ui, |ui| {
                            for index in order {
                                let entry = &view.entries[index];
                                let row = Row {
                                    idle,
                                    writable,
                                    reveal_allowed,
                                    removing: self.removing.as_ref(),
                                };
                                row.show(ui, entry, current, act);
                                ui.end_row();
                            }
                        });
                });
        }
        if let Some((_, preview)) = &self.preview {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.strong(format!("/{}", clean(&preview.path)));
                ui.weak(format_bytes(preview.size));
                if ui.small_button(tr("Close preview")).clicked() {
                    *act = Some(Act::ClosePreview);
                }
            });
            match &preview.text {
                Some(text) => {
                    egui::ScrollArea::vertical()
                        .id_salt("shared-collections-preview")
                        .max_height(240.0)
                        .show(ui, |ui| {
                            let mut shown = text.as_str();
                            ui.add(
                                egui::TextEdit::multiline(&mut shown)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                }
                None => theme::hint(
                    ui,
                    tr("No text preview for this file. Use Reveal to find it in the explorer."),
                ),
            }
        }
    }

    fn apply(
        &mut self,
        ctx: &egui::Context,
        pool: &str,
        rclone: &str,
        act: Option<Act>,
    ) -> Option<Intent> {
        let act = act?;
        let idle = self.job.is_none();
        let writable =
            idle && self.is_open(pool) && self.view.as_ref().is_some_and(|v| v.pending == 0);
        let scope = self
            .view
            .as_ref()
            .map(|view| view.scope.clone())
            .unwrap_or_default();
        let (rclone, target) = (rclone.to_owned(), pool.to_owned());
        match act {
            Act::Dismiss => self.notice = None,
            Act::Close => self.close(),
            Act::Reload if idle => {
                self.notice = None;
                self.start_load(ctx, &rclone);
            }
            Act::Repair
                if idle
                    && self.is_open(pool)
                    && self.view.as_ref().is_some_and(|v| v.pending > 0) =>
            {
                self.removing = None;
                self.launch(ctx, target.clone(), Kind::Repair, move || {
                    collections::repair(&rclone, &target, &scope).map(Reply::View)
                });
            }
            Act::Add {
                label,
                path,
                revision,
            } if writable => {
                self.launch(ctx, target.clone(), Kind::Add, move || {
                    collections::add(&rclone, &target, &scope, &label, &path, &revision)
                        .map(Reply::View)
                });
            }
            Act::AskRemove(member) if writable => self.removing = Some(member),
            Act::CancelRemove => self.removing = None,
            Act::ConfirmRemove if writable => {
                if let Some(member) = self.removing.take() {
                    self.launch(ctx, target.clone(), Kind::Remove, move || {
                        collections::remove(&rclone, &target, &scope, member).map(Reply::View)
                    });
                }
            }
            Act::Preview { member, path } if idle && self.is_open(pool) && self.view.is_some() => {
                self.preview = None;
                let kind = Kind::Preview {
                    member: member.clone(),
                    path,
                };
                self.launch(ctx, target.clone(), kind, move || {
                    collections::preview(&rclone, &target, &scope, member).map(Reply::Preview)
                });
            }
            Act::ClosePreview => self.preview = None,
            Act::Reveal { path, revision } => return Some(Intent::Reveal { path, revision }),
            // A stale request (a call started meanwhile) is ignored, never queued.
            _ => {}
        }
        None
    }
}

fn visible_label(label: &str, path: Option<&str>, term: &str, favorites_only: bool) -> bool {
    (!favorites_only || label == FAVORITE)
        && (term.is_empty()
            || label.to_lowercase().contains(term)
            || path.is_some_and(|p| p.to_lowercase().contains(term)))
}

/// The selected file and the typed label; Add is explicit.
fn add_row(
    ui: &mut egui::Ui,
    selection: &Selection,
    writable: bool,
    label: &mut String,
    act: &mut Option<Act>,
) {
    let target = match selection {
        Selection::Ready { path, revision } => {
            ui.label(trf(
                "Selected: /{path} (revision {revision})",
                &[("path", path), ("revision", &short(revision))],
            ));
            Some((path, revision))
        }
        Selection::Unpublished(path) => {
            ui.label(trf(
                "/{path} has no current published revision (local change, conflict, or listing not current).",
                &[("path", path)],
            ));
            None
        }
        Selection::None => {
            theme::hint(ui, tr("Select one file in the explorer to add it."));
            None
        }
    };
    ui.horizontal_wrapped(|ui| {
        ui.add_enabled(
            writable,
            egui::TextEdit::singleline(label)
                .hint_text(tr("Collection label"))
                .char_limit(MAX_LABEL),
        );
        let text = valid_label(label);
        let clicked = ui
            .add_enabled(
                writable && target.is_some() && text.is_some(),
                egui::Button::new(tr("Add")),
            )
            .on_disabled_hover_text(tr(
                "Type a label and select one published file without conflicts or local changes.",
            ))
            .clicked();
        if let (true, Some((path, revision)), Some(text)) = (clicked, target, text) {
            *act = Some(Act::Add {
                label: text.to_owned(),
                path: path.clone(),
                revision: revision.clone(),
            });
        }
        if ui
            .add_enabled(
                writable && target.is_some(),
                egui::Button::new(tr("Favorite this revision")),
            )
            .clicked()
        {
            if let Some((path, revision)) = target {
                *act = Some(Act::Add {
                    label: FAVORITE.into(),
                    path: path.clone(),
                    revision: revision.clone(),
                });
            }
        }
    });
}

/// Per-row switches of the registrations grid.
struct Row<'a> {
    idle: bool,
    writable: bool,
    reveal_allowed: bool,
    removing: Option<&'a Member>,
}

impl Row<'_> {
    fn show(
        &self,
        ui: &mut egui::Ui,
        entry: &collections::Entry,
        current: &BTreeMap<String, String>,
        act: &mut Option<Act>,
    ) {
        let member = &entry.member;
        ui.label(member.collection.as_str());
        let shown = match &entry.path {
            Some(path) => {
                ui.label(format!("/{}", clean(path)));
                // Only while the latest listing shows exactly this revision.
                (current.get(clean(path)) == Some(&member.revision)).then(|| clean(path).to_owned())
            }
            None => {
                ui.colored_label(
                    theme::warning_colors(ui.visuals().dark_mode).1,
                    tr("Target not found"),
                );
                None
            }
        };
        ui.monospace(short(&member.revision))
            .on_hover_text(member.revision.as_str());
        ui.horizontal(|ui| {
            if self.removing.is_some_and(|m| same(m, member)) {
                ui.label(tr("Remove this registration only?"));
                if ui
                    .add_enabled(self.writable, egui::Button::new(tr("Remove")))
                    .clicked()
                {
                    *act = Some(Act::ConfirmRemove);
                }
                if ui.button(tr("Cancel")).clicked() {
                    *act = Some(Act::CancelRemove);
                }
                return;
            }
            let unmatched = tr("The listing must show this exact revision.");
            if ui
                .add_enabled(
                    self.idle && shown.is_some(),
                    egui::Button::new(tr("Preview")),
                )
                .on_disabled_hover_text(unmatched)
                .clicked()
            {
                if let Some(path) = &shown {
                    *act = Some(Act::Preview {
                        member: member.clone(),
                        path: path.clone(),
                    });
                }
            }
            if ui
                .add_enabled(
                    self.reveal_allowed && shown.is_some(),
                    egui::Button::new(tr("Reveal")),
                )
                .on_disabled_hover_text(unmatched)
                .clicked()
            {
                if let Some(path) = &shown {
                    *act = Some(Act::Reveal {
                        path: path.clone(),
                        revision: member.revision.clone(),
                    });
                }
            }
            if ui
                .add_enabled(self.writable, egui::Button::new(tr("Remove…")))
                .clicked()
            {
                *act = Some(Act::AskRemove(member.clone()));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(pending: usize) -> View {
        View {
            scope: "fixture-scope".into(),
            entries: Vec::new(),
            pending,
        }
    }

    #[test]
    fn favorite_label_and_path_filter_handle_unresolved_entries() {
        assert_eq!(valid_label(FAVORITE), Some(FAVORITE));
        assert!(visible_label(FAVORITE, Some("Books/ABI.txt"), "abi", true));
        assert!(!visible_label("★old", Some("Books/ABI.txt"), "abi", true));
        assert!(visible_label("Travel", None, "trav", false));
        assert!(!visible_label(FAVORITE, None, "books", true));
    }

    #[test]
    fn ambiguity_consumes_a_completed_mutation_without_reopening() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut panel = SharedCollections {
            open: Some("a".into()),
            view: Some(view(0)),
            job: Some(Job {
                pool: "a".into(),
                kind: Kind::Add,
                rx,
            }),
            wants_load: true,
            favorites_only: true,
            filter: "stale".into(),
            ..Default::default()
        };
        tx.send(Ok(Reply::View(view(0)))).unwrap();
        panel.suspend();
        assert!(panel.notice.is_some() && panel.job.is_none() && panel.view.is_none());
        assert!(
            panel.open.is_none()
                && !panel.wants_load
                && panel.filter.is_empty()
                && !panel.favorites_only
        );
    }

    #[test]
    fn labels_are_trimmed_bounded_and_printable() {
        assert_eq!(valid_label("  Trip 2026 "), Some("Trip 2026"));
        assert_eq!(valid_label("여행"), Some("여행"));
        assert_eq!(valid_label("   "), None);
        assert_eq!(valid_label("a\nb"), None);
        assert!(valid_label(&"x".repeat(MAX_LABEL)).is_some());
        assert!(valid_label(&"x".repeat(MAX_LABEL + 1)).is_none());
    }

    #[test]
    fn results_of_another_pool_are_never_shown() {
        let mut panel = SharedCollections {
            open: Some("b".into()),
            ..Default::default()
        };
        panel.finish("a".into(), Kind::Load, Ok(Reply::View(view(0))));
        assert!(panel.view.is_none());
        panel.finish("b".into(), Kind::Load, Ok(Reply::View(view(0))));
        assert!(panel.view.is_some());
    }

    #[test]
    fn an_unconfirmed_change_hides_the_view_and_is_not_retried() {
        let mut panel = SharedCollections {
            open: Some("a".into()),
            view: Some(view(0)),
            ..Default::default()
        };
        panel.finish("a".into(), Kind::Add, Err("timeout".into()));
        assert!(panel.view.is_none());
        assert!(panel.job.is_none());
        assert!(!panel.wants_load);
        assert!(panel
            .notice
            .as_ref()
            .is_some_and(|n| n.text.contains("timeout")));
    }

    #[test]
    fn closing_drops_reads_but_keeps_a_running_change() {
        let (_tx, rx) = std::sync::mpsc::channel();
        let mut panel = SharedCollections {
            open: Some("a".into()),
            job: Some(Job {
                pool: "a".into(),
                kind: Kind::Load,
                rx,
            }),
            ..Default::default()
        };
        panel.close();
        assert!(panel.job.is_none());
        let (tx, rx) = std::sync::mpsc::channel();
        panel.open = Some("a".into());
        panel.job = Some(Job {
            pool: "a".into(),
            kind: Kind::Repair,
            rx,
        });
        panel.close();
        assert!(panel.job.is_some());
        tx.send(Ok(Reply::View(view(0)))).unwrap();
        assert!(!panel.poll());
        assert!(panel.view.is_none(), "a closed panel shows nothing");
        assert!(panel.notice.as_ref().is_some_and(|n| n.pool == "a"));
    }

    #[test]
    fn a_lost_change_is_reported_as_unconfirmed() {
        let (tx, rx) = std::sync::mpsc::channel::<Result<Reply, String>>();
        drop(tx);
        let mut panel = SharedCollections {
            open: Some("a".into()),
            view: Some(view(0)),
            job: Some(Job {
                pool: "a".into(),
                kind: Kind::Remove,
                rx,
            }),
            ..Default::default()
        };
        assert!(!panel.poll());
        assert!(panel.view.is_none());
        assert!(panel.job.is_none());
        assert!(!panel.wants_load);
    }
}
