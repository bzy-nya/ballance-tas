use super::*;

pub(super) fn draw_studio_panels(
    root: &mut egui::Ui,
    g: &mut Gui,
    workspace: &mut Workspace,
    adapter: Option<&RenderAdapterInfo>,
    actions: &mut Vec<Action>,
) {
    egui::Panel::top("header").show(root, |ui| {
        ui.add_space(6.);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("BALLANCE")
                    .size(23.)
                    .strong()
                    .color(egui::Color32::from_rgb(129, 229, 205)),
            );
            ui.label(egui::RichText::new("TAS STUDIO").size(14.));
            ui.separator();
            if ui.button("Open assets...").clicked() {
                actions.push(Action::Assets);
            }
            if ui
                .add_enabled(g.player.is_some(), egui::Button::new("Open TAS..."))
                .clicked()
            {
                actions.push(Action::Movie);
            }
            if ui
                .add_enabled(g.player.is_some(), egui::Button::new("New TAS"))
                .clicked()
            {
                actions.push(Action::NewMovie);
            }
            let has_movie = g.player.as_ref().is_some_and(|p| p.movie.is_some());
            ui.add_enabled_ui(has_movie, |ui| {
                if ui.button("Save").clicked() {
                    actions.push(Action::SaveMovie { save_as: false });
                }
                if ui.button("Save as…").clicked() {
                    actions.push(Action::SaveMovie { save_as: true });
                }
                let mut editing = workspace.editor.open;
                let toggle = ui.toggle_value(&mut editing, "Edit TAS");
                if toggle.changed() {
                    toggle.surrender_focus();
                    actions.push(Action::SetEditing(editing));
                }
            });
            if workspace.editor.has_changes() {
                ui.weak("Unsaved edits");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(a) = adapter {
                    ui.label(format!("{:?}  /  {}", a.backend, a.name));
                } else {
                    ui.label("Vulkan");
                }
            });
        });
        ui.add_space(6.);
    });
    egui::Panel::bottom("transport")
        .default_size(75.)
        .show(root, |ui| {
            ui.add_space(5.);
            let Some(p) = &g.player else { return };
            let count = p.movie.as_ref().map_or(0, |movie| movie.frames().len());
            let cursor = p.seek_target.unwrap_or(p.cursor);
            ui.horizontal_wrapped(|ui| {
                let has_movie = count != 0;
                if ui
                    .add_enabled(
                        has_movie,
                        egui::Button::new(if p.playing { "Pause  F6" } else { "Play  F5" }),
                    )
                    .clicked()
                {
                    actions.push(Action::Playback(if p.playing {
                        PlaybackAction::Pause
                    } else {
                        PlaybackAction::Start
                    }));
                }
                for (label, action) in [
                    ("Step  F7", PlaybackAction::Step),
                    ("Restart", PlaybackAction::Restart),
                ] {
                    if ui
                        .add_enabled(has_movie, egui::Button::new(label))
                        .clicked()
                    {
                        actions.push(Action::Playback(action));
                    }
                }
                ui.separator();
                let mut selected_speed = p.speed;
                egui::ComboBox::from_id_salt("speed")
                    .selected_text(format!("{}x", p.speed))
                    .show_ui(ui, |ui| {
                        for speed in [0.1, 0.25, 0.5, 1., 2., 4., 8., 16.] {
                            ui.selectable_value(&mut selected_speed, speed, format!("{speed}x"));
                        }
                    });
                if selected_speed != p.speed {
                    actions.push(Action::Speed(selected_speed));
                }
                let status = if p.error.is_some() {
                    "Stopped"
                } else if p.starting {
                    "Starting replay"
                } else if p.seek_target.is_some() {
                    "Seeking"
                } else if p.transport_pending {
                    "Updating replay"
                } else if p.ended() {
                    "End of recording"
                } else if p.playing {
                    "Playing"
                } else if p.has_simulation() {
                    "Paused"
                } else {
                    "Ready"
                };
                ui.label(status);
                if let Some(target) = workspace.timeline.frame_field(ui, cursor, count) {
                    actions.push(Action::Playback(PlaybackAction::Seek(target)));
                }
                if p.starting || p.seek_target.is_some() {
                    ui.spinner();
                }
                if has_movie {
                    ui.separator();
                    timeline::legend(ui);
                }
            });
            if let Some(movie) = &p.movie
                && let Some(target) = workspace.timeline.draw(ui, movie.frames(), cursor)
            {
                actions.push(Action::Playback(PlaybackAction::Seek(target)));
            }
        });
    egui::Panel::left("library")
        .default_size(270.)
        .resizable(true)
        .show(root, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("workspace-scroll")
                .show(ui, |ui| {
                    ui.add_space(8.);
                    ui.heading("Workspace");
                    ui.label(
                        egui::RichText::new(g.options.assets.display().to_string())
                            .small()
                            .weak(),
                    );
                    ui.separator();
                    if let Some(p) = &g.player {
                        ui.label("ORIGINAL LEVELS");
                        egui::Grid::new("levels")
                            .num_columns(4)
                            .spacing([6., 6.])
                            .show(ui, |ui| {
                                for level in 1..=13 {
                                    if ui
                                        .add_sized(
                                            [48., 32.],
                                            egui::Button::new(format!("{level:02}"))
                                                .selected(p.level == level),
                                        )
                                        .clicked()
                                    {
                                        actions
                                            .push(Action::Playback(PlaybackAction::Level(level)));
                                    }
                                    if level % 4 == 0 {
                                        ui.end_row();
                                    }
                                }
                            });
                        ui.add_space(12.);
                        ui.separator();
                        ui.label("RECORDINGS");
                        if let Some(path) = &g.movie_path {
                            ui.label(
                                egui::RichText::new(
                                    path.file_name().unwrap_or_default().to_string_lossy(),
                                )
                                .color(egui::Color32::from_rgb(129, 229, 205)),
                            );
                        }
                        egui::ScrollArea::vertical()
                            .max_height(230.)
                            .show(ui, |ui| {
                                for path in &workspace.library {
                                    let name =
                                        path.file_name().unwrap_or_default().to_string_lossy();
                                    if ui
                                        .selectable_label(g.movie_path.as_ref() == Some(path), name)
                                        .clicked()
                                    {
                                        actions.push(Action::Open(path.clone()));
                                    }
                                }
                            });
                    } else if g.is_loading() {
                        ui.spinner();
                        ui.label("Loading original assets...");
                    }
                    ui.separator();
                    ui.label("AUDIO");
                    ui.add(egui::Slider::new(&mut g.volume, 0.0..=1.0).text("Volume"));
                    ui.separator();
                    ui.label("CAMERA");
                    ui.checkbox(&mut g.game_camera, "Use game camera");
                    let free_camera = !g.game_camera;
                    ui.add_enabled(
                        free_camera,
                        egui::Checkbox::new(&mut g.follow, "Follow ball in free view"),
                    );
                });
        });
    egui::Panel::right("inspector")
        .default_size(280.)
        .min_size(255.)
        .resizable(true)
        .show(root, |ui| {
            egui::Panel::bottom("input-monitor").show(ui, |ui| {
                ui.add_space(6.);
                let can_edit = g
                    .player
                    .as_ref()
                    .is_some_and(|p| workspace.editor.can_edit(p));
                ui.horizontal(|ui| {
                    ui.label("INPUT");
                    if can_edit {
                        ui.weak("Click or press a key");
                    }
                });
                if workspace.editor.open
                    && let Some(player) = &g.player
                    && let Some(movie) = &player.movie
                {
                    let cursor = player.seek_target.unwrap_or(player.cursor);
                    ui.add_enabled_ui(can_edit, |ui| {
                        workspace.editor.draw(ui, movie, cursor, actions);
                    });
                } else {
                    let keyboard = g
                        .player
                        .as_ref()
                        .and_then(|p| p.observation())
                        .and_then(|o| o.input.as_ref())
                        .map(|input| &input.keyboard);
                    widgets::keyboard(ui, keyboard, None);
                }
            });
            egui::ScrollArea::vertical()
                .id_salt("observation-scroll")
                .show(ui, |ui| {
                    ui.add_space(8.);
                    ui.heading("Observation");
                    ui.label(format!("{} visible entities", g.visible_entities()));
                    if let Some(p) = &g.player {
                        if let Some(o) = p.observation() {
                            if let Some(ball) = &o.ball {
                                ui.separator();
                                widgets::ball(ui, ball);
                            }
                            if !o.events.is_empty() {
                                ui.separator();
                                ui.label("EVENTS");
                                for event in &o.events {
                                    ui.label(&event.name);
                                }
                            }
                        }
                    }
                    if let Some(error) = g
                        .error
                        .as_ref()
                        .or_else(|| g.player.as_ref().and_then(|p| p.error.as_ref()))
                    {
                        ui.separator();
                        ui.label(
                            egui::RichText::new("Simulation stopped")
                                .color(egui::Color32::from_rgb(255, 157, 132)),
                        );
                        ui.collapsing("Details", |ui| {
                            ui.label(error);
                        });
                    }
                    if !g.asset_warnings().is_empty() {
                        ui.separator();
                        ui.collapsing(
                            format!("{} asset messages", g.asset_warnings().len()),
                            |ui| {
                                for w in g.asset_warnings() {
                                    ui.label(w);
                                }
                            },
                        );
                    }
                });
        });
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
        assert!(label_position(&output, "Input").y > key.y);

        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(vec![egui::Event::PointerMoved(key), click(key, true)]);
        let output = draw(vec![click(key, false)]);
        let apply = label_position(&output, "Apply");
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
