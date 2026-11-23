//! Compact views of the simulation's sampled state and editable input keys.
use super::egui;
use crate::tas::{Button, Buttons};
use ballance_client::gui::Vec3;
use ballance_core::{input::KeyboardState, observation::BallState};

const ACCENT: egui::Color32 = egui::Color32::from_rgb(129, 229, 205);
const ANGULAR: egui::Color32 = egui::Color32::from_rgb(239, 187, 112);
const AXES: [egui::Color32; 3] = [
    egui::Color32::from_rgb(226, 130, 136),
    egui::Color32::from_rgb(143, 200, 149),
    egui::Color32::from_rgb(132, 166, 232),
];

#[derive(Clone, Copy)]
enum VectorKind {
    Position,
    Velocity,
    Angular,
}

pub(super) fn ball(ui: &mut egui::Ui, ball: &BallState) {
    vector_card(ui, "Position", Some(ball.position), VectorKind::Position);
    vector_card(ui, "Velocity", Some(ball.velocity), VectorKind::Velocity);
    vector_card(
        ui,
        "Angular velocity",
        ball.angular_velocity,
        VectorKind::Angular,
    );
}

fn vector_card(ui: &mut egui::Ui, title: &str, value: Option<[f32; 3]>, kind: VectorKind) {
    egui::Frame::new()
        .fill(egui::Color32::from_rgb(24, 32, 43))
        .corner_radius(8.)
        .inner_margin(10.)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(egui::RichText::new(title).size(12.).strong());
            ui.horizontal(|ui| {
                let (rect, response) =
                    ui.allocate_exact_size(egui::vec2(88., 72.), egui::Sense::hover());
                vector_diagram(ui.painter(), rect, value.map(Vec3::from_array), kind);
                response.on_hover_text("World X / Y / Z. Each diagram fits its vector independently; exact components are shown alongside.");
                ui.vertical(|ui| {
                    egui::Grid::new(title).spacing([7., 2.]).show(ui, |ui| {
                        for (i, axis) in ["X", "Y", "Z"].into_iter().enumerate() {
                            ui.label(egui::RichText::new(axis).size(11.).color(AXES[i]));
                            let text = value.map_or_else(|| "—".into(), |v| format!("{:>10.4}", v[i]));
                            let response = ui.label(egui::RichText::new(text).monospace().size(12.));
                            if let Some(v) = value {
                                response.on_hover_text(format!("{axis} = {}", v[i]));
                            }
                            ui.end_row();
                        }
                    });
                    if let Some(value) = value {
                        let magnitude = Vec3::from_array(value).length();
                        let label = match kind {
                            VectorKind::Position => None,
                            VectorKind::Velocity => Some(format!("|v| {magnitude:.3}")),
                            VectorKind::Angular => Some(format!("|ω| {magnitude:.3} rad/s")),
                        };
                        if let Some(label) = label {
                            ui.label(egui::RichText::new(label).size(11.).color(match kind {
                                VectorKind::Angular => ANGULAR,
                                _ => ACCENT,
                            }));
                        }
                    }
                });
            });
        });
}

fn project(v: Vec3) -> egui::Vec2 {
    // Native game coordinates, rather than the renderer's reflected Z axis.
    egui::vec2((v.x - v.z) * 0.75, (v.x + v.z) * 0.34 - v.y * 0.86)
}

fn vector_diagram(
    painter: &egui::Painter,
    rect: egui::Rect,
    value: Option<Vec3>,
    kind: VectorKind,
) {
    let painter = painter.with_clip_rect(rect);
    let origin = rect.center() + egui::vec2(0., 7.);
    let grid = egui::Stroke::new(0.7, egui::Color32::from_rgb(49, 62, 78));
    for offset in [-22., 0., 22.] {
        for (a, b) in [
            (Vec3::new(-22., 0., offset), Vec3::new(22., 0., offset)),
            (Vec3::new(offset, 0., -22.), Vec3::new(offset, 0., 22.)),
        ] {
            painter.line_segment([origin + project(a), origin + project(b)], grid);
        }
    }
    for (i, axis) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
        let end = origin + project(axis * 32.);
        painter.line_segment(
            [origin, end],
            egui::Stroke::new(1., AXES[i].gamma_multiply(0.6)),
        );
        painter.text(
            end + project(axis * 6.),
            egui::Align2::CENTER_CENTER,
            ["X", "Y", "Z"][i],
            egui::FontId::monospace(9.),
            AXES[i],
        );
    }
    let Some(value) = value.filter(|v| v.is_finite()) else {
        return;
    };
    let direction = value.normalize_or_zero();
    let tip = origin + project(direction * 30.);
    match kind {
        VectorKind::Position => {
            let ground = origin + project(Vec3::new(direction.x, 0., direction.z) * 30.);
            painter.line_segment(
                [origin, ground],
                egui::Stroke::new(1.4, ACCENT.gamma_multiply(0.4)),
            );
            painter.line_segment(
                [ground, tip],
                egui::Stroke::new(1.4, ACCENT.gamma_multiply(0.4)),
            );
            painter.line_segment([origin, tip], egui::Stroke::new(1.5, ACCENT));
            sphere(&painter, tip);
            painter.circle_filled(origin, 1.5, egui::Color32::GRAY);
        }
        VectorKind::Velocity => {
            sphere(&painter, origin);
            if direction != Vec3::ZERO {
                painter.arrow(origin, tip - origin, egui::Stroke::new(2.3, ACCENT));
            }
        }
        VectorKind::Angular => {
            let axis = if direction == Vec3::ZERO {
                Vec3::Y
            } else {
                direction
            };
            let reference = if axis.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
            let u = axis.cross(reference).normalize_or_zero();
            let v = axis.cross(u);
            let points = (0..=28)
                .map(|i| {
                    let angle = i as f32 / 28. * std::f32::consts::TAU * 0.85;
                    origin + project((u * angle.cos() + v * angle.sin()) * 19.)
                })
                .collect::<Vec<_>>();
            let end = points[28];
            let tangent = end - points[26];
            let color = if direction == Vec3::ZERO {
                ANGULAR.gamma_multiply(0.2)
            } else {
                ANGULAR
            };
            painter.add(egui::Shape::line(points, egui::Stroke::new(1.8, color)));
            sphere(&painter, origin);
            if direction != Vec3::ZERO {
                painter.arrow(end - tangent, tangent, egui::Stroke::new(1.8, ANGULAR));
                painter.arrow(origin, tip - origin, egui::Stroke::new(1.5, ANGULAR));
            }
        }
    }
}

fn sphere(painter: &egui::Painter, center: egui::Pos2) {
    painter.circle_filled(center, 4.5, egui::Color32::from_rgb(182, 195, 205));
    painter.circle_filled(center + egui::vec2(-1.2, -1.4), 1.6, egui::Color32::WHITE);
}

pub(super) fn keyboard(
    ui: &mut egui::Ui,
    state: Option<&KeyboardState>,
    mut edit: Option<Buttons>,
) -> Option<Buttons> {
    let gap = 5.;
    let unit = (ui.available_width() - gap * 5.) / 6.;
    let height = 31.;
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
        let released = state.is_some_and(|s| scans.iter().any(|&scan| s.is_released(scan)));
        let painter = ui.painter();
        painter.rect_filled(key_rect, 5., egui::Color32::from_rgb(11, 17, 25));
        let face = key_rect
            .shrink2(egui::vec2(0., 1.))
            .translate(egui::vec2(0., -1.));
        painter.rect(
            face,
            5.,
            if held {
                egui::Color32::from_rgb(37, 94, 87)
            } else if edit.is_some() && response.hovered() {
                egui::Color32::from_rgb(50, 70, 87)
            } else {
                egui::Color32::from_rgb(32, 42, 55)
            },
            egui::Stroke::new(
                1.,
                if held {
                    ACCENT
                } else {
                    egui::Color32::from_rgb(57, 72, 88)
                },
            ),
            egui::StrokeKind::Inside,
        );
        if released {
            painter.line_segment(
                [
                    face.left_bottom() + egui::vec2(5., -3.),
                    face.right_bottom() + egui::vec2(-5., -3.),
                ],
                egui::Stroke::new(2., ANGULAR),
            );
        }
        let text_color = if held {
            ACCENT
        } else {
            egui::Color32::from_rgb(157, 173, 190)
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
                face.center() - direction * 6.,
                direction * 12.,
                egui::Stroke::new(1.5, text_color),
            );
        } else {
            painter.text(
                face.center(),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::proportional(12.),
                text_color,
            );
        }
        if edit.is_some() {
            let hint = if matches!(button, Button::Enter) {
                "Stored in the file. Legacy TAS playback does not inject Enter."
            } else if held {
                "Click to release"
            } else {
                "Click to hold"
            };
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
