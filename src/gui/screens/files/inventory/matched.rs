//! Read-only, one-shot observation. Neither the request nor the reply travels
//! through Explorer's listing, cache, selection, command or task history.
use super::drive_state::DriveForm;
use crate::drive_history::app_session;
use crate::gui::i18n::{relative_age, tr, trf};
use crate::gui::state::GuiState;
use crate::peer::{FolderRequest, FolderView};
use eframe::egui;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Weak};
use std::time::{Duration, Instant};

const LIMIT: usize = 4096;
const EDITORS: [&str; 4] = ["folder", "absent", "peer_key", "offer"];

#[derive(Default)]
pub(crate) struct Panel {
    review: Option<Review>,
    // Leaving drops the receiver and all UI data, not the in-flight guard.
    worker: Weak<()>,
}

impl std::fmt::Debug for Panel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatchedFolder").field("busy", &self.busy()).finish()
    }
}

impl Panel {
    pub(crate) fn busy(&self) -> bool {
        self.worker.strong_count() != 0
    }

    pub(crate) fn leave(&mut self) {
        if let Some(review) = self.review.take() {
            review.clear_editors();
        }
    }
}

struct Review {
    ctx: egui::Context,
    pool: String,
    rclone: String,
    remotes: Vec<String>,
    roots: BTreeMap<String, String>,
    listing: Option<Instant>,
    directory: String,
    query: String,
    selected: Option<String>,
    selection: Option<BTreeSet<String>>,
    draft: Draft,
    stage: Stage,
}

#[derive(Default)]
struct Draft {
    folder: String,
    absent: String,
    key_file: PathBuf,
    peer_key: String,
    offer: String,
    allow_metadata: bool,
}

enum Stage {
    Editing,
    Checking(mpsc::Receiver<Option<FolderView>>),
    Matched { view: FolderView, displayed: bool },
    Failed,
    Expired,
}

fn available(ui: &egui::Ui, state: &mut GuiState, running: bool) -> bool {
    let form = &mut state.inventory.drive;
    !form.pool.is_empty()
        && state.pool_names.iter().filter(|p| **p == form.pool).count() == 1
        && state.pool_definitions.contains_key(&form.pool)
        && !state.settings.rclone.trim().is_empty()
        && !running && !state.protection.busy() && !state.migration.planning()
        && state.providers.connection.is_none()
        && !form.workspace.busy() && !form.organize.active() && !form.organize.busy()
        && !form.explorer_delete.running() && !form.explorer_delete_probe_pending()
        && form.mounted_stamp().is_none()
        && form.folder_checkpoints.panel.is_none() && form.explorer.open_request.is_none()
        && !ui.memory(|m| m.top_modal_layer().is_some())
        && !super::deletion_blocked(form, false)
        && !form.history.get(&form.pool).is_some_and(|pool| pool.trash.is_loading())
        && app_session::session_id(&form.pool).is_none()
        && !state.mount.mounted_sessions().iter().any(|s| s.pool == form.pool)
        && !state.monitoring.mounts.iter().any(|m| m.entry.pool == form.pool)
}

/// Independent of any item in the local listing: the new path may not exist here.
pub(super) fn button(ui: &mut egui::Ui, state: &mut GuiState, running: bool) -> bool {
    let ready = available(ui, state, running);
    if !ui.add_enabled(ready, egui::Button::new(tr("Match a folder…")))
        .on_disabled_hover_text(tr("Choose one pool, stop its mounts and workspace, and finish other actions first."))
        .clicked()
    {
        return false;
    }
    let form = &mut state.inventory.drive;
    let Some(definition) = state.pool_definitions.get(&form.pool) else { return false };
    if !unmounted(&form.pool) {
        ui.label(tr("Choose one pool, stop its mounts and workspace, and finish other actions first."));
        return true;
    }
    form.workspace.cancel_review();
    form.explorer_delete.cancel();
    #[cfg(windows)]
    form.history.windows_drag.clear();
    form.matched.review = Some(Review {
        ctx: ui.ctx().clone(),
        pool: form.pool.clone(),
        rclone: state.settings.rclone.clone(),
        remotes: definition.remotes.clone(),
        roots: state.remote_roots.clone(),
        listing: form.listing_token(),
        directory: form.explorer.nav.current().into(),
        query: form.query.clone(),
        selected: form.explorer.selected.clone(),
        selection: form.explorer.selected_paths().cloned(),
        draft: Draft::default(),
        stage: Stage::Editing,
    });
    ui.ctx().request_repaint();
    true
}

/// An exclusive page, including while a discarded request is still unwinding.
pub(super) fn show(ui: &mut egui::Ui, state: &mut GuiState, running: bool) -> bool {
    if state.inventory.drive.matched.review.is_none() {
        if !state.inventory.drive.matched.busy() { return false; }
        ui.spinner();
        ui.label(tr("Finishing the metadata check. Its result will be discarded."));
        return true;
    }
    let ready = available(ui, state, running);
    let form = &state.inventory.drive;
    let current = ready && form.matched.review.as_ref().is_some_and(|r| {
        r.same_selection(form) && r.rclone == state.settings.rclone
            && r.roots == state.remote_roots
            && state.pool_definitions.get(&r.pool).is_some_and(|p| p.remotes == r.remotes)
    });
    let panel = &mut state.inventory.drive.matched;
    if !current {
        panel.leave();
        ui.ctx().request_repaint();
        return true;
    }
    ui.ctx().request_repaint_after(Duration::from_secs(1));
    let close = ui.horizontal_wrapped(|ui| {
        ui.heading(tr("Matched folder · read only"));
        ui.button(tr("Close")).clicked()
    }).inner;
    if close {
        panel.leave();
        ui.ctx().request_repaint();
        return true;
    }
    if let Some(review) = &mut panel.review {
        review.poll();
        let height = ui.available_height();
        egui::ScrollArea::vertical().id_salt("matched-review").show(ui, |ui| {
            ui.label(tr("This compares cloud metadata only. It does not mean this PC received or verified the files. Nothing is installed or saved."));
            ui.label(format!("{}: {}", tr("Pool"), review.pool));
            ui.label(format!("{}: {}", tr("rclone"), review.rclone));
            ui.separator();
            if matches!(review.stage, Stage::Editing) {
                if review.draft.edit(ui, &review.pool) {
                    review.start(&mut panel.worker);
                }
            } else {
                review.result(ui, height);
            }
        });
    }
    true
}

impl Review {
    fn same_selection(&self, form: &DriveForm) -> bool {
        self.pool == form.pool && self.listing == form.listing_token()
            && self.directory == form.explorer.nav.current() && self.query == form.query
            && self.selected == form.explorer.selected
            && self.selection.as_ref() == form.explorer.selected_paths()
    }

    fn clear_editors(&self) {
        for name in EDITORS {
            let id = editor_id(name);
            if let Some(mut state) = egui::TextEdit::load_state(&self.ctx, id) {
                state.clear_undoer();
                state.store(&self.ctx, id);
            }
        }
    }

    fn start(&mut self, worker: &mut Weak<()>) {
        let d = &mut self.draft;
        if !std::mem::take(&mut d.allow_metadata) || d.problem().is_some() { return; }
        let request = FolderRequest {
            key_file: std::mem::take(&mut d.key_file),
            pool: self.pool.clone(),
            folder: d.folder.clone(),
            absent: (!d.absent.is_empty()).then(|| d.absent.clone()),
            peer_key: std::mem::take(&mut d.peer_key),
            offer: std::mem::take(&mut d.offer),
            allow_metadata: true,
        };
        self.clear_editors();
        let rclone = self.rclone.clone();
        let ctx = self.ctx.clone();
        let (tx, rx) = mpsc::channel();
        let guard = Arc::new(());
        *worker = Arc::downgrade(&guard);
        let job = std::thread::Builder::new().name("rpool-matched-folder".into()).spawn(move || {
            let result = if unmounted(&request.pool) {
                crate::peer::matched_view(&rclone, &request).ok().filter(|_| unmounted(&request.pool))
            } else { None };
            let _ = tx.send(result);
            drop(guard);
            ctx.request_repaint();
        });
        self.stage = if job.is_ok() { Stage::Checking(rx) } else { Stage::Failed };
        self.ctx.request_repaint();
    }

    fn poll(&mut self) {
        if let Stage::Checking(rx) = &self.stage {
            self.stage = match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                Ok(Some(view)) => Stage::Matched { view, displayed: false },
                _ => Stage::Failed,
            };
        }
        if let Stage::Matched { view, .. } = &self.stage {
            if !fresh(view) { self.stage = Stage::Expired; }
        }
    }

    fn result(&mut self, ui: &mut egui::Ui, height: f32) {
        ui.label(format!("{}: {}", tr("Folder in the pool"), self.draft.folder));
        if !self.draft.absent.is_empty() {
            ui.label(format!("{}: {}", tr("Former path (must be absent)"), self.draft.absent));
        }
        match &mut self.stage {
            Stage::Editing => {}
            Stage::Checking(_) => {
                ui.spinner();
                ui.label(tr("Checking the signed offer against cloud metadata… Closing discards the result, not the running check."));
            }
            Stage::Failed => {
                ui.label(tr("No match to show. Check the paths, keys, offer, publication and mount status. Close to start a new review."));
            }
            Stage::Expired => { ui.label(tr("The offer expired or the clock changed. The view was discarded.")); }
            Stage::Matched { view, displayed } => {
                ui.strong(trf("Metadata matched · {files} files · {folders} folders", &[
                    ("files", &view.files), ("folders", &view.folders),
                ]));
                ui.label(trf("Observed: {age}", &[("age", &relative_age(view.checked_at))]));
                if *displayed {
                    rows(ui, view, height);
                } else if ui.button(tr("Show the entire matched folder in memory")).clicked() {
                    // Bypass the GUI mount cache at the final user decision. No
                    // partial row stream or second cloud request: expose this set only.
                    if !unmounted(&self.pool) {
                        self.stage = Stage::Failed;
                    } else if !fresh(view) {
                        self.stage = Stage::Expired;
                    } else {
                        *displayed = true;
                    }
                    ui.ctx().request_repaint();
                }
            }
        }
    }
}

// Read-only owner lookup; unlike the ordinary external mount inventory this
// does not prune registry files. Fail closed if the lookup itself fails.
fn unmounted(pool: &str) -> bool {
    app_session::owners(pool).is_ok_and(|v| v.is_empty())
}

fn fresh(view: &FolderView) -> bool {
    let now = crate::utils::now_unix();
    view.checked_at != 0 && view.checked_at <= now && now < view.expires_at
}

fn rows(ui: &mut egui::Ui, view: &FolderView, height: f32) {
    let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
    egui::ScrollArea::both().id_salt("matched-rows")
        .max_height((height * 0.65).clamp(96.0, 640.0))
        .show_rows(ui, row_height, view.rows.len(), |ui, range| {
            for (path, size) in &view.rows[range] {
                let kind = match size {
                    None => tr("Folder").to_owned(),
                    Some(bytes) => trf("{n} bytes", &[("n", bytes)]),
                };
                let line = egui::RichText::new(format!("{kind}  ·  {path}")).monospace();
                ui.add(egui::Label::new(line).extend().selectable(false));
            }
        });
}

fn editor_id(name: &str) -> egui::Id {
    egui::Id::new(("matched-editor", name))
}

fn field(ui: &mut egui::Ui, name: &str, label: &str, text: &mut String) -> bool {
    let label = ui.label(label);
    // Keep one overflow character to reject, never accept a truncated token.
    let edit = egui::TextEdit::singleline(text).id(editor_id(name))
        .desired_width(f32::INFINITY).char_limit(LIMIT + 1);
    ui.add(edit).labelled_by(label.id).changed()
}

impl Draft {
    fn edit(&mut self, ui: &mut egui::Ui, pool: &str) -> bool {
        ui.label(tr("Enter exact paths such as Photos/Trip, even if the new folder is not visible here yet."));
        let mut changed = field(ui, "folder", tr("Folder in the pool"), &mut self.folder);
        changed |= field(ui, "absent", tr("Former path (optional)"), &mut self.absent);
        ui.label(tr("Select this PC’s private device key file. Never paste or share its contents."));
        if ui.button(tr("Choose key file…")).clicked() {
            if let Some(path) = rfd::FileDialog::new().pick_file() {
                self.key_file = path;
                changed = true;
            }
        }
        if !self.key_file.as_os_str().is_empty() { ui.monospace(self.key_file.display().to_string()); }
        changed |= field(ui, "peer_key", tr("Other PC's public key"), &mut self.peer_key);
        ui.weak(tr("64 lowercase hexadecimal characters, received through a separate trusted channel"));
        changed |= field(ui, "offer", tr("Offer received from the other PC"), &mut self.offer);
        ui.weak(tr("Paste the signed offer unchanged, on one line (maximum 4096 characters)."));
        let problem = self.problem();
        if changed || problem.is_some() { self.allow_metadata = false; }
        if let Some(message) = problem { ui.label(message); }
        ui.add_enabled(problem.is_none(), egui::Checkbox::new(&mut self.allow_metadata,
            trf("Allow one online read of metadata only for pool {pool}, for this comparison. Do not download files.", &[("pool", &pool)])));
        ui.add_enabled(problem.is_none() && self.allow_metadata,
            egui::Button::new(tr("Check cloud metadata once"))).clicked()
    }

    fn problem(&self) -> Option<&'static str> {
        let logical = |p: &str| p.len() <= LIMIT && !p.ends_with('/')
            && crate::mount::namespace::valid_path(p).is_ok();
        if !logical(&self.folder) {
            return Some(tr("Enter a logical folder inside the pool; the pool root is not allowed."));
        }
        if !self.absent.is_empty() {
            let folder = self.folder.to_lowercase();
            let old = self.absent.to_lowercase();
            let within = |a: &str, b: &str| a == b || a.strip_prefix(b).is_some_and(|s| s.starts_with('/'));
            if !logical(&self.absent) || within(&old, &folder) || within(&folder, &old) {
                return Some(tr("The former folder must be absent and separate: not the same folder, its parent or its child."));
            }
        }
        if !self.key_file.is_absolute() { return Some(tr("Enter the absolute path of the key file.")); }
        if self.peer_key.len() != 64 || !self.peer_key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Some(tr("The other PC's public key must be exactly 64 lowercase hexadecimal characters."));
        }
        if self.offer.is_empty() || self.offer.len() > LIMIT || !self.offer.bytes().all(|b| b.is_ascii_graphic()) {
            return Some(tr("Paste the offer text: one line, at most 4096 characters."));
        }
        None
    }
}
