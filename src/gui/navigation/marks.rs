//! Line icons, intentionally independent of platform emoji fonts.
use eframe::egui::{self, pos2, vec2, Color32, Pos2, Rect, Stroke};

/// Draw a navigation mark on a 20-unit grid with a shared stroke weight.
pub(super) fn paint(ui: &egui::Ui, code: &str, center: Pos2, color: Color32) {
    let draw = ui.painter();
    let p = |x: f32, y: f32| pos2(center.x + x - 10., center.y + y - 10.);
    let stroke = Stroke::new(1.55, color);
    let line = |points: &[(f32, f32)]| {
        draw.add(egui::Shape::line(
            points.iter().map(|&(x, y)| p(x, y)).collect(),
            stroke,
        ));
    };
    let rect = |x: f32, y: f32, w: f32, h: f32| {
        draw.rect_stroke(
            Rect::from_min_size(p(x, y), vec2(w, h)),
            2,
            stroke,
            egui::StrokeKind::Inside,
        );
    };
    match code {
        "home" => {
            rect(1., 2., 8., 7.);
            rect(11., 2., 8., 7.);
            rect(1., 11., 8., 7.);
            rect(11., 11., 8., 7.);
        }
        "drive" => {
            rect(1., 10., 18., 8.);
            line(&[(2., 11.), (5., 3.), (15., 3.), (18., 11.)]);
            draw.circle_filled(p(15., 14.), 1.25, color);
        }
        "explore" => line(&[
            (2., 4.),
            (8., 4.),
            (10., 6.),
            (18., 6.),
            (18., 17.),
            (2., 17.),
            (2., 4.),
        ]),
        "archive" => {
            rect(1., 2., 18., 6.);
            rect(3., 7., 14., 11.);
            line(&[(8., 11.), (12., 11.)]);
        }
        "stores" => {
            for y in [2., 11.] {
                rect(1., y, 18., 7.);
                draw.circle_filled(p(5., y + 3.5), 1.1, color);
            }
        }
        "movement" => {
            line(&[(2., 6.), (17., 6.), (13., 2.)]);
            line(&[(18., 14.), (3., 14.), (7., 18.)]);
        }
        "protect" => {
            line(&[
                (10., 1.),
                (18., 4.),
                (17., 12.),
                (14., 16.),
                (10., 19.),
                (6., 16.),
                (3., 12.),
                (2., 4.),
                (10., 1.),
            ]);
            line(&[(6., 9.), (9., 12.), (14., 7.)]);
        }
        "speed" => line(&[
            (1., 11.),
            (5., 11.),
            (8., 3.),
            (12., 17.),
            (15., 8.),
            (17., 11.),
            (19., 11.),
        ]),
        "jobs" => {
            for y in [4., 10., 16.] {
                draw.circle_filled(p(3., y), 1.25, color);
                line(&[(7., y), (18., y)]);
            }
        }
        _ => {
            for (y, x) in [(4., 6.), (10., 14.), (16., 8.)] {
                line(&[(2., y), (x - 2., y)]);
                line(&[(x + 2., y), (18., y)]);
                draw.circle_stroke(p(x, y), 2., stroke);
            }
        }
    }
}

/// A small layered disk mark, not a health indicator.
pub(super) fn brand(ui: &egui::Ui, center: Pos2) {
    let p = crate::gui::theme::pal(ui);
    ui.painter()
        .rect_filled(Rect::from_center_size(center, vec2(33., 33.)), 9, p.accent);
    for (dy, w) in [(-6., 18.), (0., 14.), (6., 10.)] {
        let pos = center + vec2(-9., dy - 1.6);
        ui.painter()
            .rect_filled(Rect::from_min_size(pos, vec2(w, 3.2)), 2, p.accent_fg);
    }
}
