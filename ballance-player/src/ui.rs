//! Game menus, HUD, and settings overlays.
use crate::{
    desktop::{Action, Gui, PlayerApp},
    player_settings::{self, Control},
};
use ballance_client::{
    gui::{
        bevy::prelude::{Assets, Image},
        egui,
    },
    render::{
        overlay::{self, Overlay},
        scene::SceneView,
    },
};

impl PlayerApp {
    pub(super) fn draw_status(&mut self, root: &mut egui::Ui, g: &mut Gui) {
        if !self.fonts_installed {
            install_player_fonts(root.ctx(), &g.options.assets);
            root.ctx().request_repaint();
            self.fonts_installed = true;
        }
        let Some(error) = g
            .error
            .as_deref()
            .or_else(|| self.game.as_ref().and_then(|game| game.error.as_deref()))
        else {
            return;
        };
        let mut action = None;
        egui::Panel::top("player-status").show(root, |ui| {
            ui.colored_label(egui::Color32::LIGHT_RED, error);
            if self.game.is_none() {
                if ui.button("Locate assets…").clicked() {
                    action = Some(Action::Assets);
                }
            } else if ui.button("Restart game").clicked() {
                action = Some(Action::Restart);
            }
        });
        if let Some(action) = action {
            self.apply_action(root, g, action);
        }
    }

    pub(super) fn collect_overlays(&self, g: &mut Gui, images: &mut Assets<Image>) -> Vec<Overlay> {
        let Some(game) = &self.game else {
            return Vec::new();
        };
        let shared = game.simulation.runtime_state().scene();
        let scene = shared.borrow();
        let display = ballance_client::player::capture_presentation_parameters(
            &scene,
            game.simulation.runtime_state().parameters(),
        );
        let parameters = display.graph();
        let settings = self.settings_menu();
        let view = g.scene_view_mut();
        let mut overlays = overlay::collect_with_material_override(
            &scene,
            parameters,
            view,
            images,
            |id| settings.show_entity(id),
            self.settings_hover_material(&scene),
        );
        overlays.extend(settings.overlays(&scene, parameters, view, images, self.settings_hover));
        if self.preferences.show_timer
            && let Some(millis) = game.timer_millis()
        {
            overlays.extend(level_timer_overlays(
                &scene, parameters, view, images, millis,
            ));
        }
        overlays
    }

    pub(super) fn draw_controls(&mut self, root: &mut egui::Ui, g: &mut Gui) {
        let viewport = g.viewport();
        let overlay_viewport = g.overlay_viewport();
        let painter = root.painter().with_clip_rect(viewport);
        let [width, height] = g.guest_size();
        let scale = egui::vec2(
            overlay_viewport.width() / width,
            overlay_viewport.height() / height,
        );
        let screen_point = |x, y| overlay_viewport.min + egui::vec2(x * scale.x, y * scale.y);
        let settings_menu = self.settings_menu();
        let mut actions = Vec::new();
        for (control, bounds) in settings_menu.controls() {
            let rect = egui::Rect::from_min_max(
                screen_point(bounds.left(), bounds.top()),
                screen_point(bounds.right(), bounds.bottom()),
            )
            .intersect(overlay_viewport);
            if control_clicked(root, control, rect) {
                actions.push(control.action(&self.preferences));
            }
        }
        if let Some(message) = self.unavailable_level_notice() {
            let notice = painter.layout(
                message,
                egui::FontId::proportional(17.),
                egui::Color32::WHITE,
                overlay_viewport.width() * 0.8,
            );
            let origin = egui::pos2(
                overlay_viewport.center().x - notice.size().x * 0.5,
                overlay_viewport.bottom() - notice.size().y - 14.,
            );
            painter.rect_filled(
                egui::Rect::from_min_size(origin, notice.size()).expand(6.),
                3.,
                egui::Color32::from_black_alpha(208),
            );
            painter.galley(origin, notice, egui::Color32::WHITE);
        }
        if self.preferences.show_fps {
            let label = g
                .render_fps()
                .map_or_else(|| "— FPS".into(), |fps| format!("{fps:.0} FPS"));
            let position = viewport.min + egui::vec2(8., 8.);
            painter.text(
                position + egui::vec2(1., 1.),
                egui::Align2::LEFT_TOP,
                &label,
                egui::FontId::monospace(16.),
                egui::Color32::BLACK,
            );
            painter.text(
                position,
                egui::Align2::LEFT_TOP,
                label,
                egui::FontId::monospace(16.),
                egui::Color32::WHITE,
            );
        }
        for action in actions {
            self.apply_action(root, g, action);
        }
    }

    fn apply_action(&mut self, root: &egui::Ui, g: &mut Gui, action: Action) {
        root.ctx().request_repaint();
        if let Err(error) = self.apply(g, action) {
            g.error = Some(error.to_string());
        }
    }
}

fn level_timer_overlays(
    scene: &ballance_host::scene::SceneContext,
    parameters: &ballance_host::scene::parameters::ParameterGraph,
    view: &mut SceneView,
    images: &mut Assets<Image>,
    millis: f64,
) -> Vec<overlay::Overlay> {
    use overlay::{TextAnchor, atlas_text_anchored};
    let Some([width, height]) = scene.display_size() else {
        return Vec::new();
    };
    atlas_text_anchored(
        scene,
        parameters,
        view,
        images,
        b"GameFont_03",
        &format!("SR Timer\n{}", player_settings::timer_label(millis)),
        [width * 0.03, 0., width, height * 0.845],
        TextAnchor::BottomLeft,
    )
}

const BUNDLED_CJK_FONT: &[u8] = include_bytes!("../../assets/desktop/locales/player-cjk.otf");
const GRAPHICS_CJK_FONT: &[u8] =
    include_bytes!("../../assets/desktop/locales/player-cjk-graphics.otf");

fn install_player_fonts(ctx: &egui::Context, assets: &std::path::Path) {
    let mut fonts = egui::FontDefinitions::default();
    let font_data = std::fs::read(assets.join("desktop/locales/player-cjk.otf"))
        .map(egui::FontData::from_owned)
        .unwrap_or_else(|_| egui::FontData::from_static(BUNDLED_CJK_FONT));
    // Older asset packs have a subset that predates the new graphics labels.
    for (name, data) in [
        ("Ballance Player CJK", font_data),
        (
            "Player Han Sans SC",
            egui::FontData::from_static(GRAPHICS_CJK_FONT),
        ),
    ] {
        fonts.font_data.insert(name.into(), data.into());
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .push(name.into());
    }
    ctx.set_fonts(fonts);
}

fn control_clicked(ui: &mut egui::Ui, control: Control, rect: egui::Rect) -> bool {
    // The Options page handles General together with the guest's keyboard focus.
    let sense = if control == Control::General {
        egui::Sense::CLICK
    } else {
        egui::Sense::click()
    };
    rect.is_positive() && ui.interact(rect, ui.id().with(control), sense).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player_language::Language;
    use ballance_client::gui::fit_overlay_label;
    use ballance_core::runtime::GameplayRuntime;
    use std::path::Path;

    #[test]
    fn level_timer_uses_the_game_font_atlas_in_both_runtimes() {
        use ballance_core::tas_support::{BmlCompatibility, sr_timer::SrTimerVersion};
        use ballance_core::{
            Simulation, input::InputFrame, observation::LevelPhase, physics::DeltaTime,
        };

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let input = InputFrame {
            delta: DeltaTime::from_hz(120.).unwrap(),
            state: Default::default(),
        };
        for runtime in [
            #[cfg(feature = "virtools")]
            GameplayRuntime::Virtools,
            GameplayRuntime::Rules,
        ] {
            let (pack, config) =
                ballance_core::resources::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
            let hooks =
                BmlCompatibility::with_desktop_level_entry(SrTimerVersion::BmlPlusA6300084, 1)
                    .unwrap()
                    .with_gameplay_runtime(runtime)
                    .unwrap();
            let mut simulation = Simulation::with_hooks(pack, config, hooks).unwrap();
            for _ in 0..4500 {
                simulation.step(&input).unwrap();
                if simulation.hooks().phase() == Some(LevelPhase::Playing) {
                    break;
                }
            }
            assert_eq!(
                simulation.hooks().phase(),
                Some(LevelPhase::Playing),
                "{runtime:?}"
            );
            let shared = simulation.runtime_state().scene();
            let scene = shared.borrow();
            let font = scene
                .fonts
                .iter()
                .find(|font| font.name == b"GameFont_03")
                .unwrap();
            assert_eq!(scene.object(font.texture).unwrap().name, b"Font_1");

            let mut view = SceneView::new(&assets).unwrap();
            let mut images = Assets::default();
            let overlays = level_timer_overlays(
                &scene,
                &ballance_client::player::capture_presentation_parameters(
                    &scene,
                    simulation.runtime_state().parameters(),
                ),
                &mut view,
                &mut images,
                4321.,
            );
            let white: Vec<_> = overlays
                .iter()
                .filter(|overlay| overlay.color == [1.; 4])
                .collect();
            assert_eq!(white.len(), 19, "{runtime:?}");
            assert!(
                white
                    .iter()
                    .all(|glyph| glyph.image.is_some() && glyph.text.is_none())
            );
            assert!(white[0].bounds[1] < white[7].bounds[1]);
            assert!(white[7].bounds[3] <= scene.display_size().unwrap()[1] * 0.845);
        }
    }

    #[test]
    fn chinese_glyphs_are_available_to_the_player() {
        let ctx = egui::Context::default();
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        install_player_fonts(&ctx, &assets);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.fonts_mut(|fonts| {
                let font = egui::FontId::proportional(16.);
                assert!(fonts.has_glyphs(&font, "简体中文语言常规显示帧率计时器操作入门"));
                assert!(fonts.has_glyphs(&font, "材质细节各向异性过滤逐像素光照开启关闭"));
            });
        })
        .textures_delta
        .clear();
    }

    #[test]
    fn chinese_labels_fit_their_ink_inside_the_authored_bounds() {
        let ctx = egui::Context::default();
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        install_player_fonts(&ctx, &assets);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let color = egui::Color32::WHITE;
            let bounds = egui::Rect::from_min_size(egui::pos2(20., 20.), egui::vec2(47., 16.));
            let mut label = overlay::Label {
                text: "显示计时器".into(),
                color: [1.; 4],
                size: 24.,
                alignment: 0,
                wrap: false,
            };
            let (galley, origin) =
                fit_overlay_label(ui.painter(), bounds, &label, 1., color).unwrap();
            let ink = galley.mesh_bounds.translate(origin.to_vec2());
            assert_eq!(galley.rows.len(), 1);
            assert!(bounds.contains_rect(ink), "{ink:?}");
            assert!(ink.center().distance(bounds.center()) <= 1.);

            let bounds = egui::Rect::from_min_size(bounds.min, egui::vec2(120., 72.));
            label.text = "操作入门\n用方向键滚动球。按回车继续教程。".into();
            label.alignment = 4;
            label.wrap = true;
            let (galley, origin) =
                fit_overlay_label(ui.painter(), bounds, &label, 1., color).unwrap();
            assert!(galley.rows.len() > 2);
            assert!(bounds.contains_rect(galley.mesh_bounds.translate(origin.to_vec2())));
        })
        .textures_delta
        .clear();
    }

    #[test]
    fn language_changes_on_a_click_anywhere_in_the_row() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640., 480.));
        let row = egui::Rect::from_min_size(egui::pos2(210., 150.), egui::vec2(220., 42.));
        let point = row.left_center() + egui::vec2(20., 0.);
        let run = |events| {
            let mut selected = None;
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    use player_settings::Control;
                    if control_clicked(ui, Control::Language, row)
                        && let Action::Language(language) =
                            Control::Language.action(&player_settings::Preferences::default())
                    {
                        selected = Some(language);
                    }
                },
            )
            .textures_delta
            .clear();
            selected
        };
        assert_eq!(run(vec![egui::Event::PointerMoved(point)]), None);
        for pressed in [true, false] {
            let selected = run(vec![egui::Event::PointerButton {
                pos: point,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
            assert_eq!(selected, (!pressed).then_some(Language::Spanish));
        }
    }
}
