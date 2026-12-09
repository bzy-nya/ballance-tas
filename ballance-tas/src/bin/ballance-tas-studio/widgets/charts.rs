use super::{ACCENT, AMBER, AXES, INSET_BG, MUTED, REF_BLUE};
use crate::egui;
use ballance_client::gui::Vec3;

#[derive(Clone, Copy)]
pub(super) enum VectorKind {
    Velocity,
    Angular,
}


pub(super) fn speed_sparkline(ui: &mut egui::Ui, samples: &[f32], ref_samples: &[f32], playhead: usize) {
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

pub(super) fn vector_scope(painter: &egui::Painter, rect: egui::Rect, value: Option<Vec3>, kind: VectorKind) {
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

