use super::{ACCENT, AMBER, AXES, DANGER, INSET_BG, MUTED, PURPLE, REF_BLUE, ROW_ALT, card, charts, pill};
use crate::egui;
use ballance_client::gui::Vec3;
use ballance_core::observation::{BallState, LevelPhase, LevelState};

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

pub(crate) struct TelemetryExtras<'a> {
    pub(crate) delta_ms: f32,
    pub(crate) prev_speed: Option<f32>,
    pub(crate) speed_trace: Option<(&'a [f32], usize)>,
    pub(crate) ref_speed_trace: &'a [f32],
    pub(crate) ref_sample: Option<RefOverlay<'a>>,
}

pub(crate) struct RefOverlay<'a> {
    pub(crate) name: &'a str,
    pub(crate) position: [f32; 3],
    pub(crate) speed: f32,
    pub(crate) offset_ms: f64,
    pub(crate) scanning: bool,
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
pub(crate) fn level_summary(ui: &mut egui::Ui, level: &LevelState, delta_ms: f32) {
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
pub(crate) fn ball(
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
                charts::VectorKind::Velocity,
                speed / 30.,
                ACCENT,
                &format!("{speed:.2}"),
            );
            scope_cell(
                &mut cols[1],
                "SPIN",
                ball.angular_velocity.map(Vec3::from_array),
                charts::VectorKind::Angular,
                omega.unwrap_or(0.) / 25.,
                AMBER,
                &omega.map_or_else(|| "—".into(), |w| format!("{w:.2}")),
            );
        });
        if let Some((slice, playhead)) = extras.speed_trace {
            ui.add_space(4.);
            charts::speed_sparkline(ui, slice, extras.ref_speed_trace, playhead);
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
                    if ref_info.offset_ms.abs() >= 0.05 {
                        ui.label(
                            egui::RichText::new(format!("{:+.3}s", ref_info.offset_ms * 0.001))
                                .size(9.5)
                                .monospace()
                                .color(AMBER),
                        )
                        .on_hover_text(
                            "Active reference time offset (Ref time = Active time + Offset)",
                        );
                    }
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
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(ref_info.name).size(9.5).color(MUTED),
                            )
                            .truncate(),
                        )
                        .on_hover_text(ref_info.name);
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
    kind: charts::VectorKind,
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
                charts::vector_scope(ui.painter(), rect, value, kind);
                response.on_hover_text(match kind {
                    charts::VectorKind::Velocity => "3D Velocity direction with XZ ground projection",
                    charts::VectorKind::Angular => "3D Spin axis and angular rotation ring",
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

