use crate::*;

pub(super) fn draw_right_inspector(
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
                let input_enabled = g.player.as_ref().is_some_and(|p| {
                    p.movie.is_some()
                        && !p.playing
                        && !p.starting
                        && !workspace.show_transient_busy(p)
                });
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
                                input_enabled && has_draft,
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
                                input_enabled && has_draft,
                                input_enabled && has_draft,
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
                        .draw(ui, movie, cursor, input_enabled, actions);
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
                    ui.add_space(6.);
                    ui.spacing_mut().item_spacing.y = 4.;
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("OBSERVATION")
                                .small()
                                .strong()
                                .color(widgets::MUTED),
                        );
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
                                let presented = p.presented_cursor();
                                let prev_speed = presented
                                    .checked_sub(1)
                                    .and_then(|c| workspace.timeline.speed_at(c));
                                let window = workspace.timeline.speed_window(presented, 120);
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
                                    offset_ms: workspace.reference.offset_ms,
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

