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

pub(crate) fn draw_drop_overlay(root: &mut egui::Ui, _g: &Gui, workspace: &Workspace) {
    let Some((_, classified)) = workspace.hovered_preview.as_ref() else {
        return;
    };
    let shift_held = root.input(|i| i.modifiers.shift);
    let plan = drop::plan_drop(classified, workspace.gameplay_runtime, shift_held);
    let screen = root.ctx().viewport_rect();
    let accent = match &plan {
        Ok(plan) if plan.movie.is_none() && plan.level.is_none() && plan.reference.is_some() => {
            widgets::REF_BLUE
        }
        Ok(plan) if plan.level.is_some() => widgets::AMBER,
        Ok(_) => widgets::ACCENT,
        Err(_) => widgets::DANGER,
    };

    let bg_painter = root.ctx().layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("file-drop-scrim"),
    ));
    bg_painter.rect_filled(
        screen,
        0.,
        egui::Color32::from_rgba_unmultiplied(8, 12, 18, 175),
    );
    bg_painter.rect_stroke(
        screen.shrink(12.),
        10.,
        egui::Stroke::new(2., accent.gamma_multiply(0.85)),
        egui::StrokeKind::Inside,
    );

    egui::Area::new(egui::Id::new("file-drop-card"))
        .order(egui::Order::Foreground)
        .interactable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(root.ctx(), |ui| {
            egui::Frame::new()
                .fill(widgets::CARD_BG)
                .stroke(egui::Stroke::new(1.5, accent))
                .corner_radius(10.)
                .inner_margin(egui::Margin::symmetric(22, 16))
                .show(ui, |ui| {
                    ui.set_min_width(340.);
                    ui.set_max_width(540.);
                    ui.vertical_centered(|ui| {
                        let title = match &plan {
                            Ok(plan) => plan.summary(),
                            Err(_) => "Cannot open dropped file",
                        };
                        ui.label(
                            egui::RichText::new(title)
                                .size(16.)
                                .strong()
                                .color(accent),
                        );
                    });
                    ui.add_space(10.);

                    let ref_path = plan.as_ref().ok().and_then(|p| p.reference.as_ref());
                    for item in classified.iter().take(5) {
                        let is_ref = ref_path == Some(&item.path);
                        let (tag, supported) = item.kind.badge(is_ref);
                        let (tag_bg, tag_fg) = if !supported {
                            (egui::Color32::from_rgb(76, 30, 30), widgets::DANGER)
                        } else if is_ref {
                            (egui::Color32::from_rgb(20, 42, 64), widgets::REF_BLUE)
                        } else if matches!(
                            item.kind,
                            drop::FileKind::LevelPack | drop::FileKind::VirtoolsLevel
                        ) {
                            (egui::Color32::from_rgb(64, 48, 22), widgets::AMBER)
                        } else {
                            (egui::Color32::from_rgb(24, 62, 64), widgets::ACCENT)
                        };
                        ui.horizontal(|ui| {
                            widgets::pill(ui, tag, tag_bg, tag_fg);
                            ui.label(
                                egui::RichText::new(drop::display_name(&item.path))
                                    .monospace()
                                    .color(egui::Color32::from_rgb(220, 230, 240)),
                            );
                        });
                    }
                    if classified.len() > 5 {
                        ui.label(
                            egui::RichText::new(format!("… and {} more", classified.len() - 5))
                                .small()
                                .color(widgets::MUTED),
                        );
                    }

                    ui.add_space(8.);
                    match &plan {
                        Ok(plan)
                            if plan.level.is_none()
                                && plan.movie.is_some()
                                && plan.reference.is_none() =>
                        {
                            ui.label(
                                egui::RichText::new(
                                    "Hold Shift while dropping to load as Reference ghost, or drop two .tas files together",
                                )
                                .small()
                                .color(widgets::MUTED),
                            );
                        }
                        Err(reason) => {
                            ui.label(
                                egui::RichText::new(reason)
                                    .small()
                                    .color(widgets::DANGER),
                            );
                        }
                        _ => {}
                    }
                });
        });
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
        assert!(label_position(&output, "OBSERVATION").y < key.y);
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
        // Match the real desktop theme's button padding so height parity is verified faithfully.
        let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
        style.spacing.button_padding = egui::vec2(8., 4.);
        ctx.set_style_of(egui::Theme::Dark, style);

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
        let level_pos = label_position(&output, "Level 01");
        let ref_pos = label_position(&output, "Ref: ref_demo.tas");
        let offset_pos = label_position(&output, "Offset");
        let value_pos = label_position(&output, "+1.250s");
        // Reference Offset lives in the top header bar alongside the title and Ref pill.
        assert!((offset_pos.y - title_pos.y).abs() < 16.);
        assert!((value_pos.y - offset_pos.y).abs() < 10.);
        assert!(offset_pos.x > title_pos.x);

        let enclosing_badge_rect = |pos: egui::Pos2, fill: egui::Color32| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect)
                        if rect.fill == fill && rect.rect.contains(pos) =>
                    {
                        Some(rect.rect)
                    }
                    _ => None,
                })
                .expect("header badge frame rect")
        };
        let level_rect = enclosing_badge_rect(level_pos, egui::Color32::from_rgb(24, 62, 64));
        let ref_rect = enclosing_badge_rect(ref_pos, egui::Color32::from_rgb(20, 42, 64));
        let offset_rect = enclosing_badge_rect(offset_pos, egui::Color32::from_rgb(42, 34, 22));
        assert!(
            (offset_rect.height() - ref_rect.height()).abs() < 0.5,
            "Offset bar height ({}) must match Ref badge height ({})",
            offset_rect.height(),
            ref_rect.height()
        );
        assert!(
            (offset_rect.height() - level_rect.height()).abs() < 0.5,
            "Offset bar height ({}) must match Level badge height ({})",
            offset_rect.height(),
            level_rect.height()
        );

        // Clicking the header "Reset" button next to Sync zeroes the offset.
        let reset = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text)
                    if text.galley.job.text == "Reset"
                        && (text.visual_bounding_rect().center().y - offset_pos.y).abs() < 12. =>
                {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("header Reset button");
        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(vec![egui::Event::PointerMoved(reset), click(reset, true)]);
        draw(vec![click(reset, false)]);

        // After resetting to 0, Offset bar keeps the exact same height as Ref and Level badges.
        let output = draw(vec![]);
        assert_eq!(workspace.reference.offset_ms, 0.0);
        let offset_pos_zero = label_position(&output, "Offset");
        let ref_pos_zero = label_position(&output, "Ref: ref_demo.tas");
        let find_rect = |pos: egui::Pos2, fill: egui::Color32| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect) if rect.fill == fill && rect.rect.contains(pos) => {
                        Some(rect.rect)
                    }
                    _ => None,
                })
                .expect("header badge rect after reset")
        };
        let ref_rect_zero = find_rect(ref_pos_zero, egui::Color32::from_rgb(20, 42, 64));
        let offset_rect_zero = find_rect(offset_pos_zero, egui::Color32::from_rgb(20, 42, 64));
        assert!(
            (offset_rect_zero.height() - ref_rect_zero.height()).abs() < 0.5,
            "Zero-offset bar height ({}) must match Ref badge height ({})",
            offset_rect_zero.height(),
            ref_rect_zero.height()
        );
    }

    #[test]
    fn scrolling_library_keeps_level_section_pinned() {
        let ctx = egui::Context::default();
        let mut workspace = Workspace::default();
        let mut g = test_gui();
        let dir = tempfile::tempdir().unwrap();
        let sample = Recording::new(vec![ballance_tas::tas::TasFrame {
            delta: ballance_core::physics::DeltaTime::from_hz(120.).unwrap(),
            keys: Default::default(),
        }])
        .unwrap()
        .encode()
        .unwrap();
        for i in 0..40 {
            std::fs::write(dir.path().join(format!("run_{i:02}.tas")), &sample).unwrap();
        }
        workspace.library.import_folder(dir.path().to_path_buf());

        let mut draw = |events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1440., 720.),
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
        let before = draw(vec![]);
        let level_before = label_position(&before, "LEVEL");
        let l01_before = label_position(&before, "01");
        let first_item_before = label_position(&before, "run_00.tas");
        assert!(first_item_before.y > l01_before.y);

        // Scroll downward with the pointer positioned inside the Library list.
        draw(vec![
            egui::Event::PointerMoved(first_item_before),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0., -180.),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        let after = draw(vec![]);
        let level_after = label_position(&after, "LEVEL");
        let l01_after = label_position(&after, "01");
        let first_item_after = label_position(&after, "run_00.tas");

        assert!(
            (level_after.y - level_before.y).abs() < 0.5,
            "LEVEL header moved when scrolling Library: {} -> {}",
            level_before.y,
            level_after.y
        );
        assert!(
            (l01_after.y - l01_before.y).abs() < 0.5,
            "Level button moved when scrolling Library: {} -> {}",
            l01_before.y,
            l01_after.y
        );
        assert!(
            first_item_after.y < first_item_before.y - 20.,
            "Library list did not scroll: {} -> {}",
            first_item_before.y,
            first_item_after.y
        );
    }

    #[test]
    fn library_level_filter_empty_state_and_non_refreshing_level_switch() {
        let ctx = egui::Context::default();
        let mut workspace = Workspace::default();
        workspace.loaded_level = Some(1);
        workspace.gameplay_runtime = GameplayRuntime::Rules;
        let mut g = test_gui();

        let has_label = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::Text(text) => text.galley.job.text == label,
                _ => false,
            })
        };
        let draw = |workspace: &mut Workspace, g: &mut Gui| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1440., 800.),
                    )),
                    ..Default::default()
                },
                |ui| workspace.draw(ui, g, None),
            );
            output.textures_delta.clear();
            output
        };

        // Empty Library omits Clear, Refresh, and inline Import buttons.
        let empty = draw(&mut workspace, &mut g);
        assert!(!has_label(&empty, "Clear"));
        assert!(!has_label(&empty, "↻"));
        assert!(!has_label(&empty, "Import Folder…"));
        assert!(!has_label(&empty, "Import .tas…"));
        assert!(has_label(&empty, "L01 only"));

        // Import recordings for Level 1 and Level 2 and enable the level filter.
        let dir = tempfile::tempdir().unwrap();
        let sample = Recording::new(vec![ballance_tas::tas::TasFrame {
            delta: ballance_core::physics::DeltaTime::from_hz(120.).unwrap(),
            keys: Default::default(),
        }])
        .unwrap()
        .encode()
        .unwrap();
        std::fs::write(dir.path().join("HS01_run.tas"), &sample).unwrap();
        std::fs::write(dir.path().join("SR02_run.tas"), &sample).unwrap();
        workspace.library.import_folder(dir.path().to_path_buf());
        workspace.filter_current_level = true;

        let lvl1 = draw(&mut workspace, &mut g);
        assert!(has_label(&lvl1, "HS01_run.tas"));
        assert!(!has_label(&lvl1, "SR02_run.tas"));

        // Switching to Level 2 starts background pack loading with keep_scene=true,
        // keeping the entire UI intact (no full UI refresh / no "Loading original assets…").
        workspace
            .apply(&mut g, Action::Playback(PlaybackAction::Level(2)))
            .unwrap();
        assert!(g.player.is_some());
        let lvl2 = draw(&mut workspace, &mut g);
        assert!(!has_label(&lvl2, "Loading original assets…"));
        assert!(!has_label(&lvl2, "Loading assets…"));
        assert!(has_label(&lvl2, "LEVEL"));
        assert!(has_label(&lvl2, "L02 only"));
        assert!(has_label(&lvl2, "SR02_run.tas"));
        assert!(!has_label(&lvl2, "HS01_run.tas"));
    }

    #[test]
    fn stepping_right_keeps_paused_and_input_steady_and_observation_header_matches_sections() {
        let ctx = egui::Context::default();
        let mut workspace = Workspace::default();
        let mut g = test_gui();
        let frames = vec![
            ballance_tas::tas::TasFrame {
                delta: ballance_core::physics::DeltaTime::from_hz(120.).unwrap(),
                keys: Default::default(),
            };
            10
        ];
        g.open_recording(Recording::new(frames).unwrap(), None)
            .unwrap();
        wait_for_replay(&mut g);

        // Step once and wait so simulation is active and paused at frame 1 (not at End).
        workspace
            .apply(&mut g, Action::Playback(PlaybackAction::Step))
            .unwrap();
        wait_for_replay(&mut g);

        let draw = |workspace: &mut Workspace, g: &mut Gui| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1440., 900.),
                    )),
                    ..Default::default()
                },
                |ui| workspace.draw(ui, g, None),
            );
            output.textures_delta.clear();
            output
        };
        let has_label = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::Text(text) => text.galley.job.text == label,
                _ => false,
            })
        };
        let label_style = |output: &egui::FullOutput, label: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => {
                        let fmt = &text.galley.job.sections.first()?.format;
                        Some((fmt.font_id.size, fmt.color))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing label {label}"))
        };

        let steady = draw(&mut workspace, &mut g);
        assert!(has_label(&steady, "Paused"));
        let blank_style_before = label_style(&steady, "+ Blank");
        // OBSERVATION header font size and color must match INPUT / LEVEL / LIBRARY.
        assert_eq!(
            label_style(&steady, "OBSERVATION"),
            label_style(&steady, "INPUT")
        );
        assert_eq!(
            label_style(&steady, "OBSERVATION"),
            label_style(&steady, "LEVEL")
        );

        // Simulate pressing ArrowRight: transport_pending becomes true immediately.
        // Status must stay "Paused" (no flash to "Updating…") and Input panel must stay enabled (not dimmed).
        g.player.as_mut().unwrap().transport_pending = true;
        let stepping = draw(&mut workspace, &mut g);
        assert!(has_label(&stepping, "Paused"));
        assert!(!has_label(&stepping, "Updating…"));
        assert!(!has_label(&stepping, "Seeking…"));
        assert_eq!(label_style(&stepping, "+ Blank"), blank_style_before);

        // If a seek/update genuinely exceeds BUSY_INDICATOR_DELAY, the busy indicator appears.
        workspace.busy_since = Some(std::time::Instant::now() - BUSY_INDICATOR_DELAY - Duration::from_millis(20));
        let stalled = draw(&mut workspace, &mut g);
        assert!(has_label(&stalled, "Updating…"));
        assert!(!has_label(&stalled, "Paused"));
    }
}
