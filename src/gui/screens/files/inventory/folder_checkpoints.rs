//! Named exact versions, scoped to the open folder in File Explorer.
use crate::drive_history::{
    checkpoint::{self, Preview, Receipt, Snapshot},
    checkpoint_store::{self, Set, MAX_MEMBERS},
};
use crate::gui::i18n::{tr, trf};
use eframe::egui;
use std::collections::BTreeSet;
use std::sync::mpsc::{Receiver, TryRecvError};

#[derive(Debug, Default)]
pub(crate) struct FolderCheckpoints {
    pub(crate) panel: Option<Panel>,
    running: Option<(String, String, Receiver<Result<Receipt, String>>)>,
    saving: Option<(String, Receiver<Result<Set, String>>)>,
    notice: Option<String>,
    last_saved: Option<Set>,
}

#[derive(Debug)]
pub(crate) struct Panel {
    pool: String,
    folder: String,
    pending: Option<Receiver<Result<Reply, String>>>,
    sets: Vec<Set>,
    current: Option<Snapshot>,
    selected: BTreeSet<usize>,
    name: String,
    preview: Option<Preview>,
    confirming: bool,
    error: Option<String>,
}

#[derive(Debug)]
enum Reply {
    Sets(Vec<Set>),
    Snapshot(Snapshot),
    Preview(Preview),
}

fn work<T: Send + 'static>(
    ctx: &egui::Context,
    f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> std::io::Result<Receiver<Result<T, String>>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name("rpool-folder-checkpoint".into())
        .spawn(move || {
            let _ = tx.send(f().map_err(|error| format!("{error:#}")));
            ctx.request_repaint();
        })?;
    Ok(rx)
}

impl FolderCheckpoints {
    pub(crate) fn guard_mount(&mut self, stamp: Option<&crate::pool::browse_local::MountedStamp>) {
        if let Some(panel) = &mut self.panel {
            panel.collect();
            if panel.preview.as_ref().is_some_and(|preview| {
                !stamp.is_some_and(|stamp| stamp.is_session(&preview.mount_id))
            }) {
                panel.preview = None;
                panel.confirming = false;
                panel.error = Some(tr("The mount changed. Compare the checkpoint again.").into());
            }
        }
    }

    pub(crate) fn busy(&self) -> bool {
        self.running.is_some() || self.saving.is_some()
    }

    pub(crate) fn show_status(&mut self, ui: &mut egui::Ui) {
        if let Some((_, scope, _)) = &self.running {
            ui.label(format!(
                "{}: {scope}",
                tr("Verifying and switching the selected versions…")
            ));
        } else if let Some((scope, _)) = &self.saving {
            ui.label(format!("{}: {scope}", tr("Saving folder checkpoint…")));
        }
        if let Some(notice) = &self.notice {
            if ui
                .horizontal_wrapped(|ui| {
                    ui.label(notice);
                    ui.small_button("×").on_hover_text(tr("Close")).clicked()
                })
                .inner
            {
                self.notice = None;
            }
        }
    }

    pub(crate) fn close(&mut self) {
        self.panel = None;
    }

    pub(crate) fn open(&mut self, ctx: &egui::Context, pool: &str, folder: &str) {
        let mut panel = Panel {
            pool: pool.into(),
            folder: folder.into(),
            pending: None,
            sets: Vec::new(),
            current: None,
            selected: BTreeSet::new(),
            name: String::new(),
            preview: None,
            confirming: false,
            error: None,
        };
        let (pool, folder) = (panel.pool.clone(), panel.folder.clone());
        panel.start(ctx, move || {
            Ok(Reply::Sets(checkpoint_store::list(&pool, &folder)?))
        });
        self.panel = Some(panel);
    }

    /// Report a completed apply even if its panel was closed or the pool changed.
    pub(crate) fn poll(&mut self) -> Option<String> {
        if let Some((scope, receiver)) = &self.saving {
            let result = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => {
                    Some(Err(tr("The query stopped unexpectedly.").into()))
                }
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                let scope = scope.clone();
                self.saving = None;
                self.notice = Some(match result {
                    Ok(set) => {
                        let message = trf(
                            "Saved {name} for {folder} on this PC.",
                            &[("name", &set.name), ("folder", &scope)],
                        );
                        if let Some(panel) = &mut self.panel {
                            if panel.include_saved(&set) {
                                panel.current = None;
                                panel.selected.clear();
                                panel.name.clear();
                            }
                        }
                        self.last_saved = Some(set);
                        message
                    }
                    Err(error) => format!("{scope}: {error}"),
                });
            }
        }
        let (pool, scope, receipt) = self.running.as_ref()?;
        let result = match receipt.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(tr(
                "The folder switch stopped without a receipt. Check the drive before retrying.",
            )
            .into()),
            Ok(result) => result,
        };
        let (pool, scope) = (pool.clone(), scope.clone());
        self.running = None;
        let (message, refresh) = match result {
            Ok(receipt) => (
                trf(
                    "Switched {n} file(s) at {folder} on this PC. Other PCs update during sync.",
                    &[("n", &receipt.changed), ("folder", &scope)],
                ),
                Some(pool.clone()),
            ),
            Err(error) => (format!("{scope}: {error}"), None),
        };
        self.notice = Some(message);
        refresh
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, pool: &str) -> bool {
        let busy = self.busy();
        let Some(panel) = &mut self.panel else {
            return false;
        };
        if panel.pool != pool {
            self.close();
            return false;
        }
        if let Some(set) = &self.last_saved {
            panel.include_saved(set);
        }
        let scope = format!("{}:/{}", panel.pool, panel.folder);
        let (mut close, mut apply, mut create_set) = (false, None, None);
        ui.horizontal_wrapped(|ui| {
            ui.strong(tr("Named checkpoints…"));
            ui.add(egui::Label::new(&scope).wrap());
            close = ui.button(tr("Back to files")).clicked();
        });
        ui.weak(tr(
            "Checkpoints are saved on this PC and do not protect data from retention or purge.",
        ));
        if let Some(error) = &panel.error {
            ui.label(error);
        }
        let enabled = panel.pending.is_none() && !busy;
        if panel.pending.is_some() {
            ui.weak(tr("Loading folder versions…"));
        }
        egui::ScrollArea::vertical().id_salt("folder-checkpoint-view").show(ui, |ui| {
            if let Some(preview) = &panel.preview {
                let changes = preview.plan.rows.iter().filter(|r| r.from != r.to).count();
                let ready = enabled && preview.blocked.is_empty() && preview.unverified.is_none() && changes > 0;
                ui.strong(&preview.plan.set.name);
                ui.label(tr("Only the selected files change; no other files are removed."));
                if panel.confirming {
                    ui.label(tr("Switch the selected files to these exact versions? The current versions remain in history."));
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(ready, egui::Button::new(tr("Confirm version switch"))).clicked() { apply = Some(preview.clone()); }
                        if ui.button(tr("Cancel")).clicked() { panel.confirming = false; }
                    });
                } else if ui.add_enabled(ready, egui::Button::new(trf("Switch {n} file(s)…", &[("n", &changes)]))).clicked() {
                    panel.confirming = true;
                }
                for row in &preview.plan.rows {
                    if preview.blocked.iter().any(|(path, _)| *path == row.path) { continue; }
                    let status = if preview.unverified.is_some() { tr("Cannot verify") }
                        else if row.from == row.to { tr("Unchanged") } else { tr("Ready for verification") };
                    ui.label(format!("{status}: {} · {} → {}", row.path, short(&row.from), short(&row.to))).on_hover_text(format!("{} → {}", row.from, row.to));
                }
                for (path, reason) in &preview.blocked {
                    use crate::drive_history::checkpoint::Blocked;
                    let label = match reason {
                        Blocked::Open => tr("File is open"), Blocked::Missing => tr("File or exact version is missing"),
                        Blocked::Pending => tr("Publication pending"), Blocked::Conflict => tr("Version conflict"),
                    };
                    ui.label(format!("{label}: {path}"));
                }
                if let Some(error) = &preview.unverified { ui.weak(format!("{}: {error}", tr("Cannot verify"))); }
                if ui.button(tr("Back to checkpoints")).clicked() { panel.preview = None; panel.confirming = false; }
            } else if let Some(snapshot) = &panel.current {
                ui.label(tr("Choose which current file versions to save. Files with conflicts or pending changes are not listed."));
                if snapshot.truncated { ui.weak(tr("The list is limited. Open a smaller subfolder for the remaining files.")); }
                let valid = enabled && !panel.selected.is_empty() && !panel.name.trim().is_empty();
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut panel.name).hint_text(tr("Checkpoint name")).desired_width(185.0));
                    if ui.add_enabled(valid, egui::Button::new(tr("Save checkpoint"))).clicked() {
                        let members = panel.selected.iter().map(|&i| snapshot.choices[i].clone()).collect();
                        create_set = Some(Set::new(&panel.name, panel.folder.clone(), snapshot.binding.clone(), members));
                    }
                });
                if panel.pending.is_none() {
                    let h = ui.spacing().interact_size.y.max(ui.text_style_height(&egui::TextStyle::Body));
                    egui::ScrollArea::vertical().id_salt("folder-checkpoint-candidates").max_height(250.0)
                        .show_rows(ui, h, snapshot.choices.len(), |ui, range| {
                            for i in range {
                                let member = &snapshot.choices[i];
                                let mut checked = panel.selected.contains(&i);
                                let label = format!("{} · {}", member.path, short(&member.revision));
                                let selectable = enabled && (checked || panel.selected.len() < MAX_MEMBERS);
                                let changed = ui.horizontal(|ui| {
                                    let box_changed = ui.add_enabled(selectable, egui::Checkbox::without_text(&mut checked)).changed();
                                    let click = ui.add_enabled(selectable, egui::Label::new(label).truncate().sense(egui::Sense::click()))
                                        .on_hover_text(format!("{} · {}", member.path, member.revision)).clicked();
                                    if click { checked = !checked; }
                                    box_changed || click
                                }).inner;
                                if changed {
                                    if checked { panel.selected.insert(i); } else { panel.selected.remove(&i); }
                                }
                            }
                        });
                }
                if ui.button(tr("Back to checkpoints")).clicked() { panel.current = None; }
            } else {
                if ui.add_enabled(enabled, egui::Button::new(tr("Choose current file versions…"))).clicked() {
                    let (pool, folder) = (panel.pool.clone(), panel.folder.clone());
                    panel.start(ui.ctx(), move || Ok(Reply::Snapshot(checkpoint::capture(&pool, folder)?)));
                }
                if panel.sets.is_empty() { ui.weak(tr("No saved checkpoints for this folder.")); }
                for set in &panel.sets {
                    let choice = trf("{name} · {n} selected file(s)", &[("name", &set.name), ("n", &set.members.len())]);
                    if ui.add_enabled(enabled, egui::Button::new(choice)).on_hover_text(tr("Compare with current versions")).clicked() {
                        let set = set.clone();
                        panel.start(ui.ctx(), move || Ok(Reply::Preview(checkpoint::preview(set)?)));
                        break;
                    }
                }
            }
        });
        if let Some(set) = create_set {
            match work(ui.ctx(), move || {
                let set = set?;
                checkpoint_store::save(&set)?;
                Ok(set)
            }) {
                Ok(receiver) => {
                    self.saving = Some((scope.clone(), receiver));
                    panel.error = None;
                }
                Err(error) => panel.error = Some(error.to_string()),
            }
        }
        if let Some(preview) = apply {
            match work(ui.ctx(), move || checkpoint::apply(preview)) {
                Ok(receiver) => {
                    self.running = Some((pool.into(), scope, receiver));
                    panel.preview = None;
                    panel.confirming = false;
                }
                Err(error) => panel.error = Some(error.to_string()),
            }
        }
        if close {
            self.close();
        }
        true
    }
}

impl Panel {
    fn include_saved(&mut self, set: &Set) -> bool {
        if self.pool != set.binding.pool || self.folder != set.folder {
            return false;
        }
        if !self.sets.contains(set) {
            self.sets.push(set.clone());
            self.sets.sort_by(|a, b| a.name.cmp(&b.name));
        }
        true
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        f: impl FnOnce() -> anyhow::Result<Reply> + Send + 'static,
    ) {
        self.error = None;
        self.preview = None;
        self.confirming = false;
        match work(ctx, f) {
            Ok(rx) => self.pending = Some(rx),
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    fn collect(&mut self) {
        let Some(rx) = &self.pending else { return };
        let result = match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(tr("The query stopped unexpectedly.").into()),
            Ok(result) => result,
        };
        self.pending = None;
        match result {
            Ok(Reply::Sets(sets)) => {
                self.sets = sets;
                self.current = None;
                self.selected.clear();
                self.name.clear();
            }
            Ok(Reply::Snapshot(snapshot)) => {
                self.current = Some(snapshot);
                self.selected.clear();
            }
            Ok(Reply::Preview(preview)) => self.preview = Some(preview),
            Err(error) => self.error = Some(error),
        }
    }
}

fn short(id: &str) -> &str {
    id.get(..12).unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drive_history::{
        checkpoint::{Plan, Row},
        checkpoint_store::{Binding, Member},
    };

    #[test]
    fn folder_checkpoint_confirmation_fits_a_small_window() {
        let folder = "길고-깊은-폴더/".repeat(8) + "project";
        let path = format!("{folder}/{}", "document-".repeat(15) + ".txt");
        let set = Set::new(
            "버전 세트",
            folder.clone(),
            Binding {
                pool: "demo".into(),
                workspace: "device".into(),
                generation: "1".repeat(64),
            },
            vec![Member {
                path: path.clone(),
                revision: "a".repeat(64),
            }],
        )
        .unwrap();
        let mut form = FolderCheckpoints {
            panel: Some(Panel {
                pool: "demo".into(),
                folder,
                pending: None,
                sets: vec![set.clone()],
                current: None,
                selected: BTreeSet::new(),
                name: String::new(),
                preview: Some(Preview {
                    plan: Plan {
                        set,
                        rows: vec![Row {
                            path,
                            from: "b".repeat(64),
                            to: "a".repeat(64),
                            size: 4,
                        }],
                    },
                    mount_id: "mount".into(),
                    blocked: Vec::new(),
                    unverified: None,
                }),
                confirming: true,
                error: None,
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let width = 580.0;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 420.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                assert!(form.show(ui, "demo"));
                assert!(ui.min_rect().right() <= width);
            });
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!form.show(ui, "another"));
        });
        output.textures_delta.clear();
        assert!(form.panel.is_none());
        assert!(form.running.is_none());
    }
}
