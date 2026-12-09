use crate::*;

pub(super) fn draw_left_sidebar(
    root: &mut egui::Ui,
    g: &mut Gui,
    workspace: &mut Workspace,
    actions: &mut Vec<Action>,
) {
    egui::Panel::left("library")
        .default_size(276.)
        .min_size(230.)
        .resizable(true)
        .show(root, |ui| {
            // Pin camera & audio controls at the bottom so they never scroll out of reach.
            egui::Panel::bottom("studio-controls").show(ui, |ui| {
                ui.add_space(6.);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("CAMERA").small().strong().color(widgets::MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("Reset")
                            .on_hover_text("Switch to Free camera and return to level start (Home)")
                            .clicked()
                        {
                            actions.push(Action::Playback(PlaybackAction::Home));
                        }
                    });
                });
                ui.columns(3, |cols| {
                    let is_game = g.game_camera;
                    let is_orbit = !g.game_camera && g.follow;
                    let is_free = !g.game_camera && !g.follow;
                    if cols[0]
                        .add_sized(
                            [cols[0].available_width(), 24.],
                            egui::Button::new("Game").selected(is_game),
                        )
                        .on_hover_text("Follow the original in-game authored camera")
                        .clicked()
                    {
                        g.game_camera = true;
                    }
                    if cols[1]
                        .add_sized(
                            [cols[1].available_width(), 24.],
                            egui::Button::new("Ball").selected(is_orbit),
                        )
                        .on_hover_text(
                            "Camera locked onto the ball (RMB drag to orbit, scroll to zoom)",
                        )
                        .clicked()
                    {
                        g.game_camera = false;
                        g.follow = true;
                    }
                    if cols[2]
                        .add_sized(
                            [cols[2].available_width(), 24.],
                            egui::Button::new("Free").selected(is_free),
                        )
                        .on_hover_text(
                            "Unconstrained free camera (LMB drag to pan, RMB drag to orbit, scroll to zoom)",
                        )
                        .clicked()
                    {
                        g.game_camera = false;
                        g.follow = false;
                    }
                });

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("AUDIO").small().strong().color(widgets::MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let muted = g.volume <= 0.001;
                        let mute_label = if muted { "Unmute" } else { "Mute" };
                        if ui
                            .small_button(mute_label)
                            .on_hover_text(if muted {
                                "Restore audio volume"
                            } else {
                                "Mute playback audio"
                            })
                            .clicked()
                        {
                            if muted {
                                g.volume = workspace.saved_volume.max(0.5);
                            } else {
                                workspace.saved_volume = g.volume;
                                g.volume = 0.0;
                            }
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = (ui.available_width() - 52.).max(80.);
                    let slider = egui::Slider::new(&mut g.volume, 0.0..=1.0)
                        .custom_formatter(|v, _| format!("{:.0}%", v * 100.));
                    if ui.add(slider).changed() && g.volume > 0.001 {
                        workspace.saved_volume = g.volume;
                    }
                });
                ui.add_space(4.);
            });

            egui::ScrollArea::vertical()
                .id_salt("workspace-scroll")
                .show(ui, |ui| {
                    ui.add_space(6.);
                    if let Some(p) = &g.player {
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("LEVEL")
                                    .small()
                                    .strong()
                                    .color(widgets::MUTED),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(
                                    egui::RichText::new(workspace.active_level_label(p.level))
                                        .small()
                                        .strong()
                                        .color(widgets::ACCENT),
                                );
                            });
                        });
                        egui::Grid::new("levels")
                            .num_columns(4)
                            .spacing([6., 6.])
                            .show(ui, |ui| {
                                for level in 1..=13 {
                                    let selected =
                                        workspace.active_custom_level.is_none() && p.level == level;
                                    if ui
                                        .add_sized(
                                            [52., 28.],
                                            egui::Button::new(format!("{level:02}"))
                                                .selected(selected),
                                        )
                                        .on_hover_text(format!(
                                            "Switch to Level {level:02} (resets playback to frame 0)"
                                        ))
                                        .clicked()
                                        && !selected
                                    {
                                        actions
                                            .push(Action::Playback(PlaybackAction::Level(level)));
                                    }
                                    if level % 4 == 0 {
                                        ui.end_row();
                                    }
                                }
                                let add_tip = if cfg!(feature = "virtools") {
                                    "Add custom user level (.pack or .nmo)"
                                } else {
                                    "Add custom user level (.pack)"
                                };
                                if ui
                                    .add_sized(
                                        [52., 28.],
                                        egui::Button::new(
                                            egui::RichText::new("+")
                                                .size(15.)
                                                .strong()
                                                .color(widgets::ACCENT),
                                        ),
                                    )
                                    .on_hover_text(add_tip)
                                    .clicked()
                                {
                                    actions.push(Action::AddCustomLevel);
                                }
                            });
                        if !workspace.custom_levels.is_empty() {
                            ui.add_space(4.);
                            for (index, custom) in workspace.custom_levels.iter().enumerate() {
                                let active = workspace.active_custom_level == Some(index);
                                ui.horizontal(|ui| {
                                    let row_w = (ui.available_width() - 24.).max(80.);
                                    let (rect, response) = ui.allocate_exact_size(
                                        egui::vec2(row_w, 24.),
                                        egui::Sense::CLICK,
                                    );
                                    let bg = if active {
                                        egui::Color32::from_rgb(24, 72, 74)
                                    } else if response.hovered() {
                                        egui::Color32::from_rgb(31, 42, 56)
                                    } else {
                                        egui::Color32::from_rgb(23, 31, 42)
                                    };
                                    ui.painter().rect_filled(rect, 4., bg);
                                    if active {
                                        ui.painter().rect_stroke(
                                            rect,
                                            4.,
                                            egui::Stroke::new(
                                                1.,
                                                widgets::ACCENT.gamma_multiply(0.65),
                                            ),
                                            egui::StrokeKind::Inside,
                                        );
                                    }
                                    ui.painter().with_clip_rect(rect).text(
                                        egui::pos2(rect.left() + 6., rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        &custom.name,
                                        egui::FontId::proportional(12.),
                                        if active {
                                            widgets::ACCENT
                                        } else {
                                            egui::Color32::from_rgb(208, 220, 232)
                                        },
                                    );
                                    if response
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text(custom.path.display().to_string())
                                        .clicked()
                                        && !active
                                    {
                                        actions.push(Action::SelectCustomLevel(index));
                                    }
                                    if ui
                                        .small_button("×")
                                        .on_hover_text("Remove custom level")
                                        .clicked()
                                    {
                                        actions.push(Action::RemoveCustomLevel(index));
                                    }
                                });
                            }
                        }

                        ui.add_space(6.);
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("LIBRARY")
                                    .small()
                                    .strong()
                                    .color(widgets::MUTED),
                            );
                            ui.label(
                                egui::RichText::new(format!("({})", workspace.library.len()))
                                    .small()
                                    .color(widgets::MUTED),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let label = format!("L{:02} only", p.level);
                                let btn = egui::Button::new(egui::RichText::new(label).small())
                                    .selected(workspace.filter_current_level);
                                if ui
                                    .add(btn)
                                    .on_hover_text("Show only recordings for the current level")
                                    .clicked()
                                {
                                    workspace.filter_current_level =
                                        !workspace.filter_current_level;
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            let clear_space = if workspace.library_filter.is_empty() {
                                0.
                            } else {
                                26.
                            };
                            ui.add(
                                egui::TextEdit::singleline(&mut workspace.library_filter)
                                    .hint_text("Filter recordings…")
                                    .desired_width((ui.available_width() - clear_space).max(80.)),
                            );
                            if !workspace.library_filter.is_empty()
                                && ui
                                    .small_button("×")
                                    .on_hover_text("Clear filter")
                                    .clicked()
                            {
                                workspace.library_filter.clear();
                            }
                        });
                        ui.add_space(3.);

                        let query = workspace.library_filter.trim().to_ascii_lowercase();
                        let mut shown = 0usize;
                        for entry in &workspace.library {
                            if workspace.filter_current_level && entry.level != Some(p.level) {
                                continue;
                            }
                            if !query.is_empty() && !entry.name.to_ascii_lowercase().contains(&query)
                            {
                                continue;
                            }
                            shown += 1;
                            let active = workspace.is_active_library_entry(g, entry);
                            let is_ref = workspace
                                .reference
                                .matches_path(&entry.path, entry.canonical.as_ref());
                            let total_w = ui.available_width();
                            let (full_rect, _) = ui.allocate_exact_size(
                                egui::vec2(total_w, 24.),
                                egui::Sense::hover(),
                            );
                            let ref_w = 30.;
                            let gap = 4.;
                            let rect = egui::Rect::from_min_max(
                                full_rect.min,
                                egui::pos2(
                                    (full_rect.right() - ref_w - gap).max(full_rect.left() + 40.),
                                    full_rect.bottom(),
                                ),
                            );
                            let ref_rect = egui::Rect::from_min_max(
                                egui::pos2(rect.right() + gap, full_rect.top() + 2.),
                                egui::pos2(full_rect.right(), full_rect.bottom() - 2.),
                            );
                            let response = ui.interact(
                                rect,
                                ui.id().with("lib-open").with(&entry.path),
                                egui::Sense::CLICK,
                            );
                            let bg = if active {
                                egui::Color32::from_rgb(24, 72, 74)
                            } else if response.hovered() {
                                egui::Color32::from_rgb(31, 42, 56)
                            } else {
                                egui::Color32::TRANSPARENT
                            };
                            ui.painter().rect_filled(rect, 4., bg);
                            if active {
                                ui.painter().rect_stroke(
                                    rect,
                                    4.,
                                    egui::Stroke::new(1., widgets::ACCENT.gamma_multiply(0.65)),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let name_color = if active {
                                widgets::ACCENT
                            } else {
                                egui::Color32::from_rgb(208, 220, 232)
                            };
                            let badge_space = if entry.level.is_some() { 28. } else { 6. };
                            let name_clip = egui::Rect::from_min_max(
                                rect.min,
                                egui::pos2(
                                    (rect.right() - badge_space).max(rect.left()),
                                    rect.bottom(),
                                ),
                            );
                            ui.painter().with_clip_rect(name_clip).text(
                                egui::pos2(rect.left() + 6., rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                &entry.name,
                                egui::FontId::proportional(11.5),
                                name_color,
                            );
                            if let Some(lvl) = entry.level {
                                ui.painter().text(
                                    egui::pos2(rect.right() - 4., rect.center().y),
                                    egui::Align2::RIGHT_CENTER,
                                    format!("L{lvl:02}"),
                                    egui::FontId::monospace(10.),
                                    if active {
                                        widgets::ACCENT
                                    } else {
                                        widgets::MUTED
                                    },
                                );
                            }
                            let mut tip = entry.name.clone();
                            if let Some(lvl) = entry.level {
                                tip.push_str(&format!("\nLevel {lvl:02}"));
                            }
                            if let Some(frames) = entry.frames {
                                tip.push_str(&format!(" · {frames} frames"));
                            }
                            if let Some(hz) = entry.frame_rate {
                                tip.push_str(&format!(" · {hz} Hz"));
                            }
                            if !entry.authors.is_empty() {
                                tip.push_str(&format!("\nBy {}", entry.authors.join(", ")));
                            }
                            if response
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(tip)
                                .clicked()
                            {
                                actions.push(Action::Open(entry.path.clone()));
                            }

                            let ref_resp = ui.interact(
                                ref_rect,
                                ui.id().with("lib-ref").with(&entry.path),
                                egui::Sense::CLICK,
                            );
                            let (ref_fill, ref_stroke, ref_fg) = if is_ref {
                                (
                                    widgets::REF_BLUE,
                                    widgets::REF_BLUE,
                                    egui::Color32::from_rgb(12, 22, 34),
                                )
                            } else if ref_resp.hovered() {
                                (
                                    egui::Color32::from_rgb(33, 52, 74),
                                    widgets::REF_BLUE.gamma_multiply(0.8),
                                    widgets::REF_BLUE,
                                )
                            } else {
                                (
                                    egui::Color32::from_rgb(24, 33, 45),
                                    egui::Color32::from_rgb(44, 58, 74),
                                    widgets::MUTED,
                                )
                            };
                            ui.painter().rect(
                                ref_rect,
                                3.,
                                ref_fill,
                                egui::Stroke::new(1., ref_stroke),
                                egui::StrokeKind::Inside,
                            );
                            ui.painter().text(
                                ref_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "Ref",
                                egui::FontId::proportional(10.),
                                ref_fg,
                            );
                            if ref_resp
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(if is_ref {
                                    "Active reference ghost · Click to clear"
                                } else {
                                    "Play as translucent reference ghost"
                                })
                                .clicked()
                            {
                                if is_ref {
                                    actions.push(Action::ClearReference);
                                } else {
                                    actions.push(Action::SetReference(entry.path.clone()));
                                }
                            }
                        }
                        if shown == 0 {
                            ui.label(
                                egui::RichText::new("No matching recordings")
                                    .small()
                                    .color(widgets::MUTED),
                            );
                        }
                    } else if g.is_loading() {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Loading original assets…");
                        });
                    }
                });
        });
}

