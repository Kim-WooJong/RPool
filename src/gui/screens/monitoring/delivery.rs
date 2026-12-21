//! One vocabulary for both the Drive page and the Monitoring cards.
use super::format;
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::monitor::model::{Backlog, MountEntry, NetStatus};
use eframe::egui;

/// Publication is not an acknowledgement, even when both local counters are zero.
pub(crate) fn guidance(status: &NetStatus) -> &'static str {
    let Some(publication) = status.publication.as_ref() else {
        return tr("Publication is unknown. Do not infer delivery from the transfer queue.");
    };
    if publication.unpublished != Backlog::default() {
        tr("Path changes are still being published. Other PCs may show both locations. Do not repeat the move.")
    } else {
        tr("Receipt on other PCs is unknown. Check the destination and refresh status on the receiving PC.")
    }
}

pub(crate) fn busy_message(seconds: u64) -> String {
    trf(
        "Workspace busy for {time}. Current counts are unknown. Wait for a new sample before retrying or disconnecting.",
        &[("time", &format::duration(seconds))],
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeliveryView {
    /// The frontend in use, which can differ from the startup prediction.
    pub frontend: String,
    pub queue: String,
    pub publication: String,
    pub guidance: &'static str,
    pub reception: super::reception::View,
    pub sampled: String,
    /// None = an older monitor; a queue alone cannot establish zero backlog.
    pub waiting: Option<bool>,
}

impl DeliveryView {
    pub(crate) fn for_mount(entry: &MountEntry, status: &NetStatus, now: u64) -> Option<Self> {
        if !status.matches_mount(entry, now) {
            return None;
        }
        let queue = &status.queue;
        let backlog = status.publication.as_ref().map(|p| p.unpublished);
        Some(Self {
            frontend: super::view_model::frontend_label(&entry.frontend),
            guidance: guidance(status),
            reception: super::reception::View::from_status(status, now),
            queue: trf(
                "Transfer queue: {changes} ({bytes})",
                &[
                    ("changes", &queue.pending_files),
                    ("bytes", &format::bytes(queue.pending_bytes)),
                ],
            ),
            publication: match backlog {
                Some(b) => trf(
                    "Awaiting remote publication: file changes {files} · folder changes {folders}",
                    &[("files", &b.file_changes), ("folders", &b.folder_changes)],
                ),
                None => tr("Remote publication status unavailable").into(),
            },
            sampled: trf(
                "Sample age: {age}",
                &[(
                    "age",
                    &format::duration(now.saturating_sub(status.updated_unix)),
                )],
            ),
            waiting: backlog.map(|b| {
                queue.pending_files != 0 || queue.pending_bytes != 0 || b != Backlog::default()
            }),
        })
    }
}

/// A zero sample is an observation, never a green all-clear for unmount.
pub(crate) fn show(ui: &mut egui::Ui, view: Option<&DeliveryView>) {
    ui.horizontal_wrapped(|ui| {
        let warning = theme::warning_colors(ui.visuals().dark_mode).1;
        if let Some(view) = view {
            let color = if view.waiting == Some(false) {
                theme::pal(ui).text
            } else {
                warning
            };
            ui.colored_label(color, &view.queue);
            ui.colored_label(color, &view.publication);
            theme::hint(ui, view.guidance);
            theme::hint(ui, &view.sampled);
        } else {
            ui.colored_label(warning, tr("Transfer and publication status unavailable"));
        }
        theme::hint(
            ui,
            tr("Open writes, OS/WebDAV caches and other PCs are not checked."),
        );
    });
    if let Some(view) = view {
        view.reception.show(ui);
    }
}
