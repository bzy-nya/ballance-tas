use crate::*;

pub(crate) fn draw_viewport_hud(root: &mut egui::Ui, g: &Gui, workspace: &Workspace) {
    let viewport = g.viewport();
    if !viewport.is_positive() {
        return;
    }
    let painter = root.painter().with_clip_rect(viewport);

    if workspace.show_contacts_3d {
        draw_contacts_3d_overlay(&painter, g);
    }

    let mode_text = if !g.is_live_view() {
        "Preview · Free Camera"
    } else if g.game_camera {
        "Game Camera"
    } else if g.follow {
        "Ball Camera"
    } else {
        "Free Camera"
    };
    let mut y = viewport.top() + 10.;
    paint_viewport_pill(
        &painter,
        viewport.right() - 10.,
        y,
        mode_text,
        egui::Color32::from_rgba_unmultiplied(13, 18, 26, 180),
        egui::Color32::from_rgba_unmultiplied(70, 90, 112, 130),
        egui::Color32::from_rgb(208, 220, 232),
    );
    y += 28.;

    if let Some(player) = &g.player
        && workspace.editor.can_capture_keys(player)
        && let Some(movie) = &player.movie
    {
        let idx = editor::Editor::frame_index(
            player.seek_target.unwrap_or(player.cursor),
            movie.frames().len(),
        );
        paint_viewport_pill(
            &painter,
            viewport.right() - 10.,
            y,
            &format!("KEY CAPTURE ON · Physical keys edit Frame #{}", idx + 1),
            egui::Color32::from_rgba_unmultiplied(54, 40, 18, 215),
            widgets::AMBER,
            widgets::AMBER,
        );
    }
}

fn draw_contacts_3d_overlay(painter: &egui::Painter, g: &Gui) {
    use ballance_core::observation::ContactFeature;
    let Some(world) = g
        .player
        .as_ref()
        .and_then(|p| p.observation())
        .and_then(|o| o.world.as_ref())
    else {
        return;
    };

    for contact in &world.ball_contacts {
        let Some(p0) = g.project_world_point(contact.point) else {
            continue;
        };
        let (color, feat) = match contact.feature {
            ContactFeature::Face => (egui::Color32::from_rgb(88, 232, 188), "F"),
            ContactFeature::Edge => (egui::Color32::from_rgb(255, 200, 92), "E"),
            ContactFeature::Vertex => (egui::Color32::from_rgb(255, 130, 114), "V"),
            ContactFeature::Polyhedron => (egui::Color32::from_rgb(112, 206, 255), "P"),
        };

        // Normal arrow scaled smoothly by normal impulse, with a minimum readable screen length
        let n_len = 3.2 + (contact.normal_impulse.abs() * 0.4).min(2.8);
        let tip_world = [
            contact.point[0] + contact.normal[0] * n_len,
            contact.point[1] + contact.normal[1] * n_len,
            contact.point[2] + contact.normal[2] * n_len,
        ];

        // Optional subtle tangential friction vector
        let f = contact.friction_impulse;
        let f_mag = (f[0] * f[0] + f[1] * f[1] + f[2] * f[2]).sqrt();
        if f_mag > 0.02 {
            let f_len = 2.0 + (f_mag * 0.45).min(2.4);
            let f_tip_world = [
                contact.point[0] + (f[0] / f_mag) * f_len,
                contact.point[1] + (f[1] / f_mag) * f_len,
                contact.point[2] + (f[2] / f_mag) * f_len,
            ];
            if let Some(pf) = g.project_world_point(f_tip_world) {
                let pf = ensure_min_length(p0, pf, 22.);
                paint_vector_arrow(painter, p0, pf, widgets::PURPLE, 1.8);
            }
        }

        if let Some(p1_raw) = g.project_world_point(tip_world) {
            let p1 = ensure_min_length(p0, p1_raw, 34.);
            paint_vector_arrow(painter, p0, p1, color, 2.3);
            let slope_deg = contact.normal[1].clamp(-1., 1.).acos().to_degrees();
            let dir = (p1 - p0).normalized();
            let label_pos = p1 + dir * 16.;
            paint_micro_tag(
                painter,
                label_pos,
                &format!("{slope_deg:.0}° {feat}"),
                color,
            );
        }

        // Contact point ring + bright core
        painter.circle_filled(
            p0,
            6.5,
            egui::Color32::from_rgba_unmultiplied(10, 14, 20, 170),
        );
        painter.circle_stroke(p0, 5.5, egui::Stroke::new(1.8, color));
        painter.circle_filled(p0, 2.4, egui::Color32::WHITE);
    }

    for impact in &world.ball_impacts {
        let Some(p0) = g.project_world_point(impact.point) else {
            continue;
        };
        let imp_len = 2.2 + (impact.normal_speed * 0.25).min(3.0);
        let tip_world = [
            impact.point[0] + impact.normal[0] * imp_len,
            impact.point[1] + impact.normal[1] * imp_len,
            impact.point[2] + impact.normal[2] * imp_len,
        ];
        if let Some(p1_raw) = g.project_world_point(tip_world) {
            let p1 = ensure_min_length(p0, p1_raw, 40.);
            paint_vector_arrow(painter, p0, p1, widgets::DANGER, 2.8);
            let dir = (p1 - p0).normalized();
            paint_micro_tag(
                painter,
                p1 + dir * 18.,
                &format!("IMP {:.1}", impact.normal_speed),
                widgets::DANGER,
            );
        }
        // Impact burst double-ring
        painter.circle_stroke(
            p0,
            9.5,
            egui::Stroke::new(1.5, widgets::DANGER.gamma_multiply(0.75)),
        );
        painter.circle_stroke(p0, 6.0, egui::Stroke::new(2.0, widgets::DANGER));
        painter.circle_filled(p0, 2.8, egui::Color32::WHITE);
    }
}

fn ensure_min_length(start: egui::Pos2, end: egui::Pos2, min_px: f32) -> egui::Pos2 {
    let delta = end - start;
    let len = delta.length();
    if len > 1.5 && len < min_px {
        start + (delta / len) * min_px
    } else {
        end
    }
}

fn paint_vector_arrow(
    painter: &egui::Painter,
    start: egui::Pos2,
    end: egui::Pos2,
    color: egui::Color32,
    width: f32,
) {
    let delta = end - start;
    let len = delta.length();
    if len < 3. {
        return;
    }
    let dir = delta / len;
    let perp = egui::vec2(-dir.y, dir.x);
    let head_len = (width * 4.2).min(len * 0.45);
    let head_half_w = width * 2.1;
    let shaft_end = end - dir * (head_len * 0.75);

    // Dark outline for high contrast over bright skyboxes & metallic rails
    painter.line_segment(
        [start, shaft_end],
        egui::Stroke::new(
            width + 2.2,
            egui::Color32::from_rgba_unmultiplied(10, 14, 20, 185),
        ),
    );
    painter.line_segment([start, shaft_end], egui::Stroke::new(width, color));

    let tip_pts = vec![
        end,
        end - dir * head_len + perp * head_half_w,
        end - dir * head_len - perp * head_half_w,
    ];
    painter.add(egui::Shape::convex_polygon(
        tip_pts,
        color,
        egui::Stroke::new(1., egui::Color32::from_rgba_unmultiplied(10, 14, 20, 200)),
    ));
}

fn paint_micro_tag(painter: &egui::Painter, center: egui::Pos2, text: &str, color: egui::Color32) {
    let galley = painter.layout_no_wrap(text.to_owned(), egui::FontId::monospace(10.), color);
    let size = galley.size() + egui::vec2(8., 4.);
    let rect = egui::Rect::from_center_size(center, size);
    painter.rect(
        rect,
        3.,
        egui::Color32::from_rgba_unmultiplied(12, 17, 25, 205),
        egui::Stroke::new(1., color.gamma_multiply(0.7)),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.min + egui::vec2(4., 2.), galley, color);
}

fn paint_viewport_pill(
    painter: &egui::Painter,
    right: f32,
    top: f32,
    text: &str,
    bg: egui::Color32,
    border: egui::Color32,
    fg: egui::Color32,
) {
    let galley = painter.layout_no_wrap(text.to_owned(), egui::FontId::proportional(11.5), fg);
    let size = galley.size() + egui::vec2(14., 8.);
    let rect = egui::Rect::from_min_size(egui::pos2(right - size.x, top), size);
    painter.rect(
        rect,
        5.,
        bg,
        egui::Stroke::new(1., border),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.min + egui::vec2(7., 4.), galley, fg);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ballance_tas::tas::Button;

    fn label_position(output: &egui::FullOutput, label: &str) -> egui::Pos2 {
        output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("Missing label {label}"))
    }

    #[test]
    fn studio_draws_the_observation_and_edits_with_its_virtual_keyboard() {
        let ctx = egui::Context::default();
        let mut workspace = Workspace::default();
        let mut g = test_gui();
        workspace.apply(&mut g, Action::NewMovie).unwrap();
        wait_for_replay(&mut g);
        let mut draw = |events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1440., 900.),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| workspace.draw(ui, &mut g, None),
            );
            output.textures_delta.clear();
            output
        };
        draw(vec![]);
        let output = draw(vec![]);
        let key = label_position(&output, "Q");
        assert!(label_position(&output, "Observation").y < key.y);
        assert!(label_position(&output, "Frame").y > key.y);

        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(vec![egui::Event::PointerMoved(key), click(key, true)]);
        draw(vec![click(key, false)]);
        let output = draw(vec![]);
        let apply = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if rect.fill == widgets::ACCENT
                        && (rect.rect.width() - 22.).abs() < 1.
                        && (rect.rect.height() - 21.).abs() < 1. =>
                {
                    Some(rect.rect.center())
                }
                _ => None,
            })
            .expect("active Apply icon button");
        draw(vec![egui::Event::PointerMoved(apply), click(apply, true)]);
        let output = draw(vec![click(apply, false)]);
        let number = label_position(&output, "0");
        draw(vec![egui::Event::PointerMoved(number), click(number, true)]);
        draw(vec![click(number, false)]);
        let keypress = |key, modifiers| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        };
        draw(vec![
            keypress(egui::Key::A, egui::Modifiers::COMMAND),
            egui::Event::Text("1".into()),
        ]);
        draw(vec![keypress(egui::Key::Enter, egui::Modifiers::NONE)]);

        let output = draw(vec![]);
        let track = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::LineSegment { points, stroke } if stroke.width == 3. => Some(*points),
                _ => None,
            })
            .expect("timeline slider track");
        let current_thumb = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Circle(circle) if circle.radius == 5. => Some(circle.center),
                _ => None,
            })
            .expect("timeline slider thumb");
        assert_eq!(current_thumb, track[1]);
        draw(vec![
            egui::Event::PointerMoved(track[1]),
            click(track[1], true),
        ]);
        draw(vec![egui::Event::PointerMoved(track[0])]);
        draw(vec![click(track[0], false)]);

        let player = g.player.as_ref().unwrap();
        let frame = player.movie.as_ref().unwrap().frames()[0];
        assert!(frame.keys.contains(Button::Q));
        assert_eq!(player.seek_target, Some(0));
    }

    #[test]
    fn studio_header_shows_and_resets_reference_offset() {
        let ctx = egui::Context::default();
        let mut workspace = Workspace::default();
        let mut g = test_gui();
        workspace.apply(&mut g, Action::NewMovie).unwrap();
        wait_for_replay(&mut g);

        let movie = Recording::new(vec![ballance_tas::tas::TasFrame {
            delta: ballance_core::physics::DeltaTime::from_hz(120.).unwrap(),
            keys: Default::default(),
        }])
        .unwrap();
        workspace
            .reference
            .set_recording(PathBuf::from("ref_demo.tas"), movie);
        workspace
            .apply(&mut g, Action::SetReferenceOffsetMs(1250.0))
            .unwrap();

        let mut draw = |events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1440., 900.),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| workspace.draw(ui, &mut g, None),
            );
            output.textures_delta.clear();
            output
        };
        draw(vec![]);
        let output = draw(vec![]);
        let title_pos = label_position(&output, "BALLANCE");
        let offset_pos = label_position(&output, "Offset");
        let value_pos = label_position(&output, "+1.250s");
        // Reference Offset lives in the top header bar alongside the title and Ref pill.
        assert!((offset_pos.y - title_pos.y).abs() < 16.);
        assert!((value_pos.y - offset_pos.y).abs() < 10.);
        assert!(offset_pos.x > title_pos.x);

        // Clicking the header reset button ("0") next to Sync zeroes the offset.
        let reset = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text)
                    if text.galley.job.text == "0"
                        && (text.visual_bounding_rect().center().y - offset_pos.y).abs() < 12. =>
                {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("header reset button");
        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(vec![egui::Event::PointerMoved(reset), click(reset, true)]);
        draw(vec![click(reset, false)]);
        assert_eq!(workspace.reference.offset_ms, 0.0);
    }
}
