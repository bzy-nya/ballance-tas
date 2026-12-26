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
            // Pin view and audio controls so they never scroll out of reach.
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
                        .on_hover_text("Follow the original in-game authored camera (1)")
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
                            "Camera locked onto the ball (2 · LMB drag to orbit, scroll to zoom)",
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
                            "Unconstrained free camera (3 · LMB drag to orbit, RMB drag to pan, scroll to zoom)",
                        )
                        .clicked()
                    {
                        g.game_camera = false;
                        g.follow = false;
                    }
                });
                ui.checkbox(&mut g.material_detail, "Material detail")
                    .on_hover_text("Use local roughness, metalness and relief from the level textures");

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("AUDIO").small().strong().color(widgets::MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let muted = g.volume <= 0.001;
                        let mute_label = if muted { "Unmute" } else { "Mute" };
                        if ui
                            .small_button(mute_label)
                            .on_hover_text(if muted {
                                "Restore audio volume (M)"
                            } else {
                                "Mute playback audio (M)"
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

            ui.add_space(6.);
            if let Some(p) = &g.player {
                let selected_custom = workspace.selected_custom_level();
                let selected_stock = workspace.selected_stock_level(p.level);
                // Fixed LEVEL section (never scrolls with Library).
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
                        if g.is_loading() {
                            ui.add(egui::Spinner::new().size(11.));
                        }
                    });
                });
                egui::Grid::new("levels")
                    .num_columns(4)
                    .spacing([6., 6.])
                    .show(ui, |ui| {
                        for level in 1..=13 {
                            let selected = selected_custom.is_none() && selected_stock == level;
                            if ui
                                .add_sized(
                                    [52., 28.],
                                    egui::Button::new(format!("{level:02}")).selected(selected),
                                )
                                .on_hover_text(format!(
                                    "Switch to Level {level:02} (resets playback to frame 0)"
                                ))
                                .clicked()
                                && !selected
                            {
                                actions.push(Action::Playback(PlaybackAction::Level(level)));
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
                    egui::ScrollArea::vertical()
                        .id_salt("custom-levels-scroll")
                        .max_height(84.)
                        .show(ui, |ui| {
                            for (index, custom) in workspace.custom_levels.iter().enumerate() {
                                let active = selected_custom == Some(index);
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
                        });
                }

                ui.add_space(6.);
                ui.separator();

                // Fixed LIBRARY header + import controls + level filter + search bar.
                let entries = workspace.library.entries();
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("LIBRARY")
                            .small()
                            .strong()
                            .color(widgets::MUTED),
                    );
                    ui.label(
                        egui::RichText::new(format!("({})", entries.len()))
                            .small()
                            .color(widgets::MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.;
                        let filter_label = if selected_custom.is_some() {
                            "Map only".to_owned()
                        } else {
                            format!("L{selected_stock:02} only")
                        };
                        let filter_btn =
                            egui::Button::new(egui::RichText::new(filter_label).small())
                                .selected(workspace.filter_current_level);
                        if ui
                            .add(filter_btn)
                            .on_hover_text("Show only recordings matching the selected level")
                            .clicked()
                        {
                            workspace.filter_current_level = !workspace.filter_current_level;
                        }
                        if ui
                            .small_button("+ File")
                            .on_hover_text("Import one or more .tas files into Library")
                            .clicked()
                        {
                            actions.push(Action::ImportLibraryFiles);
                        }
                        if ui
                            .small_button("+ Dir")
                            .on_hover_text("Import a folder and preload its .tas recordings")
                            .clicked()
                        {
                            actions.push(Action::ImportLibraryFolder);
                        }
                    });
                });

                let folders = workspace.library.folders();
                if !folders.is_empty() {
                    ui.add_space(2.);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(4., 4.);
                        for (index, folder) in folders.iter().enumerate() {
                            let label = library::folder_label(folder);
                            egui::Frame::new()
                                .fill(egui::Color32::from_rgb(23, 32, 44))
                                .stroke(egui::Stroke::new(1., widgets::CARD_BORDER))
                                .corner_radius(3.)
                                .inner_margin(egui::Margin::symmetric(5, 1))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 3.;
                                        ui.label(
                                            egui::RichText::new(label)
                                                .small()
                                                .color(egui::Color32::from_rgb(176, 194, 212)),
                                        )
                                        .on_hover_text(folder.display().to_string());
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new("×")
                                                        .small()
                                                        .color(widgets::MUTED),
                                                )
                                                .frame(false),
                                            )
                                            .on_hover_text("Remove folder from Library")
                                            .clicked()
                                        {
                                            actions.push(Action::RemoveLibraryFolder(index));
                                        }
                                    });
                                });
                        }
                    });
                }

                ui.add_space(3.);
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
                ui.add_space(4.);

                // Only the Library recordings list scrolls.
                egui::ScrollArea::vertical()
                    .id_salt("library-scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let query = workspace.library_filter.trim().to_ascii_lowercase();
                        let entries = workspace.library.entries();
                        if entries.is_empty() {
                            ui.label(
                                egui::RichText::new("No recordings")
                                    .small()
                                    .color(widgets::MUTED),
                            );
                            return;
                        }

                        let mut shown = 0usize;
                        for entry in entries {
                            if workspace.filter_current_level {
                                let matches_level = if let Some(idx) = selected_custom
                                    && let Some(custom) = workspace.custom_levels.get(idx)
                                {
                                    entry.matches_custom_level(
                                        &custom.name,
                                        &custom.path,
                                        custom.canonical_dir.as_deref(),
                                    )
                                } else {
                                    entry.level == Some(selected_stock)
                                };
                                if !matches_level {
                                    continue;
                                }
                            }
                            if !query.is_empty()
                                && !entry.name.to_ascii_lowercase().contains(&query)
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
                            let remove_w = if entry.direct_file { 18. } else { 0. };
                            let gap = 4.;
                            let right_controls =
                                ref_w + gap + if entry.direct_file { remove_w + 2. } else { 0. };
                            let rect = egui::Rect::from_min_max(
                                full_rect.min,
                                egui::pos2(
                                    (full_rect.right() - right_controls).max(full_rect.left() + 40.),
                                    full_rect.bottom(),
                                ),
                            );
                            let ref_rect = egui::Rect::from_min_max(
                                egui::pos2(rect.right() + gap, full_rect.top() + 2.),
                                egui::pos2(rect.right() + gap + ref_w, full_rect.bottom() - 2.),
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
                            let right_badge = entry
                                .level
                                .map(|lvl| format!("L{lvl:02}"))
                                .or_else(|| entry.frames.map(format_frame_count));
                            let badge_space = match right_badge.as_deref() {
                                Some(b) if b.len() <= 3 => 28.,
                                Some(_) => 40.,
                                None => 6.,
                            };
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
                            if let Some(badge) = &right_badge {
                                ui.painter().text(
                                    egui::pos2(rect.right() - 4., rect.center().y),
                                    egui::Align2::RIGHT_CENTER,
                                    badge,
                                    egui::FontId::monospace(9.5),
                                    if active {
                                        widgets::ACCENT
                                    } else {
                                        widgets::MUTED
                                    },
                                );
                            }
                            let mut tip = entry.path.display().to_string();
                            if let Some(lvl) = entry.level {
                                tip.push_str(&format!("\nLevel {lvl:02}"));
                            }
                            if let Some(frames) = entry.frames {
                                tip.push_str(&format!(
                                    "{}{frames} frames",
                                    if entry.level.is_some() { " · " } else { "\n" }
                                ));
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

                            if entry.direct_file {
                                let rm_rect = egui::Rect::from_min_max(
                                    egui::pos2(ref_rect.right() + 2., full_rect.top() + 2.),
                                    egui::pos2(full_rect.right(), full_rect.bottom() - 2.),
                                );
                                let rm_resp = ui.interact(
                                    rm_rect,
                                    ui.id().with("lib-rm").with(&entry.path),
                                    egui::Sense::CLICK,
                                );
                                ui.painter().text(
                                    rm_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "×",
                                    egui::FontId::proportional(11.),
                                    if rm_resp.hovered() {
                                        widgets::DANGER
                                    } else {
                                        widgets::MUTED
                                    },
                                );
                                if rm_resp
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .on_hover_text("Remove imported file from Library")
                                    .clicked()
                                {
                                    actions.push(Action::RemoveLibraryFile(entry.path.clone()));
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
                    });
            } else if g.is_loading() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading original assets…");
                });
            }
        });
}

fn format_frame_count(frames: u64) -> String {
    if frames >= 10_000 {
        format!("{:.1}k", frames as f64 / 1000.0)
    } else {
        format!("{frames}f")
    }
}
