//! Pending revisions reported by the running mount. This is an observation
//! only: a change can be claimed or committed after this snapshot was written.
use super::{caption, format, wrapped};
use crate::gui::i18n::{tr, trf};
use crate::gui::theme;
use crate::monitor::format::retry_time;
use crate::monitor::model::{QueueOperation, QueueStatus};
use eframe::egui;

pub(super) fn show(ui: &mut egui::Ui, queue: &QueueStatus, now: u64) -> bool {
    let manage = ui
        .add(egui::Button::new(tr("Manage pending uploads…")).wrap())
        .clicked();
    let Some(items) = &queue.items else {
        caption(ui, tr("Queue item details are unavailable in this sample."));
        return manage;
    };
    if items.is_empty() {
        caption(
            ui,
            tr("The transfer queue is empty. Remote publication is tracked separately."),
        );
        return manage;
    }
    caption(
        ui,
        tr(
            "Each row is a pending change, not necessarily a distinct file. A path may appear more than once.",
        ),
    );
    ui.add_space(theme::SUBSECTION_GAP);
    egui::ScrollArea::vertical()
        .id_salt("pending-changes")
        .max_height(360.0)
        .show(ui, |ui| {
            for item in items {
                wrapped(ui, egui::RichText::new(&item.path).strong());
                ui.horizontal_wrapped(|ui| {
                    caption(
                        ui,
                        match item.operation {
                            QueueOperation::Write => tr("Upload"),
                            QueueOperation::Delete => tr("Delete"),
                        },
                    );
                    if item.operation == QueueOperation::Write {
                        caption(ui, &format::bytes(item.size));
                    }
                    let age = now.checked_sub(item.since_unix);
                    let at = retry_time(item.since_unix);
                    if let Some(age) = age {
                        caption(
                            ui,
                            trf(
                                "Waiting {age} · queued {time}",
                                &[("age", &format::duration(age)), ("time", &at)],
                            ),
                        );
                    } else {
                        caption(
                            ui,
                            trf("Queued {time} · check the system clock", &[("time", &at)]),
                        );
                    }
                });
                ui.separator();
            }
        });
    manage
}
