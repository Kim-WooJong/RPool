//! Explorer move actions use virtual paths, never host filenames.
use crate::drive_history::explorer_move::move_entry;
use crate::gui::i18n::{tr, trf};
use crate::mount::namespace::valid_path;
use crate::pool::browse_local::MountedStamp;
use eframe::egui;
use std::sync::mpsc::{Receiver, TryRecvError};

type Outcome = Result<String, String>;

#[derive(Debug)]
struct Draft {
    pool: String,
    source: String,
    stamp: MountedStamp,
    target: String,
}

#[derive(Debug, Default)]
pub(crate) struct ExplorerMove {
    draft: Option<Draft>,
    running: Option<(String, Receiver<Outcome>)>,
    notice: Option<(String, String)>,
}

impl ExplorerMove {
    pub(super) fn cancel(&mut self) {
        self.draft = None;
    }
    pub(super) fn reviewing(&self) -> bool {
        self.draft.is_some() || self.running.is_some()
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        pool: &str,
        selected: Option<&str>,
        stamp: Option<MountedStamp>,
        enabled: bool,
    ) -> bool {
        let mut refresh = false;
        if let Some((origin, rx)) = &self.running {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    if origin == pool {
                        ui.weak(tr("Moving entry…"));
                    }
                }
                result => {
                    let origin = origin.clone();
                    self.running = None;
                    refresh = origin == pool;
                    let message = match result {
                        Ok(Ok(path)) => trf(
                            "Moved to /{path} here; other PCs update during sync.",
                            &[("path", &path)],
                        ),
                        Ok(Err(error)) => error,
                        Err(_) => tr("Move result not confirmed; refresh before retrying.").into(),
                    };
                    self.notice = Some((origin, message));
                }
            }
        }
        if self
            .draft
            .as_ref()
            .is_some_and(|draft| draft.pool != pool || stamp.as_ref() != Some(&draft.stamp))
        {
            self.notice = Some((
                pool.into(),
                tr("The drive changed; review the move again.").into(),
            ));
            self.cancel();
        }
        if let Some((origin, message)) = &self.notice {
            if origin == pool {
                ui.label(message);
            }
        }
        if enabled && self.running.is_none() && self.draft.is_none() {
            let source = selected.filter(|path| !path.is_empty());
            let current = stamp.filter(|stamp| stamp.writable_native);
            if ui
                .add_enabled(
                    source.is_some() && current.is_some(),
                    egui::Button::new(tr("Rename or move…")),
                )
                .on_disabled_hover_text(tr("Select one entry on a writable native mount."))
                .clicked()
            {
                if let (Some(source), Some(stamp)) = (source, current) {
                    self.notice = None;
                    self.draft = Some(Draft {
                        pool: pool.into(),
                        source: source.into(),
                        stamp,
                        target: format!("/{source}"),
                    });
                }
            }
        }
        let Some(draft) = &mut self.draft else {
            return refresh;
        };
        let ((confirm, cancel), dismissed) = super::history::confirm_modal(
            ui.ctx(),
            "explorer-move",
            tr("Rename or move…"),
            500.0,
            |ui| {
                ui.label(format!("{}:/{}", draft.pool, draft.source));
                ui.add(
                    egui::TextEdit::singleline(&mut draft.target)
                        .hint_text(tr("Destination drive path")),
                );
                ui.label(tr(
                    "Existing entries are never replaced. Other PCs update during sync.",
                ));
                let ready = destination(&draft.target).is_some_and(|to| to != draft.source);
                ui.horizontal_wrapped(|ui| {
                    (
                        ui.add_enabled(ready, egui::Button::new(tr("Move entry")))
                            .clicked(),
                        ui.button(tr("Cancel")).clicked(),
                    )
                })
                .inner
            },
        );
        if confirm {
            let draft = self.draft.take().expect("move confirmation");
            if let Some(target) = destination(&draft.target).map(str::to_owned) {
                let origin = draft.pool.clone();
                match super::drive_drop::background(ui.ctx(), move || {
                    move_entry(&draft.pool, &draft.stamp, &draft.source, &target)?;
                    Ok(target)
                }) {
                    Ok(rx) => self.running = Some((origin, rx)),
                    Err(error) => self.notice = Some((origin, error.to_string())),
                }
            }
        } else if cancel || dismissed {
            self.cancel();
        }
        refresh
    }
}

/// A drive path typed into the dialog. A leading slash just denotes this
/// pool's root; there is no URL, host path, or cross-pool interpretation.
fn destination(input: &str) -> Option<&str> {
    let path = input.strip_prefix('/').unwrap_or(input);
    valid_path(path).is_ok().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::destination;

    #[test]
    fn explorer_move_destination_is_an_exact_portable_path() {
        assert_eq!(
            destination("/folder/새 이름.txt"),
            Some("folder/새 이름.txt")
        );
        assert_eq!(destination("folder/child"), Some("folder/child"));
        for invalid in [
            "",
            "/",
            "//folder/name",
            "../file",
            "x/../file",
            "C:\\test",
            "other:/file",
            "folder/",
        ] {
            assert_eq!(destination(invalid), None, "{invalid}");
        }
    }
}
