use super::super::explorer::BatchSource;
use crate::drive_history::export::{save_batch, BatchOutcome};
use crate::gui::i18n::{tr, trf};
use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

#[derive(Debug, Default)]
pub(crate) struct Batch {
    pool: String,
    pending: Option<mpsc::Receiver<Event>>,
    stop: Option<Arc<AtomicBool>>,
    left: std::collections::BTreeSet<String>,
    rows: Vec<(String, String)>,
    counts: [usize; 4],
}
#[derive(Debug, Clone, Copy)]
enum Kind {
    Saved,
    Skipped,
    Failed,
    Cancelled,
}
#[derive(Debug)]
enum Event {
    Row(String, String, Kind),
    End(Option<String>),
}

impl Batch {
    pub(crate) fn start(&mut self, rclone: &str, pool: &str, items: Vec<(String, BatchSource)>) {
        if self.pending.is_some() {
            return;
        }
        let (mut files, mut rows) = (Vec::new(), Vec::new());
        for (path, revision) in items {
            let label = match revision {
                BatchSource::Exact(id) => {
                    files.push((path, id));
                    continue;
                }
                BatchSource::Folder => tr("Skipped: folders are not saved as files"),
                BatchSource::Conflict => tr("Version conflict"),
                BatchSource::Pending => tr("Publication pending"),
                BatchSource::Unknown => tr("Skipped: file has no unambiguous published version"),
            };
            rows.push((path, label.to_owned()));
        }
        let counts = [0, rows.len(), 0, 0];
        if files.is_empty() {
            *self = Self {
                pool: pool.into(),
                rows,
                counts,
                ..Default::default()
            };
            return;
        }
        let Some(folder) = rfd::FileDialog::new()
            .set_title(tr("Choose a folder for the selected copies"))
            .pick_folder()
        else {
            return;
        };
        let left = files.iter().map(|(path, _)| path.clone()).collect();
        let (rclone, origin) = (rclone.to_owned(), pool.to_owned());
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (tx, rx) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("rpool-explorer-batch-copy".into())
            .spawn(move || {
                let result = save_batch(
                    &rclone,
                    &origin,
                    &files,
                    &folder,
                    &worker_stop,
                    |path, outcome| {
                        let (message, kind) = match outcome {
                            BatchOutcome::Saved(output) => (
                                trf("Saved to {path}", &[("path", &output.display())]),
                                Kind::Saved,
                            ),
                            BatchOutcome::Exists => {
                                (tr("Skipped: name already exists").into(), Kind::Skipped)
                            }
                            BatchOutcome::Duplicate => (
                                tr("Skipped: another selected file has the same name").into(),
                                Kind::Skipped,
                            ),
                            BatchOutcome::Cancelled => {
                                (tr("Not attempted").into(), Kind::Cancelled)
                            }
                            BatchOutcome::Failed(error) => (error, Kind::Failed),
                        };
                        let _ = tx.send(Event::Row(path.into(), message, kind));
                    },
                );
                let _ = tx.send(Event::End(result.err().map(|e| format!("{e:#}"))));
            });
        *self = Self {
            pool: pool.into(),
            pending: Some(rx),
            stop: Some(stop),
            left,
            rows,
            counts,
        };
        if let Err(error) = started {
            self.finish(&error.to_string());
        }
    }

    fn finish(&mut self, fallback: &str) {
        self.counts[Kind::Failed as usize] += self.left.len();
        self.rows.extend(
            std::mem::take(&mut self.left)
                .into_iter()
                .map(|path| (path, fallback.into())),
        );
        self.pending = None;
        self.stop = None;
    }

    pub(crate) fn poll(&mut self) -> bool {
        while let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(Event::Row(path, message, kind)) => {
                    self.left.remove(&path);
                    self.counts[kind as usize] += 1;
                    self.rows.push((path, message));
                }
                Ok(Event::End(error)) => self.finish(
                    error
                        .as_deref()
                        .unwrap_or_else(|| tr("Copy result not confirmed")),
                ),
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.finish(tr("Copy result not confirmed"))
                }
            }
        }
        false
    }

    pub(crate) fn show(&self, ui: &mut egui::Ui, pool: &str) {
        if let Some(stop) = &self.stop {
            ui.horizontal_wrapped(|ui| {
                let stopping = stop.load(Ordering::Acquire);
                let state = if stopping {
                    tr("Stopping copies…")
                } else {
                    tr("Saving selected copies…")
                };
                ui.label(format!("{}: {state}", self.pool));
                if ui
                    .add_enabled(!stopping, egui::Button::new(tr("Cancel")))
                    .clicked()
                {
                    stop.store(true, Ordering::Release);
                }
            });
        }
        if self.pool == pool && !self.rows.is_empty() {
            let [saved, skipped, failed, cancelled] = self.counts;
            ui.label(trf("Copies: {saved} saved · {skipped} skipped · {failed} failed or unconfirmed · {cancelled} cancelled", &[
                ("saved", &saved), ("skipped", &skipped), ("failed", &failed), ("cancelled", &cancelled),
            ]));
            egui::CollapsingHeader::new(tr("File-by-file results"))
                .id_salt("explorer-batch-results")
                .default_open(true)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(118.0)
                        .show(ui, |ui| {
                            for (path, message) in &self.rows {
                                ui.label(format!("{path} — {message}"));
                            }
                        });
                });
        }
    }
}
