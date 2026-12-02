//! Compact telemetry views, vector icons, sliders, and editable input keys.
use super::egui;
use crate::tas::{Button, Buttons};
use ballance_client::gui::Vec3;
use ballance_core::{
    input::KeyboardState,
    observation::{BallState, LevelPhase, LevelState},
};

pub(super) const ACCENT: egui::Color32 = egui::Color32::from_rgb(129, 229, 205);
pub(super) const AMBER: egui::Color32 = egui::Color32::from_rgb(239, 187, 112);
pub(super) const REF_BLUE: egui::Color32 = egui::Color32::from_rgb(104, 186, 255);
pub(super) const PURPLE: egui::Color32 = egui::Color32::from_rgb(184, 151, 249);
pub(super) const DANGER: egui::Color32 = egui::Color32::from_rgb(245, 134, 122);
pub(super) const MUTED: egui::Color32 = egui::Color32::from_rgb(138, 154, 172);
pub(super) const CARD_BG: egui::Color32 = egui::Color32::from_rgb(21, 28, 39);
pub(super) const CARD_BORDER: egui::Color32 = egui::Color32::from_rgb(38, 50, 66);
const INSET_BG: egui::Color32 = egui::Color32::from_rgb(14, 19, 28);
const ROW_ALT: egui::Color32 = egui::Color32::from_rgb(17, 23, 33);

const AXES: [egui::Color32; 3] = [
    egui::Color32::from_rgb(226, 130, 136),
    egui::Color32::from_rgb(143, 200, 149),
    egui::Color32::from_rgb(132, 166, 232),
];

#[derive(Clone, Copy)]
pub(super) enum TransportIcon {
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

pub(super) fn transport_icon_button(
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
pub(super) fn speed_slider(ui: &mut egui::Ui, speed: f64) -> Option<f64> {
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
            .on_hover_text("Playback speed (0.1x–16x, log scale · Double-click to reset to 1.0x)");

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

#[derive(Clone, Copy)]
enum VectorKind {
    Velocity,
    Angular,
}

#[derive(Clone, Copy)]
enum BallMaterial {
    Wood,
    Stone,
    Paper,
    Unknown,
}

impl BallMaterial {
    fn from_kind(kind: Option<&str>) -> Self {
        let Some(kind) = kind else {
            return Self::Unknown;
        };
        let lower = kind.to_ascii_lowercase();
        if lower.contains("wood") {
            Self::Wood
        } else if lower.contains("stone") {
            Self::Stone
        } else if lower.contains("paper") {
            Self::Paper
        } else {
            Self::Unknown
        }
    }

    fn short_name(self, raw: Option<&str>) -> String {
        match self {
            Self::Wood => "Wood".into(),
            Self::Stone => "Stone".into(),
            Self::Paper => "Paper".into(),
            Self::Unknown => raw.unwrap_or("Ball").to_owned(),
        }
    }

    fn accent(self) -> egui::Color32 {
        match self {
            Self::Wood => egui::Color32::from_rgb(225, 174, 114),
            Self::Stone => egui::Color32::from_rgb(174, 188, 204),
            Self::Paper => egui::Color32::from_rgb(236, 240, 246),
            Self::Unknown => ACCENT,
        }
    }
}

pub(super) struct TelemetryExtras<'a> {
    pub(super) delta_ms: f32,
    pub(super) prev_speed: Option<f32>,
    pub(super) speed_trace: Option<(&'a [f32], usize)>,
    pub(super) ref_speed_trace: &'a [f32],
    pub(super) ref_sample: Option<RefOverlay<'a>>,
}

pub(super) struct RefOverlay<'a> {
    pub(super) name: &'a str,
    pub(super) position: [f32; 3],
    pub(super) speed: f32,
    pub(super) scanning: bool,
}

pub(super) fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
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

pub(super) fn pill(ui: &mut egui::Ui, text: &str, bg: egui::Color32, fg: egui::Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(4.)
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).small().strong().color(fg));
        });
}

fn paint_ball_emblem(painter: &egui::Painter, rect: egui::Rect, material: BallMaterial) {
    let center = rect.center();
    let r = (rect.width().min(rect.height()) * 0.5 - 1.).max(5.);
    let (rim, body, lit, highlight) = match material {
        BallMaterial::Wood => (
            egui::Color32::from_rgb(92, 60, 30),
            egui::Color32::from_rgb(176, 126, 72),
            egui::Color32::from_rgb(220, 174, 115),
            egui::Color32::from_rgb(252, 232, 198),
        ),
        BallMaterial::Stone => (
            egui::Color32::from_rgb(56, 65, 76),
            egui::Color32::from_rgb(112, 124, 138),
            egui::Color32::from_rgb(156, 169, 184),
            egui::Color32::from_rgb(224, 232, 240),
        ),
        BallMaterial::Paper => (
            egui::Color32::from_rgb(110, 120, 134),
            egui::Color32::from_rgb(206, 214, 224),
            egui::Color32::from_rgb(238, 242, 248),
            egui::Color32::WHITE,
        ),
        BallMaterial::Unknown => (
            egui::Color32::from_rgb(36, 78, 78),
            egui::Color32::from_rgb(76, 148, 142),
            ACCENT,
            egui::Color32::WHITE,
        ),
    };
    painter.circle_filled(center, r, rim);
    painter.circle_filled(center + egui::vec2(-0.6, -0.6), r * 0.86, body);
    painter.circle_filled(center + egui::vec2(-1.6, -1.8), r * 0.56, lit);
    painter.circle_filled(
        center + egui::vec2(-r * 0.34, -r * 0.36),
        r * 0.22,
        highlight,
    );
    painter.circle_stroke(
        center,
        r,
        egui::Stroke::new(0.9, material.accent().gamma_multiply(0.55)),
    );
}

/// Compact structured run-status header (ball material, phase, step timing, sector/score/lives).
pub(super) fn level_summary(ui: &mut egui::Ui, level: &LevelState, delta_ms: f32) {
    let material = BallMaterial::from_kind(level.ball_kind.as_deref());
    let hz = if delta_ms > 0. {
        1000.0 / delta_ms
    } else {
        0.0
    };
    card(ui, |ui| {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(17., 17.), egui::Sense::hover());
            paint_ball_emblem(ui.painter(), rect, material);
            ui.label(
                egui::RichText::new(material.short_name(level.ball_kind.as_deref()))
                    .size(12.)
                    .strong()
                    .color(material.accent()),
            );
            if let Some(phase) = level.phase {
                let (label, bg, fg) = phase_style(phase);
                pill(ui, label, bg, fg);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(format!("{delta_ms:.2}ms · {hz:.0}Hz"))
                        .size(10.5)
                        .monospace()
                        .color(MUTED),
                )
                .on_hover_text(format!("Step delta: {delta_ms} ms ({hz:.2} Hz)"));
            });
        });
        ui.add_space(4.);
        ui.columns(3, |cols| {
            dense_kpi(&mut cols[0], "SEC", &format!("{:02}", level.sector), AMBER);
            dense_kpi(&mut cols[1], "SCORE", &level.score.to_string(), ACCENT);
            dense_kpi(
                &mut cols[2],
                "LIVES",
                &level.lives.to_string(),
                egui::Color32::from_rgb(143, 200, 149),
            );
        });
    });
}

fn dense_kpi(ui: &mut egui::Ui, label: &str, value: &str, accent: egui::Color32) {
    let res = egui::Frame::new()
        .fill(INSET_BG)
        .stroke(egui::Stroke::new(1., egui::Color32::from_rgb(31, 41, 55)))
        .corner_radius(4.)
        .inner_margin(egui::Margin::symmetric(6, 3))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(label).size(9.5).strong().color(MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(value)
                            .monospace()
                            .strong()
                            .size(12.)
                            .color(egui::Color32::from_rgb(228, 236, 244)),
                    );
                });
            });
        });
    let r = res.response.rect;
    ui.painter().vline(
        r.left() + 1.,
        (r.top() + 3.)..=(r.bottom() - 3.),
        egui::Stroke::new(2., accent.gamma_multiply(0.75)),
    );
}

fn phase_style(phase: LevelPhase) -> (&'static str, egui::Color32, egui::Color32) {
    match phase {
        LevelPhase::Playing => ("Playing", egui::Color32::from_rgb(22, 68, 63), ACCENT),
        LevelPhase::Paused => ("Paused", egui::Color32::from_rgb(56, 44, 84), PURPLE),
        LevelPhase::Dead => ("Dead", egui::Color32::from_rgb(84, 37, 37), DANGER),
        LevelPhase::Finished => ("Finished", egui::Color32::from_rgb(76, 60, 28), AMBER),
        LevelPhase::Menu => ("Menu", egui::Color32::from_rgb(38, 48, 62), MUTED),
        LevelPhase::Loading => ("Loading", egui::Color32::from_rgb(38, 48, 62), MUTED),
    }
}

/// High-density, structured kinematics table, derived physics readout, twin 3D scopes,
/// speed profile curve, and optional Reference Ghost delta comparison.
pub(super) fn ball(
    ui: &mut egui::Ui,
    ball: &BallState,
    extras: TelemetryExtras<'_>,
    ref_alpha: Option<&mut f32>,
) {
    let pos = Vec3::from_array(ball.position);
    let vel = Vec3::from_array(ball.velocity);
    let speed = vel.length();
    let v_xz = (vel.x * vel.x + vel.z * vel.z).sqrt();
    let omega = ball.angular_velocity.map(|w| Vec3::from_array(w).length());
    let yaw_deg = vel.x.atan2(vel.z).to_degrees();
    let pitch_deg = vel.y.atan2(v_xz.max(1e-6)).to_degrees();
    let accel = extras
        .prev_speed
        .filter(|_| extras.delta_ms > 1e-4)
        .map(|prev| (speed - prev) / (extras.delta_ms * 0.001));
    let roll_ratio = omega.filter(|&w| w > 0.05).map(|w| speed / w);

    // 1. Dense Kinematics Matrix + Derived Physics
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("KINEMATICS")
                    .size(9.5)
                    .strong()
                    .color(MUTED),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new("World").size(9.5).color(MUTED));
            });
        });
        ui.add_space(2.);
        kinematics_table(ui, ball, speed, omega);
        ui.add_space(4.);
        ui.separator();
        ui.add_space(2.);
        // Derived 2x3 physics grid
        ui.columns(3, |cols| {
            derived_cell(
                &mut cols[0],
                "v_xz",
                &format!("{v_xz:.3}"),
                ACCENT,
                "Horizontal ground speed √(vx² + vz²)",
            );
            let vy_color = if vel.y > 0.05 {
                AXES[1]
            } else if vel.y < -0.05 {
                DANGER
            } else {
                MUTED
            };
            derived_cell(
                &mut cols[1],
                "v_y",
                &format!("{:+.3}", vel.y),
                vy_color,
                "Vertical climb/fall velocity",
            );
            let (acc_text, acc_color) = match accel {
                Some(a) => (
                    format!("{a:+.1}"),
                    if a > 0.5 {
                        AXES[1]
                    } else if a < -0.5 {
                        DANGER
                    } else {
                        egui::Color32::from_rgb(208, 220, 232)
                    },
                ),
                None => ("—".into(), MUTED),
            };
            derived_cell(
                &mut cols[2],
                "accel",
                &acc_text,
                acc_color,
                "Instantaneous speed change rate Δ|v|/dt (u/s²)",
            );
        });
        ui.add_space(2.);
        ui.columns(3, |cols| {
            derived_cell(
                &mut cols[0],
                "yaw",
                &format!("{yaw_deg:+.1}°"),
                egui::Color32::from_rgb(208, 220, 232),
                "Velocity heading angle atan2(vx, vz)",
            );
            derived_cell(
                &mut cols[1],
                "pitch",
                &format!("{pitch_deg:+.1}°"),
                egui::Color32::from_rgb(208, 220, 232),
                "Velocity elevation angle atan2(vy, v_xz)",
            );
            let ratio_text = roll_ratio.map_or_else(|| "—".into(), |r| format!("{r:.2}"));
            derived_cell(
                &mut cols[2],
                "|v|/|ω|",
                &ratio_text,
                AMBER,
                "Linear-to-angular speed ratio (indicates grip vs slip/airborne)",
            );
        });
    });

    // 2. Twin Compact Vector Scopes + Speed Profile Graph
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("VECTORS & SPEED TRACE")
                    .size(9.5)
                    .strong()
                    .color(MUTED),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(format!("|v| {speed:.2}"))
                        .size(10.)
                        .monospace()
                        .color(ACCENT),
                );
            });
        });
        ui.add_space(2.);
        ui.columns(2, |cols| {
            scope_cell(
                &mut cols[0],
                "VEL",
                Some(vel),
                VectorKind::Velocity,
                speed / 30.,
                ACCENT,
                &format!("{speed:.2}"),
            );
            scope_cell(
                &mut cols[1],
                "SPIN",
                ball.angular_velocity.map(Vec3::from_array),
                VectorKind::Angular,
                omega.unwrap_or(0.) / 25.,
                AMBER,
                &omega.map_or_else(|| "—".into(), |w| format!("{w:.2}")),
            );
        });
        if let Some((slice, playhead)) = extras.speed_trace {
            ui.add_space(4.);
            speed_sparkline(ui, slice, extras.ref_speed_trace, playhead);
        }
    });

    // 3. Optional Reference Ghost Delta Card
    if let Some(ref_info) = extras.ref_sample {
        let ref_pos = Vec3::from_array(ref_info.position);
        let dist = (pos - ref_pos).length();
        let dv = speed - ref_info.speed;
        let dy = pos.y - ref_pos.y;
        egui::Frame::new()
            .fill(egui::Color32::from_rgb(18, 28, 41))
            .stroke(egui::Stroke::new(1., REF_BLUE.gamma_multiply(0.55)))
            .corner_radius(6.)
            .inner_margin(egui::Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(egui::vec2(6., 6.), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 3., REF_BLUE);
                    ui.label(
                        egui::RichText::new("VS REF")
                            .size(9.5)
                            .strong()
                            .color(REF_BLUE),
                    );
                    if ref_info.scanning {
                        ui.spinner();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(alpha) = ref_alpha {
                            ui.add(
                                egui::DragValue::new(alpha)
                                    .range(0.1..=0.9)
                                    .speed(0.01)
                                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.)),
                            )
                            .on_hover_text("Ghost ball opacity");
                        }
                        ui.label(egui::RichText::new(ref_info.name).size(9.5).color(MUTED));
                    });
                });
                ui.add_space(2.);
                ui.columns(3, |cols| {
                    derived_cell(
                        &mut cols[0],
                        "Δdist",
                        &format!("{dist:.2}"),
                        REF_BLUE,
                        "3D Euclidean distance to reference ghost ball",
                    );
                    let dv_color = if dv > 0.05 {
                        AXES[1]
                    } else if dv < -0.05 {
                        DANGER
                    } else {
                        MUTED
                    };
                    derived_cell(
                        &mut cols[1],
                        "Δ|v|",
                        &format!("{dv:+.2}"),
                        dv_color,
                        "Speed difference vs reference ghost (Active − Ref)",
                    );
                    derived_cell(
                        &mut cols[2],
                        "ΔY",
                        &format!("{dy:+.2}"),
                        egui::Color32::from_rgb(208, 220, 232),
                        "Height difference vs reference ghost (Active − Ref)",
                    );
                });
            });
    }
}

fn kinematics_table(ui: &mut egui::Ui, ball: &BallState, speed: f32, omega: Option<f32>) {
    let w = ui.available_width();
    let label_w = 28.;
    let mag_w = 48.;
    let col_w = ((w - label_w - mag_w) / 3.).max(44.);
    let row_h = 17.;

    // Header row
    let (hdr, _) = ui.allocate_exact_size(egui::vec2(w, 14.), egui::Sense::hover());
    let p = ui.painter();
    for (i, axis) in ["X", "Y", "Z"].into_iter().enumerate() {
        let right = hdr.left() + label_w + col_w * (i + 1) as f32 - 4.;
        p.text(
            egui::pos2(right, hdr.center().y),
            egui::Align2::RIGHT_CENTER,
            axis,
            egui::FontId::monospace(9.5),
            AXES[i],
        );
    }
    p.text(
        egui::pos2(hdr.right() - 2., hdr.center().y),
        egui::Align2::RIGHT_CENTER,
        "MAG",
        egui::FontId::monospace(9.5),
        MUTED,
    );

    let rows: [(&str, Option<[f32; 3]>, Option<f32>, egui::Color32, bool); 3] = [
        ("POS", Some(ball.position), None, MUTED, true),
        ("VEL", Some(ball.velocity), Some(speed), ACCENT, false),
        ("ANG", ball.angular_velocity, omega, AMBER, true),
    ];

    for (name, vec, mag, mag_color, shaded) in rows {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(w, row_h), egui::Sense::hover());
        let p = ui.painter();
        if shaded {
            p.rect_filled(rect, 3., ROW_ALT);
        }
        p.text(
            egui::pos2(rect.left() + 3., rect.center().y),
            egui::Align2::LEFT_CENTER,
            name,
            egui::FontId::monospace(9.5),
            MUTED,
        );
        for i in 0..3 {
            let right = rect.left() + label_w + col_w * (i + 1) as f32 - 4.;
            let text = match vec {
                Some(v) if name == "POS" => format!("{:.2}", v[i]),
                Some(v) => format!("{:+.3}", v[i]),
                None => "—".into(),
            };
            p.text(
                egui::pos2(right, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                text,
                egui::FontId::monospace(10.5),
                egui::Color32::from_rgb(216, 226, 238),
            );
        }
        let mag_text = mag.map_or_else(|| "—".into(), |m| format!("{m:.2}"));
        p.text(
            egui::pos2(rect.right() - 2., rect.center().y),
            egui::Align2::RIGHT_CENTER,
            mag_text,
            egui::FontId::monospace(10.5),
            mag_color,
        );
        if let Some(v) = vec {
            response.on_hover_text(format!("{name} = ({}, {}, {})", v[0], v[1], v[2]));
        }
    }
}

fn derived_cell(ui: &mut egui::Ui, label: &str, value: &str, color: egui::Color32, tooltip: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.;
        ui.label(
            egui::RichText::new(label)
                .size(9.5)
                .monospace()
                .color(MUTED),
        )
        .on_hover_text(tooltip);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(value)
                    .size(10.5)
                    .monospace()
                    .strong()
                    .color(color),
            )
            .on_hover_text(tooltip);
        });
    });
}

fn scope_cell(
    ui: &mut egui::Ui,
    title: &str,
    value: Option<Vec3>,
    kind: VectorKind,
    norm: f32,
    color: egui::Color32,
    readout: &str,
) {
    egui::Frame::new()
        .fill(INSET_BG)
        .stroke(egui::Stroke::new(1., egui::Color32::from_rgb(31, 41, 55)))
        .corner_radius(5.)
        .inner_margin(egui::Margin::symmetric(5, 4))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.;
                let (rect, response) =
                    ui.allocate_exact_size(egui::vec2(52., 50.), egui::Sense::hover());
                vector_scope(ui.painter(), rect, value, kind);
                response.on_hover_text(match kind {
                    VectorKind::Velocity => "3D Velocity direction with XZ ground projection",
                    VectorKind::Angular => "3D Spin axis and angular rotation ring",
                });
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.;
                    ui.label(egui::RichText::new(title).size(9.5).strong().color(MUTED));
                    ui.label(
                        egui::RichText::new(readout)
                            .monospace()
                            .strong()
                            .size(12.)
                            .color(color),
                    );
                    let bar_w = ui.available_width().max(32.);
                    let (bar_rect, _) =
                        ui.allocate_exact_size(egui::vec2(bar_w, 5.), egui::Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(bar_rect, 2.5, egui::Color32::from_rgb(26, 36, 49));
                    let fill_w = bar_rect.width() * norm.clamp(0., 1.);
                    if fill_w > 1. {
                        p.rect_filled(
                            egui::Rect::from_min_size(
                                bar_rect.min,
                                egui::vec2(fill_w, bar_rect.height()),
                            ),
                            2.5,
                            color.gamma_multiply(0.85),
                        );
                    }
                });
            });
        });
}

fn speed_sparkline(ui: &mut egui::Ui, samples: &[f32], ref_samples: &[f32], playhead: usize) {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 38.), egui::Sense::hover());
    let p = ui.painter().with_clip_rect(rect);
    p.rect(
        rect,
        4.,
        INSET_BG,
        egui::Stroke::new(1., egui::Color32::from_rgb(31, 42, 56)),
        egui::StrokeKind::Inside,
    );
    let inner = rect.shrink2(egui::vec2(3., 4.));
    let peak = samples
        .iter()
        .chain(ref_samples.iter())
        .copied()
        .filter(|v| v.is_finite())
        .fold(1.0_f32, f32::max);
    let scale_max = (peak * 1.18).max(5.0);

    // Subtle midpoint gridline
    p.hline(
        inner.x_range(),
        inner.center().y,
        egui::Stroke::new(0.7, egui::Color32::from_rgba_unmultiplied(64, 84, 108, 85)),
    );

    let count = samples.len().max(2);
    let map_curve = |vals: &[f32]| -> Vec<egui::Pos2> {
        vals.iter()
            .enumerate()
            .map(|(i, &val)| {
                let t = i as f32 / (count - 1) as f32;
                let x = egui::lerp(inner.x_range(), t);
                let norm = if val.is_finite() {
                    (val / scale_max).clamp(0., 1.)
                } else {
                    0.
                };
                let y = egui::lerp(inner.bottom()..=inner.top(), norm);
                egui::pos2(x, y)
            })
            .collect()
    };

    // Draw Reference Ghost speed curve first if available
    let has_ref = ref_samples.len() == samples.len() && ref_samples.iter().any(|v| v.is_finite());
    if has_ref {
        let ref_pts = map_curve(ref_samples);
        p.add(egui::Shape::line(
            ref_pts,
            egui::Stroke::new(1.3, REF_BLUE.gamma_multiply(0.8)),
        ));
    }

    // Active TAS curve + soft translucent area
    let pts = map_curve(samples);
    let area_fill = ACCENT.gamma_multiply(0.15);
    for seg in pts.windows(2) {
        let a = seg[0];
        let b = seg[1];
        p.add(egui::Shape::convex_polygon(
            vec![
                a,
                b,
                egui::pos2(b.x, inner.bottom()),
                egui::pos2(a.x, inner.bottom()),
            ],
            area_fill,
            egui::Stroke::NONE,
        ));
    }
    p.add(egui::Shape::line(
        pts.clone(),
        egui::Stroke::new(1.5, ACCENT),
    ));

    // Playhead crosshair & dot
    let idx = playhead.min(pts.len() - 1);
    let cur = pts[idx];
    p.vline(
        cur.x,
        inner.y_range(),
        egui::Stroke::new(
            1.,
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 165),
        ),
    );
    p.circle_filled(cur, 4.2, ACCENT.gamma_multiply(0.35));
    p.circle_filled(cur, 2.1, egui::Color32::WHITE);

    // Bottom-right peak badge
    let peak_galley = p.layout_no_wrap(
        format!("max {peak:.1}"),
        egui::FontId::monospace(8.5),
        MUTED,
    );
    let badge_size = peak_galley.size() + egui::vec2(6., 2.);
    let badge_rect = egui::Rect::from_min_size(
        egui::pos2(inner.right() - badge_size.x, inner.bottom() - badge_size.y),
        badge_size,
    );
    p.rect_filled(
        badge_rect,
        2.,
        egui::Color32::from_rgba_unmultiplied(12, 18, 26, 200),
    );
    p.galley(badge_rect.min + egui::vec2(3., 1.), peak_galley, MUTED);

    if has_ref {
        let ref_galley = p.layout_no_wrap("Ref".into(), egui::FontId::monospace(8.5), REF_BLUE);
        let rsize = ref_galley.size() + egui::vec2(6., 2.);
        let rrect =
            egui::Rect::from_min_size(egui::pos2(inner.left(), inner.bottom() - rsize.y), rsize);
        p.rect_filled(
            rrect,
            2.,
            egui::Color32::from_rgba_unmultiplied(12, 18, 26, 200),
        );
        p.galley(rrect.min + egui::vec2(3., 1.), ref_galley, REF_BLUE);
    }

    response.on_hover_text(format!(
        "Speed trace (±120 frames around playhead) · Peak: {peak:.2} u/s"
    ));
}

fn project(v: Vec3) -> egui::Vec2 {
    egui::vec2((v.x - v.z) * 0.75, (v.x + v.z) * 0.34 - v.y * 0.86)
}

fn vector_scope(painter: &egui::Painter, rect: egui::Rect, value: Option<Vec3>, kind: VectorKind) {
    let painter = painter.with_clip_rect(rect);
    let center = rect.center();
    let radius = rect.width().min(rect.height()) * 0.5 - 1.;

    painter.circle(
        center,
        radius,
        egui::Color32::from_rgb(12, 17, 25),
        egui::Stroke::new(1., egui::Color32::from_rgb(38, 52, 68)),
    );
    painter.circle_stroke(
        center,
        radius * 0.56,
        egui::Stroke::new(0.6, egui::Color32::from_rgb(29, 40, 54)),
    );

    let origin = center + egui::vec2(0., 3.);
    let axis_len = radius * 0.76;
    for (i, axis) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
        let end = origin + project(axis * axis_len);
        painter.line_segment(
            [origin, end],
            egui::Stroke::new(0.85, AXES[i].gamma_multiply(0.5)),
        );
    }
    let Some(value) = value.filter(|v| v.is_finite()) else {
        return;
    };
    let direction = value.normalize_or_zero();
    let vec_len = radius * 0.74;
    let tip = origin + project(direction * vec_len);
    match kind {
        VectorKind::Velocity => {
            if direction != Vec3::ZERO {
                let ground = origin + project(Vec3::new(direction.x, 0., direction.z) * vec_len);
                painter.line_segment(
                    [origin, ground],
                    egui::Stroke::new(1., ACCENT.gamma_multiply(0.32)),
                );
                painter.line_segment(
                    [ground, tip],
                    egui::Stroke::new(0.9, AXES[1].gamma_multiply(0.5)),
                );
                painter.line_segment(
                    [origin, tip],
                    egui::Stroke::new(3.6, ACCENT.gamma_multiply(0.2)),
                );
                painter.arrow(origin, tip - origin, egui::Stroke::new(1.8, ACCENT));
            }
            sphere(&painter, origin);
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
            let ring_r = radius * 0.56;
            let points = (0..=24)
                .map(|i| {
                    let angle = i as f32 / 24. * std::f32::consts::TAU * 0.84;
                    origin + project((u * angle.cos() + v * angle.sin()) * ring_r)
                })
                .collect::<Vec<_>>();
            let end = points[24];
            let tangent = end - points[22];
            let color = if direction == Vec3::ZERO {
                AMBER.gamma_multiply(0.2)
            } else {
                AMBER
            };
            if direction != Vec3::ZERO {
                painter.add(egui::Shape::line(
                    points.clone(),
                    egui::Stroke::new(3.4, AMBER.gamma_multiply(0.16)),
                ));
            }
            painter.add(egui::Shape::line(points, egui::Stroke::new(1.6, color)));
            sphere(&painter, origin);
            if direction != Vec3::ZERO {
                painter.arrow(end - tangent, tangent, egui::Stroke::new(1.5, AMBER));
                painter.arrow(origin, tip - origin, egui::Stroke::new(1.3, AMBER));
            }
        }
    }
}

fn sphere(painter: &egui::Painter, center: egui::Pos2) {
    painter.circle_filled(center, 3.2, egui::Color32::from_rgb(182, 195, 205));
    painter.circle_filled(center + egui::vec2(-0.9, -1.0), 1.1, egui::Color32::WHITE);
}

pub(super) fn format_buttons(keys: Buttons) -> String {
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

pub(super) fn keyboard(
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
