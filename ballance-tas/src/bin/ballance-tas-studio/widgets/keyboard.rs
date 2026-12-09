use super::{ACCENT, AMBER};
use crate::egui;
use ballance_core::input::KeyboardState;
use ballance_tas::tas::{Button, Buttons};

pub(crate) fn format_buttons(keys: Buttons) -> String {
    let mut parts = Vec::new();
    for (button, label) in [
        (Button::Up, "Up"),
        (Button::Down, "Dn"),
        (Button::Left, "Lt"),
        (Button::Right, "Rt"),
        (Button::Shift, "Shift"),
        (Button::Space, "Space"),
        (Button::Q, "Q"),
        (Button::Escape, "Esc"),
        (Button::Enter, "Enter"),
    ] {
        if keys.contains(button) {
            parts.push(label);
        }
    }
    if parts.is_empty() {
        "—".into()
    } else {
        parts.join(" ")
    }
}

pub(crate) fn keyboard(
    ui: &mut egui::Ui,
    state: Option<&KeyboardState>,
    mut edit: Option<Buttons>,
    committed: Option<Buttons>,
) -> Option<Buttons> {
    let gap = 4.;
    let unit = (ui.available_width() - gap * 5.) / 6.;
    let height = 27.;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height * 3. + gap * 2.),
        egui::Sense::hover(),
    );
    for (button, label, scans, column, row, span) in [
        (Button::Escape, "Esc", &[0x01][..], 0, 0, 1),
        (Button::Enter, "Enter", &[0x1c][..], 1, 0, 2),
        (Button::Up, "↑", &[0xc8][..], 4, 0, 1),
        (Button::Shift, "Shift", &[0x2a, 0x36][..], 0, 1, 3),
        (Button::Left, "←", &[0xcb][..], 3, 1, 1),
        (Button::Down, "↓", &[0xd0][..], 4, 1, 1),
        (Button::Right, "→", &[0xcd][..], 5, 1, 1),
        (Button::Space, "Space", &[0x39][..], 0, 2, 3),
        (Button::Q, "Q", &[0x10][..], 3, 2, 1),
    ] {
        let key_rect = egui::Rect::from_min_size(
            rect.min + egui::vec2(column as f32 * (unit + gap), row as f32 * (height + gap)),
            egui::vec2(unit * span as f32 + gap * (span - 1) as f32, height),
        );
        let sense = if edit.is_some() {
            egui::Sense::CLICK
        } else {
            egui::Sense::hover()
        };
        let response = ui.interact(key_rect, ui.id().with(label), sense);
        if response.clicked()
            && let Some(keys) = &mut edit
        {
            keys.0 ^= button as u32;
        }
        let held = edit.map_or_else(
            || state.is_some_and(|s| scans.iter().any(|&scan| s.is_held(scan))),
            |keys| keys.contains(button),
        );
        let modified =
            edit.is_some() && committed.is_some_and(|orig| orig.contains(button) != held);
        let released = state.is_some_and(|s| scans.iter().any(|&scan| s.is_released(scan)));
        let painter = ui.painter();
        painter.rect_filled(key_rect, 5., egui::Color32::from_rgb(11, 17, 25));
        let face = key_rect
            .shrink2(egui::vec2(0., 1.))
            .translate(egui::vec2(0., -1.));
        let fill = if held {
            if modified {
                egui::Color32::from_rgb(66, 90, 56)
            } else {
                egui::Color32::from_rgb(33, 94, 87)
            }
        } else if modified {
            egui::Color32::from_rgb(54, 44, 34)
        } else if edit.is_some() && response.hovered() {
            egui::Color32::from_rgb(47, 65, 82)
        } else {
            egui::Color32::from_rgb(31, 41, 54)
        };
        let stroke_color = if modified {
            AMBER
        } else if held {
            ACCENT
        } else {
            egui::Color32::from_rgb(56, 71, 87)
        };
        painter.rect(
            face,
            5.,
            fill,
            egui::Stroke::new(if modified { 1.5 } else { 1. }, stroke_color),
            egui::StrokeKind::Inside,
        );
        if modified {
            painter.circle_filled(face.right_top() + egui::vec2(-4.5, 4.5), 2.2, AMBER);
        }
        if released {
            painter.line_segment(
                [
                    face.left_bottom() + egui::vec2(5., -3.),
                    face.right_bottom() + egui::vec2(-5., -3.),
                ],
                egui::Stroke::new(2., AMBER),
            );
        }
        let text_color = if modified {
            AMBER
        } else if held {
            ACCENT
        } else {
            egui::Color32::from_rgb(159, 175, 192)
        };
        let arrow = match label {
            "↑" => Some(egui::vec2(0., -1.)),
            "↓" => Some(egui::vec2(0., 1.)),
            "←" => Some(egui::vec2(-1., 0.)),
            "→" => Some(egui::vec2(1., 0.)),
            _ => None,
        };
        if let Some(direction) = arrow {
            painter.arrow(
                face.center() - direction * 5.5,
                direction * 11.,
                egui::Stroke::new(1.5, text_color),
            );
        } else {
            painter.text(
                face.center(),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::proportional(11.5),
                text_color,
            );
        }
        if edit.is_some() {
            let mut hint = if matches!(button, Button::Enter) {
                "Stored in the file. Legacy TAS playback does not inject Enter.".to_owned()
            } else if held {
                "Click to release".to_owned()
            } else {
                "Click to hold".to_owned()
            };
            if modified {
                hint.push_str(" · Unapplied edit");
            }
            response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(hint);
        } else {
            response.on_hover_text(match (held, released, state.is_some()) {
                (true, true, _) => "Held · release flagged on this frame",
                (true, false, _) => "Held",
                (false, true, _) => "Released on this frame",
                (false, false, true) => "Up",
                _ => "No sampled input yet",
            });
        }
    }
    edit
}
