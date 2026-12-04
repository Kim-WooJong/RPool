//! Local drag-and-drop into the existing archive upload queue. Never writes
//! to a mounted drive or starts an upload by itself.
use crate::gui::i18n::{tr, trf};
use crate::gui::screens::files::upload::{UploadForm, UploadTargetMode};
use eframe::egui;
use std::path::PathBuf;

#[derive(Debug, Default)]
pub(crate) struct QueueDrop {
    pending: Option<Review>,
    notice: Option<String>,
}

#[derive(Debug)]
struct Review {
    pool: String,
    paths: Vec<PathBuf>,
    skipped: usize,
}

impl QueueDrop {
    pub(crate) fn reviewing(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn reset(&mut self) {
        self.pending = None;
        self.notice = None;
    }

    fn stage(&mut self, pool: &str, paths: Vec<PathBuf>) {
        if self.pending.is_some() || pool.is_empty() || paths.is_empty() {
            return;
        }
        let count = paths.len();
        let paths: Vec<_> = paths
            .into_iter()
            .filter(|path| {
                std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
            })
            .collect();
        let skipped = count - paths.len();
        if paths.is_empty() {
            self.notice =
                Some(tr("Choose regular files; folders and links are not queued.").into());
        } else {
            self.notice = None;
            self.pending = Some(Review {
                pool: pool.into(),
                paths,
                skipped,
            });
        }
    }
}

fn queue(
    review: Review,
    active_pool: &str,
    upload: &mut UploadForm,
) -> Result<usize, &'static str> {
    if review.pool != active_pool || review.pool.is_empty() {
        return Err(tr("The selected pool changed. Drop the files again."));
    }
    if upload.batch_active
        || (!upload.items.is_empty()
            && (upload.target_mode != UploadTargetMode::Pool || upload.pool_name != review.pool))
    {
        return Err(tr(
            "The upload queue is busy or belongs to another destination. Nothing was added.",
        ));
    }
    let empty = upload.items.is_empty();
    let previous_error = upload.error.clone();
    let count = upload.add_paths(review.paths);
    if count == 0 {
        upload.error = previous_error;
    }
    if count != 0 && empty {
        upload.target_mode = UploadTargetMode::Pool;
        upload.pool_name = review.pool;
        upload.policy_override = None;
        upload.archive_id.clear();
    }
    Ok(count)
}

/// Returns true when the user confirmed a queue handoff to Files → Upload.
pub(crate) fn show(
    ui: &mut egui::Ui,
    drop: &mut QueueDrop,
    pool: &str,
    upload: &mut UploadForm,
) -> bool {
    let can_choose = !pool.is_empty() && drop.pending.is_none();
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(can_choose, egui::Button::new(tr("Queue local files…")))
            .clicked()
        {
            if let Some(paths) = rfd::FileDialog::new().pick_files() {
                drop.stage(pool, paths);
            }
        }
    });
    if let Some(notice) = &drop.notice {
        ui.weak(notice);
    }
    let Some(review) = drop.pending.as_ref() else {
        return false;
    };
    let ((accept, cancel), dismissed) = super::history::confirm_modal(
        ui.ctx(),
        "explorer-archive-drop",
        tr("Review archive upload"),
        460.0,
        |ui| {
            ui.label(trf(
                "{n} file(s) for pool {pool}",
                &[("n", &review.paths.len()), ("pool", &review.pool)],
            ));
            let text_height = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::vertical().max_height(120.0).show_rows(
                ui,
                text_height,
                review.paths.len(),
                |ui, rows| {
                    for path in &review.paths[rows] {
                        let name = path
                            .file_name()
                            .unwrap_or_else(|| path.as_os_str())
                            .to_string_lossy();
                        ui.add(egui::Label::new(name.as_ref()).truncate())
                            .on_hover_text(path.display().to_string());
                    }
                },
            );
            if review.skipped > 0 {
                ui.weak(trf(
                    "{n} folders, links, or unavailable files were excluded.",
                    &[("n", &review.skipped)],
                ));
            }
            ui.label(tr(
                "These files go to the archive upload queue, not into the current drive folder.",
            ));
            ui.weak(tr("Nothing uploads until you start the queue."));
            ui.horizontal_wrapped(|ui| {
                let accept = ui.button(tr("Add to upload queue")).clicked();
                let cancel = ui.button(tr("Cancel")).clicked();
                (accept, cancel)
            })
            .inner
        },
    );
    if accept {
        let review = drop.pending.take().expect("review shown");
        return match queue(review, pool, upload) {
            Ok(0) => {
                drop.notice = Some(tr("No new files were added to the queue.").into());
                false
            }
            Ok(_) => {
                drop.notice = None;
                true
            }
            Err(error) => {
                drop.notice = Some(error.into());
                false
            }
        };
    }
    if cancel || dismissed {
        drop.pending = None;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_not_staged_as_a_file() {
        let folder = tempfile::tempdir().unwrap();
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut drop = QueueDrop::default();
        drop.stage("pool", vec![folder.path().into()]);
        assert!(drop.pending.is_none());
        assert!(drop.notice.is_some());
        drop.stage("pool", vec![folder.path().into(), file.path().into()]);
        let shown = drop.pending.as_ref().unwrap();
        assert_eq!(shown.skipped, 1);
        assert_eq!(shown.paths.as_slice(), [file.path().to_path_buf()]);
    }

    #[test]
    fn review_never_changes_a_different_or_running_upload_queue() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let make = |pool: &str| Review {
            pool: pool.into(),
            paths: vec![file.path().into()],
            skipped: 0,
        };
        let mut upload = UploadForm::default();
        assert!(queue(make("p"), "q", &mut upload).is_err());
        assert!(upload.items.is_empty());
        assert_eq!(queue(make("p"), "p", &mut upload).unwrap(), 1);
        assert_eq!(upload.pool_name, "p");
        assert!(!upload.batch_active);
        assert!(queue(make("q"), "q", &mut upload).is_err());
        assert_eq!(upload.pool_name, "p");
        upload.batch_active = true;
        assert!(queue(make("p"), "p", &mut upload).is_err());
        assert_eq!(upload.items.len(), 1);
    }
}
