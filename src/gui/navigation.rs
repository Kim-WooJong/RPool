//! A task rail shared by wide and compact windows. Navigation never launches a job.
mod marks;
use crate::gui::i18n::tr;
use crate::gui::state::{GuiState, MaintenanceSection, Page, StorageSection};
use crate::gui::theme;
use eframe::egui;

/// Two destinations share Storage. The selected sub-section disambiguates them.
const ITEMS: &[(Page, &str, &str)] = &[
    (Page::Dashboard, "home", "Overview"),
    (Page::Drive, "drive", "Drive"),
    (Page::Explorer, "explore", "File Explorer"),
    (Page::Files, "archive", "Stored archives"),
    (Page::Storage, "stores", "Storage"),
    (Page::Storage, "movement", "Disk changes"),
    (Page::Maintenance, "protect", "Protection center"),
    (Page::Monitoring, "speed", "Performance"),
    (Page::Jobs, "jobs", "Activity"),
    (Page::Settings, "settings", "Settings"),
];

fn selected(state: &GuiState, page: Page, key: &str) -> bool {
    page == state.page
        && (page != Page::Storage
            || (key == "movement") == (state.storage_section == StorageSection::Changes))
}

pub(crate) fn title(state: &GuiState) -> &'static str {
    ITEMS
        .iter()
        .find(|(page, key, _)| selected(state, *page, key))
        .map_or("RPool", |t| tr(t.2))
}

fn go(state: &mut GuiState, page: Page, key: &str) {
    match key {
        "movement" => state.storage_section = StorageSection::Changes,
        "stores" if state.storage_section == StorageSection::Changes => {
            state.storage_section = StorageSection::Pools
        }
        "protect" => state.maintenance_section = MaintenanceSection::Protection,
        _ => (),
    }
    state.page = page;
}

pub(crate) fn show(ui: &mut egui::Ui, state: &mut GuiState, compact: bool) {
    let p = theme::pal(ui);
    let (brand, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 54.), egui::Sense::hover());
    let center = if compact {
        brand.center()
    } else {
        brand.left_center() + egui::vec2(23., 0.)
    };
    marks::brand(ui, center);
    if !compact {
        ui.painter().text(
            center + egui::vec2(27., -7.),
            egui::Align2::LEFT_CENTER,
            "RPool",
            egui::FontId::proportional(21.),
            p.text,
        );
        ui.painter().text(
            center + egui::vec2(27., 11.),
            egui::Align2::LEFT_CENTER,
            tr("Storage console"),
            egui::FontId::proportional(11.5),
            p.muted,
        );
    }
    ui.spacing_mut().item_spacing.y = 4.;
    egui::ScrollArea::vertical()
        .id_salt("primary-nav-pages")
        .show(ui, |ui| {
            for &(page, code, label) in ITEMS {
                let group = match code {
                    "home" => Some(tr("Workspace views")),
                    "stores" => Some(tr("Manage storage")),
                    "speed" => Some(tr("Activity and tools")),
                    _ => None,
                };
                if let Some(group) = group {
                    ui.add_space(8.);
                    if compact {
                        ui.separator();
                    } else {
                        ui.horizontal(|ui| {
                            ui.add_space(6.);
                            ui.label(
                                egui::RichText::new(group)
                                    .size(11.5)
                                    .strong()
                                    .color(p.muted),
                            );
                        });
                    }
                }
                if item(ui, code, tr(label), selected(state, page, code), compact) {
                    go(state, page, code);
                }
            }
        });
}

fn item(ui: &mut egui::Ui, key: &str, label: &str, active: bool, compact: bool) -> bool {
    let p = theme::pal(ui);
    let (r, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 39.), egui::Sense::click());
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, label));
    let hot = response.hovered() || response.has_focus();
    if active || hot {
        ui.painter()
            .rect_filled(r, 8, if active { p.accent_soft } else { p.surface_alt });
    }
    if active {
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                r.left_top() + egui::vec2(0., 8.),
                egui::vec2(3., r.height() - 16.),
            ),
            2,
            p.accent,
        );
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            r,
            8,
            egui::Stroke::new(1., p.accent),
            egui::StrokeKind::Inside,
        );
    }
    let icon = if compact {
        r.center()
    } else {
        r.left_center() + egui::vec2(22., 0.)
    };
    marks::paint(
        ui,
        key,
        icon,
        if active {
            p.accent
        } else if hot {
            p.text
        } else {
            p.muted
        },
    );
    if !compact {
        let text = r.left_center() + egui::vec2(44., 0.);
        let clip = egui::Rect::from_min_max(egui::pos2(text.x, r.top()), r.right_bottom());
        ui.painter().with_clip_rect(clip).text(
            text,
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(14.),
            if active { p.accent } else { p.text },
        );
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(label)
        .clicked()
}

#[cfg(test)]
mod tests {
    use super::ITEMS;
    use crate::gui::i18n::{tr_in, Language};

    /// Checked with `tr_in` so the process-wide language is never changed.
    #[test]
    fn navigation_labels_have_korean_japanese_and_chinese_text() {
        for &(_, _, label) in ITEMS {
            for language in [Language::Korean, Language::Japanese, Language::Chinese] {
                let text = tr_in(language, label);
                assert_ne!(text, label, "{label} is untranslated for {language:?}");
            }
        }
        assert_eq!(tr_in(Language::Korean, "Overview"), "개요");
        assert_eq!(tr_in(Language::English, "Overview"), "Overview");
    }
}
