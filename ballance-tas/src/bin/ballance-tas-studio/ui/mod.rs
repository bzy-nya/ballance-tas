mod inspector;
mod sidebar;
mod viewport;

use super::*;
pub(super) use viewport::{draw_drop_overlay, draw_viewport_hud};

pub(super) fn draw_studio_panels(
    root: &mut egui::Ui,
    g: &mut Gui,
    workspace: &mut Workspace,
    adapter: Option<&RenderAdapterInfo>,
    actions: &mut Vec<Action>,
) {
    draw_header(root, g, workspace, adapter, actions);
    draw_transport(root, g, workspace, actions);
    sidebar::draw_left_sidebar(root, g, workspace, actions);
    inspector::draw_right_inspector(root, g, workspace, actions);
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
                            ui.spacing_mut().interact_size.y = widgets::PILL_INNER_HEIGHT;
                            ui.horizontal(|ui| {
                                ui.set_height(widgets::PILL_INNER_HEIGHT);
                                ui.spacing_mut().item_spacing.x = 5.;
                                if workspace.reference.is_scanning() {
                                    ui.add(egui::Spinner::new().size(12.));
                                }
                                ui.label(
                                    egui::RichText::new(format!("Ref: {}", workspace.reference.name))
                                        .small()
                                        .strong()
                                        .color(widgets::REF_BLUE),
                                )
                                .on_hover_text(
                                    "Ghost and VS REF use elapsed input time, excluding in-game pauses in each TAS",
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
                    draw_reference_offset_control(ui, p, workspace, actions);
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

fn draw_reference_offset_control(
    ui: &mut egui::Ui,
    player: &DesktopPlayer,
    workspace: &Workspace,
    actions: &mut Vec<Action>,
) {
    let has_offset = workspace.reference.has_offset();
    let mut offset_secs = workspace.reference.offset_secs();
    let accent = if has_offset {
        widgets::AMBER
    } else {
        widgets::REF_BLUE
    };
    let displayed = workspace.timeline.displayed_frame(player.presented_cursor());
    let can_align = workspace.reference.has_samples()
        && player.observation().and_then(|o| o.ball.as_ref()).is_some()
        && workspace.timeline.active_ms_or_estimate(displayed).is_some();

    let small_size = egui::TextStyle::Small.resolve(ui.style()).size;
    ui.push_id("ref-offset", |ui| {
        egui::Frame::new()
            .fill(if has_offset {
                egui::Color32::from_rgb(42, 34, 22)
            } else {
                egui::Color32::from_rgb(20, 42, 64)
            })
            .stroke(egui::Stroke::new(1., accent.gamma_multiply(0.65)))
            .corner_radius(4.)
            .inner_margin(egui::Margin::symmetric(6, 2))
            .show(ui, |ui| {
                ui.spacing_mut().interact_size.y = widgets::PILL_INNER_HEIGHT;
                ui.horizontal(|ui| {
                    ui.set_height(widgets::PILL_INNER_HEIGHT);
                    ui.spacing_mut().item_spacing.x = 5.;
                    ui.label(
                        egui::RichText::new("Offset")
                            .small()
                            .strong()
                            .color(accent),
                    )
                    .on_hover_text(
                        "Shift reference time relative to active time (Ref = Active + Offset)",
                    );
                    let drag_resp = ui
                        .scope(|ui| {
                            ui.spacing_mut().interact_size =
                                egui::vec2(56., widgets::PILL_INNER_HEIGHT);
                            ui.spacing_mut().button_padding = egui::vec2(4., 0.);
                            ui.style_mut().override_font_id =
                                Some(egui::FontId::monospace(small_size));
                            ui.visuals_mut().override_text_color = Some(if has_offset {
                                widgets::AMBER
                            } else {
                                egui::Color32::from_rgb(216, 228, 240)
                            });
                            ui.add(
                                egui::DragValue::new(&mut offset_secs)
                                    .range(-reference::MAX_OFFSET_SECS..=reference::MAX_OFFSET_SECS)
                                    .speed(0.01)
                                    .custom_formatter(|v, _| reference::format_offset_secs(v))
                                    .custom_parser(reference::parse_offset_secs),
                            )
                        })
                        .inner
                        .on_hover_text(
                            "Reference time offset (Ref = Active + Offset)\nDrag to scrub, or click to enter seconds / ms (e.g. +1.25, -0.5s, 250ms)",
                        );
                    if drag_resp.changed() {
                        actions.push(Action::SetReferenceOffsetMs(offset_secs * 1000.0));
                    }
                    if ui
                        .add_enabled(
                            can_align,
                            egui::Button::new(
                                egui::RichText::new("Sync")
                                    .small()
                                    .color(if can_align {
                                        widgets::REF_BLUE
                                    } else {
                                        widgets::MUTED
                                    }),
                            )
                            .frame(false),
                        )
                        .on_hover_text(
                            "Set offset so the reference ghost aligns with the current ball position",
                        )
                        .clicked()
                    {
                        actions.push(Action::AlignReferenceOffset);
                    }
                    if has_offset
                        && ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Reset")
                                        .small()
                                        .color(widgets::AMBER),
                                )
                                .frame(false),
                            )
                            .on_hover_text("Reset reference offset to +0.000s")
                            .clicked()
                    {
                        actions.push(Action::SetReferenceOffsetMs(0.0));
                    }
                });
            });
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
                    "Restart simulation paused at frame 0 (R jumps to 0 · Shift+R full restart)",
                )
                .clicked()
                {
                    actions.push(Action::Playback(PlaybackAction::Restart));
                }
                let step_back_tip = if workspace.editor.key_capture {
                    "Step back 1 frame (, · Alt+, -60f · hold to repeat)"
                } else {
                    "Step back 1 frame (← or , · Shift -10f · Alt -60f · hold to repeat)"
                };
                if widgets::transport_icon_button(
                    ui,
                    widgets::TransportIcon::StepBack,
                    has_movie && cursor > 0,
                    false,
                    egui::vec2(28., 25.),
                    step_back_tip,
                )
                .clicked()
                {
                    actions.push(Action::Playback(PlaybackAction::Seek(
                        cursor.saturating_sub(1),
                    )));
                }
                let play_tooltip = if workspace.editor.key_capture {
                    "Play / Pause (K or F5; Space is captured by Input Editor)"
                } else {
                    "Play / Pause (Space, K, or F5)"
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
                let step_fwd_tip = if workspace.editor.key_capture {
                    "Step forward 1 frame (. or F7 · Alt+. +60f · hold to repeat)"
                } else {
                    "Step forward 1 frame (→, ., or F7 · Shift +10f · Alt +60f · hold to repeat)"
                };
                if widgets::transport_icon_button(
                    ui,
                    widgets::TransportIcon::StepForward,
                    has_movie && cursor < count,
                    false,
                    egui::vec2(28., 25.),
                    step_fwd_tip,
                )
                .clicked()
                {
                    actions.push(Action::Playback(PlaybackAction::Step));
                }

                let prev_cp = workspace.timeline.prev_checkpoint(cursor);
                let next_cp = workspace.timeline.next_checkpoint(cursor);
                ui.separator();
                let prev_tip = match prev_cp {
                    Some(frame) => format!("Jump to previous checkpoint (Frame {frame} · [)"),
                    None => "No previous checkpoint ([)".into(),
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
                    Some(frame) => format!("Jump to next checkpoint (Frame {frame} · ])"),
                    None => "No next checkpoint (])".into(),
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
                let show_busy = workspace.show_transient_busy(p);
                let (status_color, status_text) = if p.error.is_some() {
                    (widgets::DANGER, "Stopped")
                } else if p.starting {
                    (widgets::AMBER, "Starting…")
                } else if p.seek_target.is_some() && show_busy {
                    (widgets::AMBER, "Seeking…")
                } else if p.transport_pending && show_busy {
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
                if p.starting || (p.seek_target.is_some() && show_busy) {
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
                        workspace.timeline.legend(ui);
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

