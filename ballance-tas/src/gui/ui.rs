use super::*;

pub(super) fn draw_studio_panels(
    root: &mut egui::Ui,
    g: &mut Gui,
    workspace: &mut Workspace,
    adapter: Option<&RenderAdapterInfo>,
    actions: &mut Vec<Action>,
) {
    draw_header(root, g, workspace, adapter, actions);
    draw_transport(root, g, workspace, actions);
    draw_left_sidebar(root, g, workspace, actions);
    draw_right_inspector(root, g, workspace, actions);
}

fn draw_header(
    root: &mut egui::Ui,
    g: &Gui,
    workspace: &Workspace,
    adapter: Option<&RenderAdapterInfo>,
    actions: &mut Vec<Action>,
) {
    egui::Panel::top("header").show(root, |ui| {
        ui.add_space(5.);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("BALLANCE")
                    .size(21.)
                    .strong()
                    .color(widgets::ACCENT),
            );
            ui.label(
                egui::RichText::new("TAS STUDIO")
                    .size(12.5)
                    .color(widgets::MUTED),
            );
            ui.separator();

            let ready = g.player.is_some();
            let has_movie = g.player.as_ref().is_some_and(|p| p.movie.is_some());
            let has_changes = workspace.editor.has_changes();

            if ui
                .add_enabled(ready, egui::Button::new("New"))
                .on_hover_text("Create a new empty 1-frame TAS recording")
                .clicked()
            {
                actions.push(Action::NewMovie);
            }
            if ui
                .add_enabled(ready, egui::Button::new("Open…"))
                .on_hover_text("Open a .tas recording from disk")
                .clicked()
            {
                actions.push(Action::Movie);
            }
            ui.add_enabled_ui(has_movie, |ui| {
                let save_btn = if has_changes {
                    egui::Button::new(egui::RichText::new("Save").strong().color(widgets::AMBER))
                        .stroke(egui::Stroke::new(1., widgets::AMBER))
                } else {
                    egui::Button::new("Save")
                };
                if ui
                    .add(save_btn)
                    .on_hover_text("Save current recording (Cmd/Ctrl+S)")
                    .clicked()
                {
                    actions.push(Action::SaveMovie { save_as: false });
                }
                if ui
                    .button("Save As…")
                    .on_hover_text("Save recording to a new .tas file (Cmd/Ctrl+Shift+S)")
                    .clicked()
                {
                    actions.push(Action::SaveMovie { save_as: true });
                }
            });

            ui.separator();
            if let Some(p) = &g.player {
                if p.movie.is_some() {
                    let doc_name = g
                        .movie_path
                        .as_ref()
                        .and_then(|path| path.file_name())
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Untitled.tas".into());
                    let label = ui.label(egui::RichText::new(doc_name).strong());
                    if let Some(path) = &g.movie_path {
                        label.on_hover_text(path.display().to_string());
                    }
                    if has_changes {
                        widgets::pill(
                            ui,
                            "Unsaved",
                            egui::Color32::from_rgb(72, 54, 24),
                            widgets::AMBER,
                        );
                    }
                } else {
                    ui.label(egui::RichText::new("No recording").color(widgets::MUTED));
                }
                widgets::pill(
                    ui,
                    &workspace.active_level_label(p.level),
                    egui::Color32::from_rgb(24, 62, 64),
                    widgets::ACCENT,
                );
                if workspace.reference.is_active() {
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(20, 42, 64))
                        .stroke(egui::Stroke::new(1., widgets::REF_BLUE.gamma_multiply(0.65)))
                        .corner_radius(4.)
                        .inner_margin(egui::Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.;
                                if workspace.reference.is_scanning() {
                                    ui.spinner();
                                }
                                ui.label(
                                    egui::RichText::new(format!("Ref: {}", workspace.reference.name))
                                        .small()
                                        .strong()
                                        .color(widgets::REF_BLUE),
                                )
                                .on_hover_text(
                                    "Translucent ghost ball synced by elapsed time to this reference TAS",
                                );
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("×")
                                                .small()
                                                .color(widgets::REF_BLUE),
                                        )
                                        .frame(false),
                                    )
                                    .on_hover_text("Clear reference ghost")
                                    .clicked()
                                {
                                    actions.push(Action::ClearReference);
                                }
                            });
                        });
                } else if ui
                    .button(egui::RichText::new("+ Ref…").small().color(widgets::REF_BLUE))
                    .on_hover_text("Load another .tas recording as a translucent reference ghost")
                    .clicked()
                {
                    actions.push(Action::PickReference);
                }
            } else if g.is_loading() {
                ui.spinner();
                ui.label(egui::RichText::new("Loading assets…").color(widgets::MUTED));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let gpu_label = if let Some(a) = adapter {
                    format!("{:?} · {}", a.backend, a.name)
                } else {
                    "Vulkan".into()
                };
                ui.label(egui::RichText::new(gpu_label).small().color(widgets::MUTED));
            });
        });
        ui.add_space(5.);
    });
}

fn draw_transport(
    root: &mut egui::Ui,
    g: &Gui,
    workspace: &mut Workspace,
    actions: &mut Vec<Action>,
) {
    egui::Panel::bottom("transport")
        .default_size(84.)
        .show(root, |ui| {
            ui.add_space(5.);
            let Some(p) = &g.player else { return };
            let count = p.movie.as_ref().map_or(0, |movie| movie.frames().len());
            let cursor = p.seek_target.unwrap_or(p.cursor);
            let has_movie = count != 0;

            ui.horizontal_wrapped(|ui| {
                if widgets::transport_icon_button(
                    ui,
                    widgets::TransportIcon::Restart,
                    has_movie,
                    false,
                    egui::vec2(28., 25.),
                    "Restart simulation paused at frame 0",
                )
                .clicked()
                {
                    actions.push(Action::Playback(PlaybackAction::Restart));
                }
                if widgets::transport_icon_button(
                    ui,
                    widgets::TransportIcon::StepBack,
                    has_movie && cursor > 0,
                    false,
                    egui::vec2(28., 25.),
                    "Step back 1 frame (,)",
                )
                .clicked()
                {
                    actions.push(Action::Playback(PlaybackAction::Seek(
                        cursor.saturating_sub(1),
                    )));
                }
                let play_tooltip = if workspace.editor.key_capture {
                    "Play / Pause (F5; Space is captured by Input Editor)"
                } else {
                    "Play / Pause (Space or F5)"
                };
                if widgets::transport_icon_button(
                    ui,
                    if p.playing {
                        widgets::TransportIcon::Pause
                    } else {
                        widgets::TransportIcon::Play
                    },
                    has_movie,
                    p.playing,
                    egui::vec2(34., 25.),
                    play_tooltip,
                )
                .clicked()
                {
                    actions.push(Action::Playback(if p.playing {
                        PlaybackAction::Pause
                    } else {
                        PlaybackAction::Start
                    }));
                }
                if widgets::transport_icon_button(
                    ui,
                    widgets::TransportIcon::StepForward,
                    has_movie,
                    false,
                    egui::vec2(28., 25.),
                    "Step forward 1 frame (F7 or .)",
                )
                .clicked()
                {
                    actions.push(Action::Playback(PlaybackAction::Step));
                }

                let prev_cp = workspace.timeline.prev_checkpoint(cursor);
                let next_cp = workspace.timeline.next_checkpoint(cursor);
                ui.separator();
                let prev_tip = match prev_cp {
                    Some(frame) => format!("Jump to previous checkpoint (Frame {frame})"),
                    None => "No previous checkpoint".into(),
                };
                if widgets::transport_icon_button(
                    ui,
                    widgets::TransportIcon::PrevCheckpoint,
                    prev_cp.is_some(),
                    false,
                    egui::vec2(28., 25.),
                    &prev_tip,
                )
                .clicked()
                    && let Some(frame) = prev_cp
                {
                    actions.push(Action::Playback(PlaybackAction::Seek(frame)));
                }
                let next_tip = match next_cp {
                    Some(frame) => format!("Jump to next checkpoint (Frame {frame})"),
                    None => "No next checkpoint".into(),
                };
                if widgets::transport_icon_button(
                    ui,
                    widgets::TransportIcon::NextCheckpoint,
                    next_cp.is_some(),
                    false,
                    egui::vec2(28., 25.),
                    &next_tip,
                )
                .clicked()
                    && let Some(frame) = next_cp
                {
                    actions.push(Action::Playback(PlaybackAction::Seek(frame)));
                }

                ui.separator();
                if let Some(next_speed) = widgets::speed_slider(ui, p.speed) {
                    actions.push(Action::Speed(next_speed));
                }

                ui.separator();
                if let Some(target) = workspace.timeline.frame_field(ui, cursor, count) {
                    actions.push(Action::Playback(PlaybackAction::Seek(target)));
                }
                if has_movie {
                    let displayed = workspace.timeline.displayed_frame(cursor);
                    let cur_time =
                        timeline::format_time_ms(workspace.timeline.time_ms_at(displayed));
                    let total_time = timeline::format_time_ms(workspace.timeline.total_ms());
                    ui.label(egui::RichText::new("·").color(widgets::MUTED));
                    ui.label(
                        egui::RichText::new(format!("{cur_time} / {total_time}"))
                            .small()
                            .monospace()
                            .color(widgets::MUTED),
                    );
                }

                ui.separator();
                let (status_color, status_text) = if p.error.is_some() {
                    (widgets::DANGER, "Stopped")
                } else if p.starting {
                    (widgets::AMBER, "Starting…")
                } else if p.seek_target.is_some() {
                    (widgets::AMBER, "Seeking…")
                } else if p.transport_pending {
                    (widgets::AMBER, "Updating…")
                } else if p.ended() {
                    (widgets::MUTED, "End")
                } else if p.playing {
                    (widgets::ACCENT, "Playing")
                } else if p.has_simulation() {
                    (egui::Color32::from_rgb(132, 166, 232), "Paused")
                } else {
                    (widgets::MUTED, "Ready")
                };
                if p.starting || p.seek_target.is_some() {
                    ui.spinner();
                } else {
                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(7., 7.), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(dot_rect.center(), 3.5, status_color);
                }
                ui.label(egui::RichText::new(status_text).color(status_color));

                if has_movie {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        timeline::legend(ui);
                    });
                }
            });

            if let Some(movie) = &p.movie {
                if let Some(target) = workspace.timeline.draw(ui, movie.frames(), cursor) {
                    actions.push(Action::Playback(PlaybackAction::Seek(target)));
                }
            } else {
                let (rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 36.),
                    egui::Sense::hover(),
                );
                ui.painter()
                    .rect_filled(rect, 4., egui::Color32::from_rgb(20, 27, 37));
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Open a recording from the Library or click New to start",
                    egui::FontId::proportional(12.),
                    widgets::MUTED,
                );
            }
        });
}

fn draw_left_sidebar(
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

fn draw_right_inspector(
    root: &mut egui::Ui,
    g: &Gui,
    workspace: &mut Workspace,
    actions: &mut Vec<Action>,
) {
    egui::Panel::right("inspector")
        .default_size(294.)
        .min_size(268.)
        .resizable(true)
        .show(root, |ui| {
            egui::Panel::bottom("input-monitor").show(ui, |ui| {
                ui.add_space(6.);
                let has_movie = g.player.as_ref().is_some_and(|p| p.movie.is_some());
                let is_playing = g.player.as_ref().is_some_and(|p| p.playing);
                let can_edit = g
                    .player
                    .as_ref()
                    .is_some_and(|p| workspace.editor.can_edit(p));
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("INPUT").small().strong().color(widgets::MUTED));
                    if let Some(player) = &g.player
                        && let Some(movie) = &player.movie
                    {
                        let cursor = player.seek_target.unwrap_or(player.cursor);
                        let target_idx = editor::Editor::frame_index(cursor, movie.frames().len());
                        let badge = if is_playing {
                            format!("Live · #{}", target_idx + 1)
                        } else if cursor == 0 {
                            "Frame #1 (start)".into()
                        } else {
                            format!("Frame #{}", target_idx + 1)
                        };
                        ui.label(
                            egui::RichText::new(badge)
                                .small()
                                .monospace()
                                .color(if workspace.editor.has_draft() {
                                    widgets::AMBER
                                } else {
                                    widgets::ACCENT
                                }),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.;
                        let armed = workspace.editor.key_capture;
                        let cap_btn = if armed {
                            egui::Button::new(
                                egui::RichText::new("Capture ON")
                                    .small()
                                    .strong()
                                    .color(egui::Color32::from_rgb(24, 18, 8)),
                            )
                            .fill(widgets::AMBER)
                        } else {
                            egui::Button::new(egui::RichText::new("Capture").small())
                        };
                        let resp = ui
                            .add_enabled(has_movie, cap_btn)
                            .on_hover_text(if armed {
                                "Physical keys edit buttons on this frame (Space/Arrows captured). Click to turn off."
                            } else {
                                "Enable physical keyboard capture to toggle buttons on the selected frame while paused."
                            });
                        if resp.clicked() {
                            resp.surrender_focus();
                            actions.push(Action::SetKeyCapture(!armed));
                        }
                        if has_movie && !is_playing {
                            let has_draft = workspace.editor.has_draft();
                            if widgets::transport_icon_button(
                                ui,
                                widgets::TransportIcon::Revert,
                                can_edit && has_draft,
                                false,
                                egui::vec2(22., 21.),
                                "Revert unapplied edits on this frame",
                            )
                            .clicked()
                            {
                                workspace.editor.discard_draft();
                            }
                            if widgets::transport_icon_button(
                                ui,
                                widgets::TransportIcon::Apply,
                                can_edit && has_draft,
                                can_edit && has_draft,
                                egui::vec2(22., 21.),
                                "Apply pending edits and rebuild replay (also applied on Step / Play / Save)",
                            )
                            .clicked()
                            {
                                actions.push(Action::Edit(editor::Edit::Apply));
                            }
                        }
                    });
                });

                if let Some(player) = &g.player
                    && let Some(movie) = &player.movie
                    && !player.playing
                {
                    let cursor = player.seek_target.unwrap_or(player.cursor);
                    let had_draft = workspace.editor.has_draft();
                    workspace
                        .editor
                        .draw(ui, movie, cursor, can_edit, actions);
                    if had_draft != workspace.editor.has_draft() {
                        ui.ctx().request_repaint();
                    }
                } else {
                    let keyboard = g
                        .player
                        .as_ref()
                        .and_then(|p| p.observation())
                        .and_then(|o| o.input.as_ref())
                        .map(|input| &input.keyboard);
                    widgets::keyboard(ui, keyboard, None, None);
                    ui.add_space(2.);
                    ui.label(
                        egui::RichText::new(if is_playing {
                            "Live input monitor · Pause to edit frames"
                        } else {
                            "Open or create a TAS recording to edit inputs"
                        })
                        .small()
                        .color(widgets::MUTED),
                    );
                }
                ui.add_space(4.);
            });

            egui::ScrollArea::vertical()
                .id_salt("observation-scroll")
                .show(ui, |ui| {
                    ui.add_space(4.);
                    ui.spacing_mut().item_spacing.y = 4.;
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Observation").size(14.).strong());
                        if let Some(world) = g
                            .player
                            .as_ref()
                            .and_then(|p| p.observation())
                            .and_then(|o| o.world.as_ref())
                        {
                            let n_contacts = world.ball_contacts.len();
                            let n_impacts = world.ball_impacts.len();
                            if n_impacts > 0 {
                                widgets::pill(
                                    ui,
                                    &format!("IMP {n_impacts}"),
                                    egui::Color32::from_rgb(84, 34, 34),
                                    widgets::DANGER,
                                );
                            } else if n_contacts > 0 {
                                widgets::pill(
                                    ui,
                                    &format!("{n_contacts}C"),
                                    egui::Color32::from_rgb(22, 62, 58),
                                    widgets::ACCENT,
                                );
                            } else {
                                widgets::pill(
                                    ui,
                                    "Air",
                                    egui::Color32::from_rgb(35, 44, 58),
                                    widgets::MUTED,
                                );
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let btn = egui::Button::new(
                                egui::RichText::new("3D Contacts").small(),
                            )
                            .selected(workspace.show_contacts_3d);
                            if ui
                                .add(btn)
                                .on_hover_text(
                                    "Overlay 3D ball contact points, surface normals, and collision impacts on the viewport",
                                )
                                .clicked()
                            {
                                workspace.show_contacts_3d = !workspace.show_contacts_3d;
                            }
                        });
                    });
                    if let Some(p) = &g.player {
                        if let Some(o) = p.observation() {
                            if let Some(level) = o.world.as_ref().and_then(|w| w.level.as_ref()) {
                                widgets::level_summary(ui, level, o.delta.millis());
                            }
                            if let Some(ball) = &o.ball {
                                let cursor = p.seek_target.unwrap_or(p.cursor);
                                let prev_speed =
                                    cursor.checked_sub(1).and_then(|c| workspace.timeline.speed_at(c));
                                let window = workspace.timeline.speed_window(cursor, 120);
                                let ref_speeds = window
                                    .map(|(_, times, _)| workspace.reference.speeds_for_times(times))
                                    .unwrap_or_default();
                                let ref_sample_data = workspace.current_ref_sample(g);
                                let ref_name = workspace.reference.name.clone();
                                let ref_scanning = workspace.reference.is_scanning();
                                let ref_overlay = ref_sample_data.map(|sample| widgets::RefOverlay {
                                    name: &ref_name,
                                    position: sample.position,
                                    speed: sample.speed,
                                    scanning: ref_scanning,
                                });
                                let ref_alpha = workspace
                                    .reference
                                    .is_active()
                                    .then_some(&mut workspace.reference.alpha);
                                widgets::ball(
                                    ui,
                                    ball,
                                    widgets::TelemetryExtras {
                                        delta_ms: o.delta.millis(),
                                        prev_speed,
                                        speed_trace: window.map(|(s, _, p)| (s, p)),
                                        ref_speed_trace: &ref_speeds,
                                        ref_sample: ref_overlay,
                                    },
                                    ref_alpha,
                                );
                            }
                        } else {
                            widgets::card(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(
                                        "Static level preview. Press Play or +1 to start simulation and inspect ball telemetry.",
                                    )
                                    .small()
                                    .color(widgets::MUTED),
                                );
                            });
                        }
                    }
                    if let Some(error) = g
                        .error
                        .as_ref()
                        .or_else(|| g.player.as_ref().and_then(|p| p.error.as_ref()))
                    {
                        ui.add_space(4.);
                        egui::Frame::new()
                            .fill(egui::Color32::from_rgb(54, 27, 29))
                            .stroke(egui::Stroke::new(1., widgets::DANGER.gamma_multiply(0.7)))
                            .corner_radius(6.)
                            .inner_margin(8.)
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(
                                    egui::RichText::new("Simulation stopped")
                                        .strong()
                                        .color(widgets::DANGER),
                                );
                                ui.collapsing("Details", |ui| {
                                    ui.label(egui::RichText::new(error).small());
                                });
                            });
                    }
                    if !g.asset_warnings().is_empty() {
                        ui.add_space(4.);
                        ui.collapsing(
                            egui::RichText::new(format!(
                                "{} asset warnings",
                                g.asset_warnings().len()
                            ))
                            .small()
                            .color(widgets::AMBER),
                            |ui| {
                                for w in g.asset_warnings() {
                                    ui.label(egui::RichText::new(w).small());
                                }
                            },
                        );
                    }
                });
        });
}

pub(super) fn draw_viewport_hud(root: &mut egui::Ui, g: &Gui, workspace: &Workspace) {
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

#[cfg(all(test, feature = "virtools"))]
mod tests {
    use super::*;
    use crate::tas::Button;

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
}
