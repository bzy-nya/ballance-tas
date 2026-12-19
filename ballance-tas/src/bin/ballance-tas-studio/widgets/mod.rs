//! Compact telemetry views, vector icons, sliders, and editable input keys.
mod charts;
mod keyboard;
mod telemetry;

use crate::egui;
pub(crate) use keyboard::{format_buttons, keyboard};
pub(crate) use telemetry::{RefOverlay, TelemetryExtras, ball, level_summary};

pub(crate) const ACCENT: egui::Color32 = egui::Color32::from_rgb(129, 229, 205);
pub(crate) const AMBER: egui::Color32 = egui::Color32::from_rgb(239, 187, 112);
pub(crate) const REF_BLUE: egui::Color32 = egui::Color32::from_rgb(104, 186, 255);
pub(crate) const PURPLE: egui::Color32 = egui::Color32::from_rgb(184, 151, 249);
pub(crate) const DANGER: egui::Color32 = egui::Color32::from_rgb(245, 134, 122);
pub(crate) const MUTED: egui::Color32 = egui::Color32::from_rgb(138, 154, 172);
pub(crate) const CARD_BG: egui::Color32 = egui::Color32::from_rgb(21, 28, 39);
pub(crate) const CARD_BORDER: egui::Color32 = egui::Color32::from_rgb(38, 50, 66);
pub(crate) const INSET_BG: egui::Color32 = egui::Color32::from_rgb(14, 19, 28);
pub(crate) const ROW_ALT: egui::Color32 = egui::Color32::from_rgb(17, 23, 33);

pub(crate) const AXES: [egui::Color32; 3] = [
    egui::Color32::from_rgb(226, 130, 136),
    egui::Color32::from_rgb(143, 200, 149),
    egui::Color32::from_rgb(132, 166, 232),
];

#[derive(Clone, Copy)]
pub(crate) enum TransportIcon {
    Restart,
    StepBack,
    Play,
    Pause,
    StepForward,
    PrevCheckpoint,
    NextCheckpoint,
    Apply,
    Revert,
}

pub(crate) fn transport_icon_button(
    ui: &mut egui::Ui,
    icon: TransportIcon,
    enabled: bool,
    active: bool,
    size: egui::Vec2,
    tooltip: &str,
) -> egui::Response {
    let sense = if enabled {
        egui::Sense::CLICK
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let painter = ui.painter();

    let is_cp = matches!(
        icon,
        TransportIcon::PrevCheckpoint | TransportIcon::NextCheckpoint
    );
    let is_revert = matches!(icon, TransportIcon::Revert);
    let (fill, stroke, fg) = if !enabled {
        (
            egui::Color32::from_rgb(23, 30, 41),
            egui::Color32::from_rgb(36, 46, 60),
            egui::Color32::from_rgb(76, 89, 106),
        )
    } else if active {
        (ACCENT, ACCENT, egui::Color32::from_rgb(14, 24, 28))
    } else if response.is_pointer_button_down_on() {
        (
            egui::Color32::from_rgb(30, 82, 86),
            if is_cp || is_revert { AMBER } else { ACCENT },
            egui::Color32::WHITE,
        )
    } else if response.hovered() {
        (
            egui::Color32::from_rgb(40, 54, 72),
            if is_cp || is_revert {
                AMBER.gamma_multiply(0.9)
            } else {
                egui::Color32::from_rgb(90, 126, 146)
            },
            if is_cp || is_revert {
                AMBER
            } else {
                egui::Color32::WHITE
            },
        )
    } else {
        (
            egui::Color32::from_rgb(29, 39, 52),
            if is_revert {
                AMBER.gamma_multiply(0.65)
            } else {
                egui::Color32::from_rgb(48, 62, 79)
            },
            if is_cp || is_revert {
                AMBER.gamma_multiply(0.92)
            } else {
                egui::Color32::from_rgb(212, 224, 236)
            },
        )
    };

    painter.rect(
        rect,
        4.,
        fill,
        egui::Stroke::new(1., stroke),
        egui::StrokeKind::Inside,
    );

    let c = rect.center();
    match icon {
        TransportIcon::Restart | TransportIcon::Revert => {
            let r = if matches!(icon, TransportIcon::Revert) {
                4.3
            } else {
                5.2
            };
            let steps = 18;
            let start_angle = -0.75_f32;
            let end_angle = 3.75_f32;
            let pts: Vec<egui::Pos2> = (0..=steps)
                .map(|i| {
                    let t = i as f32 / steps as f32;
                    let a = start_angle + t * (end_angle - start_angle);
                    c + egui::vec2(a.cos() * r, a.sin() * r)
                })
                .collect();
            painter.add(egui::Shape::line(pts, egui::Stroke::new(1.6, fg)));
            let tip = c + egui::vec2(start_angle.cos() * r, start_angle.sin() * r);
            painter.add(egui::Shape::convex_polygon(
                vec![
                    tip + egui::vec2(-3.0, -0.4),
                    tip + egui::vec2(1.3, -2.5),
                    tip + egui::vec2(1.1, 2.0),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        TransportIcon::Apply => {
            painter.add(egui::Shape::line(
                vec![
                    c + egui::vec2(-4.4, 0.2),
                    c + egui::vec2(-1.2, 3.5),
                    c + egui::vec2(4.8, -3.5),
                ],
                egui::Stroke::new(2.0, fg),
            ));
        }
        TransportIcon::StepBack => {
            let bar = egui::Rect::from_center_size(c + egui::vec2(-4.5, 0.), egui::vec2(2., 10.));
            painter.rect_filled(bar, 0.5, fg);
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(-2.2, 0.),
                    c + egui::vec2(5.2, -5.),
                    c + egui::vec2(5.2, 5.),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        TransportIcon::Play => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(-3.8, -5.5),
                    c + egui::vec2(5.4, 0.),
                    c + egui::vec2(-3.8, 5.5),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        TransportIcon::Pause => {
            let left = egui::Rect::from_center_size(c + egui::vec2(-3.2, 0.), egui::vec2(3., 10.5));
            let right = egui::Rect::from_center_size(c + egui::vec2(3.2, 0.), egui::vec2(3., 10.5));
            painter.rect_filled(left, 1., fg);
            painter.rect_filled(right, 1., fg);
        }
        TransportIcon::StepForward => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(-5.2, -5.),
                    c + egui::vec2(2.2, 0.),
                    c + egui::vec2(-5.2, 5.),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            let bar = egui::Rect::from_center_size(c + egui::vec2(4.5, 0.), egui::vec2(2., 10.));
            painter.rect_filled(bar, 0.5, fg);
        }
        TransportIcon::PrevCheckpoint => {
            for dx in [-4.8_f32, 1.2_f32] {
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        c + egui::vec2(dx - 1.4, 0.),
                        c + egui::vec2(dx + 4.4, -4.6),
                        c + egui::vec2(dx + 4.4, 4.6),
                    ],
                    fg,
                    egui::Stroke::NONE,
                ));
            }
        }
        TransportIcon::NextCheckpoint => {
            for dx in [-1.2_f32, 4.8_f32] {
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        c + egui::vec2(dx - 4.4, -4.6),
                        c + egui::vec2(dx + 1.4, 0.),
                        c + egui::vec2(dx - 4.4, 4.6),
                    ],
                    fg,
                    egui::Stroke::NONE,
                ));
            }
        }
    }

    let response = if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    };
    response.on_hover_text(tooltip)
}

/// Logarithmic playback speed slider (`0.1x`..`16x`) with a `1.0x` detent and double-click reset.
pub(crate) fn speed_slider(ui: &mut egui::Ui, speed: f64) -> Option<f64> {
    const MIN_LOG: f64 = -3.321_928_094_887_362; // log2(0.1)
    const MAX_LOG: f64 = 4.0; // log2(16.0)
    let to_t = |s: f64| ((s.clamp(0.1, 16.).log2() - MIN_LOG) / (MAX_LOG - MIN_LOG)) as f32;
    let from_t = |t: f32| {
        let log = MIN_LOG + f64::from(t.clamp(0., 1.)) * (MAX_LOG - MIN_LOG);
        let raw = 2.0_f64.powf(log);
        // Gentle magnetic snap around 1.0x and common integer speeds.
        for snap in [0.1, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0] {
            if (raw - snap).abs() / snap < 0.045 {
                return snap;
            }
        }
        if raw < 1.0 {
            (raw * 20.).round() / 20.
        } else if raw < 4.0 {
            (raw * 10.).round() / 10.
        } else {
            (raw * 2.).round() / 2.
        }
    };

    let mut next_speed = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.;
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(88., 22.), egui::Sense::CLICK | egui::Sense::DRAG);
        let track = rect.shrink2(egui::vec2(6., 0.));
        if response.double_clicked() {
            next_speed = Some(1.0);
        } else if (response.clicked() || response.dragged())
            && let Some(pos) = response.interact_pointer_pos()
        {
            let t = egui::remap_clamp(pos.x, track.x_range(), 0.0..=1.0);
            next_speed = Some(from_t(t));
        }

        let current = next_speed.unwrap_or(speed);
        let t = to_t(current);
        let y = track.center().y;
        let x_cur = egui::lerp(track.x_range(), t);
        let x_one = egui::lerp(track.x_range(), to_t(1.0));
        let p = ui.painter();

        // Background track
        p.hline(
            track.x_range(),
            y,
            egui::Stroke::new(2.5, egui::Color32::from_rgb(44, 57, 73)),
        );
        // Subtle ticks for 0.25, 0.5, 1, 2, 4, 8
        for tick in [0.25, 0.5, 1.0, 2.0, 4.0, 8.0] {
            let tx = egui::lerp(track.x_range(), to_t(tick));
            let is_one = (tick - 1.0_f64).abs() < 1e-6;
            let half = if is_one { 4.5 } else { 2.5 };
            let col = if is_one {
                ACCENT.gamma_multiply(0.75)
            } else {
                egui::Color32::from_rgb(76, 94, 114)
            };
            p.vline(tx, (y - half)..=(y + half), egui::Stroke::new(1., col));
        }
        // Highlight span between 1.0x and current speed
        let (lo, hi) = if x_cur < x_one {
            (x_cur, x_one)
        } else {
            (x_one, x_cur)
        };
        if (hi - lo) > 1. {
            p.hline(
                lo..=hi,
                y,
                egui::Stroke::new(2.5, ACCENT.gamma_multiply(0.85)),
            );
        }
        // Thumb
        let hovered = response.hovered() || response.dragged();
        p.circle_filled(
            egui::pos2(x_cur, y),
            if hovered { 5.2 } else { 4.5 },
            if (current - 1.0).abs() < 1e-3 {
                egui::Color32::WHITE
            } else {
                ACCENT
            },
        );
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Playback speed (0.1x–16x · - / = to step · 0 or double-click for 1.0x)");

        let label = if (current - current.round()).abs() < 0.01 && current >= 1. {
            format!("{current:.0}x")
        } else if current < 1. {
            format!("{current:.2}x")
        } else {
            format!("{current:.1}x")
        };
        let label_color = if (current - 1.0).abs() < 1e-3 {
            egui::Color32::from_rgb(208, 220, 232)
        } else {
            ACCENT
        };
        ui.add_sized(
            [36., 18.],
            egui::Label::new(
                egui::RichText::new(label)
                    .small()
                    .monospace()
                    .color(label_color),
            ),
        );
    });
    next_speed.filter(|&s| (s - speed).abs() > 1e-4)
}


pub(crate) fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(CARD_BG)
        .stroke(egui::Stroke::new(1., CARD_BORDER))
        .corner_radius(6.)
        .inner_margin(egui::Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add_contents(ui);
        });
}

pub(crate) const PILL_INNER_HEIGHT: f32 = 16.;

pub(crate) fn pill(ui: &mut egui::Ui, text: &str, bg: egui::Color32, fg: egui::Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(4.)
        .inner_margin(egui::Margin::symmetric(6, 3))
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = PILL_INNER_HEIGHT;
            ui.horizontal(|ui| {
                ui.set_height(PILL_INNER_HEIGHT);
                ui.label(egui::RichText::new(text).small().strong().color(fg));
            });
        });
}

