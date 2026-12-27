//! Game-specific desktop behavior over the shared window and renderer.
use crate::{
    gameplay::{Entry, Gameplay},
    player_language::{self, Language},
    player_menu::PlayerMenu,
    player_scores::{self, HighScores},
    player_settings::{self, Control, Preferences},
};
use ballance_client::{
    gui::{DeviceInput, Frontend, LoadedAssets, Options, WindowOptions, bevy, egui},
    player::NoReplay,
};
use ballance_core::{
    Result, SimulationConfig, input::MouseState, resources::ResourcePack, resources::player_hotfix,
    runtime::GameplayRuntime,
};
use ballance_host::assets::table::Table;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) type Gui = ballance_client::gui::Gui<NoReplay>;

pub(crate) const WINDOW: WindowOptions = WindowOptions {
    title: "Ballance Player",
    icon_png: include_bytes!("../../assets/desktop/icons/ballance-player.png"),
    fit_guest_viewport: true,
    confirm_close: false,
};

pub(crate) struct PlayerApp {
    pub(super) game: Option<Gameplay>,
    pub(super) menu: Option<Box<dyn PlayerMenu>>,
    pub(super) preferences: Preferences,
    pub(super) highscores: HighScores,
    preference_path: Option<PathBuf>,
    seen_database_tables: Option<Arc<BTreeMap<Vec<u8>, Table>>>,
    pub(super) general_open: bool,
    options_navigation: player_settings::OptionsNavigation,
    general_navigation: player_settings::GeneralNavigation,
    graphics_navigation: player_settings::GraphicsNavigation,
    settings_pointer: bool,
    pub(super) settings_hover: Option<Control>,
    pub(super) fonts_installed: bool,
    pub(super) unavailable_level: Option<(u8, Instant)>,
    general_escape: bool,
    entry: Entry,
    runtime: GameplayRuntime,
    pub(super) level: u8,
    was_playing: bool,
    hovered: Option<Hover>,
}

pub(crate) enum Action {
    Assets,
    Language(Language),
    General(bool),
    ShowFps(bool),
    ShowTimer(bool),
    NextAspectRatio,
    ToggleFullscreen,
    NextFrameLimit,
    ToggleAnisotropic,
    TogglePerPixelRaytrace,
    ToggleMaterialDetail,
    NextMsaa,
    Restart,
}

impl PlayerApp {
    pub(crate) fn new(runtime: GameplayRuntime, menu: Option<Box<dyn PlayerMenu>>) -> Self {
        Self::with_preference_path(runtime, menu, player_language::preference_path())
    }

    pub(crate) fn with_preference_path(
        runtime: GameplayRuntime,
        menu: Option<Box<dyn PlayerMenu>>,
        preference_path: Option<PathBuf>,
    ) -> Self {
        let preferences = preference_path
            .as_deref()
            .map(Preferences::load)
            .unwrap_or_default();
        let highscores = preference_path
            .as_deref()
            .map(HighScores::load)
            .unwrap_or_default();
        Self {
            game: None,
            menu,
            preferences,
            highscores,
            preference_path,
            seen_database_tables: None,
            general_open: false,
            options_navigation: Default::default(),
            general_navigation: Default::default(),
            graphics_navigation: Default::default(),
            settings_pointer: false,
            settings_hover: None,
            fonts_installed: false,
            unavailable_level: None,
            general_escape: false,
            entry: Entry::Original,
            runtime,
            level: 1,
            was_playing: false,
            hovered: None,
        }
    }

    pub(super) fn open_menu(&mut self, g: &mut Gui, skip_opening: bool) {
        let entry = match self.runtime {
            GameplayRuntime::Virtools => Entry::Original,
            GameplayRuntime::Rules => Entry::Menu,
        };
        self.load(g, entry, skip_opening);
    }

    pub(super) fn open_level(&mut self, g: &mut Gui) {
        self.load(g, Entry::Level, false);
    }

    fn load(&mut self, g: &mut Gui, entry: Entry, skip_opening: bool) {
        self.entry = entry;
        self.general_open = false;
        self.options_navigation = Default::default();
        self.general_navigation = Default::default();
        self.graphics_navigation = Default::default();
        self.unavailable_level = None;
        self.settings_hover = None;
        self.settings_pointer = false;
        let keep_scene = entry == Entry::Level;
        let guest = if keep_scene || skip_opening {
            self.game.as_ref().map(|game| {
                game.simulation
                    .runtime_state()
                    .scene()
                    .borrow()
                    .system
                    .clone()
            })
        } else {
            None
        };
        if !keep_scene {
            self.game = None;
            self.seen_database_tables = None;
            self.hovered = None;
            self.was_playing = false;
        }

        let root = g.options.assets.clone();
        let level = self.level;
        let runtime = self.runtime;
        let language = self.preferences.language;
        let database_tables =
            player_scores::build_database_tables(&self.preferences, &self.highscores);
        g.load_assets_with(keep_scene, move || {
            let load = || {
                if entry == Entry::Menu {
                    return Ok((
                        ResourcePack::load_menu_assets(&root)?,
                        SimulationConfig {
                            system: ResourcePack::native_guest_system(&root, b"..")?,
                            ..Default::default()
                        },
                    ));
                }
                if runtime == GameplayRuntime::Rules {
                    return Ok((
                        ResourcePack::load_native_level(&root, level)?,
                        SimulationConfig {
                            system: ResourcePack::native_guest_system(&root, b"..")?,
                            ..Default::default()
                        },
                    ));
                }
                ballance_core::resources::load_for_runtime(&root, b"..", level, runtime)
            };
            let (mut pack, mut config) = load()?;
            if skip_opening {
                player_hotfix::skip_opening(&mut pack)?;
            }
            if let Some(mut guest) = guest {
                // Preserve live guest settings and structured tables while
                // mounting newly available files for the next scene.
                for (name, _) in config.system.files.entries() {
                    if guest.files.get(name).is_none()
                        && let Some(bytes) = config.system.files.get(name)
                    {
                        guest.files.insert(name, bytes);
                    }
                }
                guest.database_tables.get_or_insert(database_tables);
                config.system = guest;
            } else {
                config.system.database_tables = Some(database_tables);
            }
            player_language::prepare_locales(&mut pack, Some(&root))?;
            language.apply_at_startup(&mut config, Some(&root));
            Ok((pack, config))
        });
    }

    pub(super) fn settings_menu(&self) -> player_settings::Menu {
        if let Some(game) = self.game.as_ref().filter(|game| game.error.is_none()) {
            return player_settings::Menu::layout(
                &game.simulation.runtime_state().scene().borrow(),
                &self.preferences,
                self.general_open,
            );
        }
        player_settings::Menu::default()
    }

    pub(super) fn settings_hover_material(
        &self,
        scene: &ballance_host::scene::SceneContext,
    ) -> Option<(u32, u32)> {
        if self.settings_hover == Some(Control::General) {
            return player_settings::unhighlight_option(scene);
        }
        let Hover::Guest(id) = self.hovered? else {
            return None;
        };
        player_settings::graphics_choice_hover_material(scene, id).map(|material| (id, material))
    }

    fn unavailable_level_at(&self, point: [f32; 2]) -> Option<u8> {
        if self.menu.is_some() || self.runtime != GameplayRuntime::Rules {
            return None;
        }
        let game = self.game.as_ref()?;
        player_settings::unavailable_level(
            &game.simulation.runtime_state().scene().borrow(),
            &game.pack,
            point,
        )
    }

    pub(super) fn unavailable_level_notice(&self) -> Option<String> {
        let (level, expires) = self.unavailable_level?;
        if Instant::now() >= expires {
            return None;
        }
        let shared = self.game.as_ref()?.simulation.runtime_state().scene();
        let scene = shared.borrow();
        let back = scene.find_global(b"M_Start_But_Back", 27)?;
        scene
            .visible_2d(back)
            .ok()?
            .then(|| self.preferences.unavailable_level_label(level))
    }

    fn save_preferences(&self) -> Result<()> {
        if let Some(path) = &self.preference_path {
            self.preferences.save(path)?;
        }
        Ok(())
    }

    pub(super) fn apply(&mut self, g: &mut Gui, action: Action) -> Result<()> {
        match action {
            Action::Assets => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_directory(&g.options.assets)
                    .pick_folder()
                {
                    g.options.assets = path;
                    self.fonts_installed = false;
                    self.start(g);
                }
            }
            Action::Language(language) => {
                if let Some(game) = &mut self.game {
                    game.set_language(language, Some(&g.options.assets))?;
                    self.preferences.language = language;
                    self.save_preferences()?;
                }
            }
            Action::General(open) => {
                self.general_open = open;
                self.general_navigation = Default::default();
            }
            Action::ShowFps(show) => {
                self.preferences.show_fps = show;
                self.save_preferences()?;
            }
            Action::ShowTimer(show) => {
                self.preferences.show_timer = show;
                self.save_preferences()?;
            }
            Action::NextAspectRatio => {
                self.preferences.aspect_ratio = self.preferences.aspect_ratio.next();
                g.aspect_ratio = self.preferences.aspect_ratio;
                self.save_preferences()?;
            }
            Action::ToggleFullscreen => {
                self.preferences.fullscreen = !self.preferences.fullscreen;
                g.fullscreen = self.preferences.fullscreen;
                self.save_preferences()?;
            }
            Action::NextFrameLimit => {
                g.frame_limit = self.preferences.next_frame_limit();
                self.preferences.frame_limit = g.frame_limit;
                self.save_preferences()?;
            }
            Action::ToggleAnisotropic => {
                self.preferences.anisotropic_filtering = !self.preferences.anisotropic_filtering;
                g.anisotropic_filtering = self.preferences.anisotropic_filtering;
                self.save_preferences()?;
            }
            Action::TogglePerPixelRaytrace => {
                self.preferences.per_pixel_raytrace = !self.preferences.per_pixel_raytrace;
                g.per_pixel_raytrace = self.preferences.per_pixel_raytrace;
                self.save_preferences()?;
            }
            Action::ToggleMaterialDetail => {
                self.preferences.material_detail = !self.preferences.material_detail;
                g.material_detail = self.preferences.material_detail;
                self.save_preferences()?;
            }
            Action::NextMsaa => {
                self.preferences.msaa = self.preferences.msaa.next();
                g.msaa = self.preferences.msaa.to_bevy();
                self.save_preferences()?;
            }
            Action::Restart => {
                if let Some(game) = &mut self.game {
                    if game.entry == Entry::Menu
                        && let Some(menu) = &mut self.menu
                    {
                        menu.reopen();
                    }
                    game.restart()?;
                    self.seen_database_tables = None;
                    self.hovered = None;
                    self.general_open = false;
                    self.options_navigation = Default::default();
                    self.general_navigation = Default::default();
                    self.graphics_navigation = Default::default();
                    self.settings_hover = None;
                    self.settings_pointer = false;
                    self.unavailable_level = None;
                    g.revision += 1;
                    self.publish(g, true, None);
                }
            }
        }
        g.error = None;
        Ok(())
    }

    fn publish(&mut self, g: &mut Gui, invalidate_scene: bool, fraction: Option<f32>) {
        let (Some(game), Some(view)) = (&mut self.game, &mut g.player) else {
            return;
        };
        let changed = invalidate_scene || view.cursor != game.cursor || !view.has_simulation();
        view.cursor = game.cursor;
        if changed {
            view.present_live(&game.simulation);
        }
        view.playing = game.needs_update();
        view.set_live_fraction(fraction.filter(|_| view.playing));
        view.error.clone_from(&game.error);
        view.present_timings(game.timings.clone());
        view.present_audio(&mut game.audio);
    }
}

impl Frontend<NoReplay> for PlayerApp {
    fn start(&mut self, g: &mut Gui) {
        g.frame_limit = self.preferences.frame_limit;
        g.aspect_ratio = self.preferences.aspect_ratio;
        g.fullscreen = self.preferences.fullscreen;
        g.anisotropic_filtering = self.preferences.anisotropic_filtering;
        g.per_pixel_raytrace = self.preferences.per_pixel_raytrace;
        g.material_detail = self.preferences.material_detail;
        if std::env::var_os("BALLANCE_MSAA").is_none() {
            g.msaa = self.preferences.msaa.to_bevy();
        }
        g.sync_to_screen = self.preferences.sync_to_screen;
        if let Some(menu) = &mut self.menu {
            menu.reopen();
            self.open_menu(g, false);
        } else {
            self.load(g, Entry::Original, false);
        }
    }

    fn assets_loaded(&mut self, g: &mut Gui, assets: LoadedAssets) -> Result<()> {
        let game = Gameplay::new(
            assets.pack.clone(),
            assets.config.clone(),
            self.runtime,
            self.entry,
            self.level,
        )?;
        g.install_assets(assets, self.level);
        self.game = Some(game);
        self.seen_database_tables = None;
        self.hovered = None;
        self.publish(g, true, None);
        Ok(())
    }

    fn tick(&mut self, g: &mut Gui, mut input: DeviceInput<'_>) -> Result<()> {
        if let Some(game) = &self.game {
            g.update_guest_size(&game.simulation.runtime_state().scene().borrow().system);
        }
        self.settings_hover = None;
        let general_open = self.general_open;
        if input.focused {
            if general_open && input.keys.just_pressed(bevy::prelude::KeyCode::Escape) {
                self.general_open = false;
                self.general_escape = true;
            }
            let settings = self.settings_menu();
            if let Some(point) = input.state.mouse.absolute_position {
                let pos = egui::pos2(point[0], point[1]);
                self.settings_hover = settings.hit(pos);
                if input.left_pressed {
                    if general_open
                        || settings.blocks_pointer(pos)
                        || self.desktop_menu_click(g, point)
                    {
                        self.settings_pointer = true;
                    } else {
                        self.unavailable_level = self
                            .unavailable_level_at(point)
                            .map(|level| (level, Instant::now() + Duration::from_secs(4)));
                        self.settings_pointer = self.unavailable_level.is_some();
                    }
                }
            }
            if general_open {
                self.graphics_navigation = Default::default();
                if self.general_open
                    && let Some(action) = self.general_navigation.navigate(
                        &self.preferences,
                        &input,
                        &mut self.settings_hover,
                    )
                {
                    if matches!(action, Action::General(false)) {
                        self.general_escape = true;
                    }
                    self.apply(g, action)?;
                }
            } else {
                self.general_navigation = Default::default();
                if settings.is_options()
                    && let Some(game) = &self.game
                {
                    self.graphics_navigation = Default::default();
                    let shared = game.simulation.runtime_state().scene();
                    if self.options_navigation.navigate(
                        &shared.borrow(),
                        &mut input,
                        &mut self.settings_hover,
                    ) {
                        self.apply(g, Action::General(true))?;
                    }
                } else if settings.is_graphics()
                    && let Some(game) = &self.game
                {
                    self.options_navigation = Default::default();
                    let action = {
                        let shared = game.simulation.runtime_state().scene();
                        self.graphics_navigation.navigate(
                            &shared.borrow(),
                            &self.preferences,
                            &mut input,
                            &mut self.settings_hover,
                        )
                    };
                    if let Some(action) = action {
                        self.apply(g, action)?;
                    }
                } else {
                    self.options_navigation = Default::default();
                    self.graphics_navigation = Default::default();
                }
            }
        }
        if general_open || self.general_open || self.general_escape {
            input.state.keyboard = Default::default();
        }
        if general_open || self.general_open {
            input.state.mouse = MouseState::default();
        }
        input
            .state
            .mouse
            .absolute_position
            .get_or_insert([-1., -1.]);
        if self.settings_pointer {
            input.state.mouse.buttons &= !1;
            input.state.mouse.released_buttons &= !1;
            self.settings_pointer = input.left_held;
        }
        self.general_escape &= input.keys.pressed(bevy::prelude::KeyCode::Escape)
            || input.keys.pressed(bevy::prelude::KeyCode::Enter)
            || input.keys.pressed(bevy::prelude::KeyCode::NumpadEnter)
            || input.keys.pressed(bevy::prelude::KeyCode::Space);

        // Rounding a partial step up borrows from the next refresh. That
        // signed remainder would clamp to zero and stall interpolated poses.
        let interpolate = Gameplay::needs_interpolation(g.frame_cadence_hz());
        let mut fraction = None;
        if let Some(game) = &mut self.game {
            let delta = if self.was_playing {
                input.delta
            } else {
                Duration::ZERO
            };
            game.update(
                delta,
                &input.state,
                Duration::from_millis(7),
                g.sync_to_screen && !interpolate,
            );
            fraction = interpolate.then(|| game.tick_fraction());
            if player_settings::needs_menu_layout(&game.simulation.runtime_state().scene().borrow())
            {
                player_settings::arrange_menu_options(
                    &mut game.simulation.runtime_state_mut().edit_world().scene,
                );
            }
        }
        self.update_player_menu(g);
        if let Some(game) = &mut self.game {
            let mut updated_tables: Option<Arc<BTreeMap<Vec<u8>, Table>>> = None;
            {
                let scene = game.simulation.runtime_state().scene().borrow();
                g.exit_requested = scene.exit_requested();
                // Menu_Opt_Graphics commits the choice through Time Settings
                // on OK. Wait until the startup tables have loaded so startup
                // doesn't flip the window present mode before saved options apply.
                if !scene.database.registered.is_empty() {
                    g.sync_to_screen = scene.timing.frame_rate
                        == ballance_host::scene::timing::FrameRate::Synchronized;
                }
                if let Some(tables) = &scene.system.database_tables {
                    match &self.seen_database_tables {
                        None => self.seen_database_tables = Some(tables.clone()),
                        Some(seen) if !Arc::ptr_eq(seen, tables) => {
                            self.seen_database_tables = Some(tables.clone());
                            updated_tables = Some(tables.clone());
                        }
                        _ => {}
                    }
                }
                let guest_cursor = scene
                    .environment
                    .get("cursor_visible")
                    .and_then(|value| value.boolean().ok())
                    .unwrap_or(true);
                g.cursor_visible = guest_cursor
                    || !input.window_focused
                    || !input.over_viewport
                    || self.settings_hover.is_some()
                    || self.general_open
                    || game.error.is_some();
            }
            if let Some(tables) = updated_tables {
                game.set_database_tables(tables.clone());
                let (prefs_changed, scores_changed) = player_scores::sync_from_database_tables(
                    &tables,
                    &mut self.preferences,
                    &mut self.highscores,
                );
                if prefs_changed && let Some(path) = &self.preference_path {
                    self.preferences.save(path)?;
                }
                if scores_changed && let Some(path) = &self.preference_path {
                    self.highscores.save(path)?;
                }
            }
            let settings = if game.error.is_none() {
                player_settings::Menu::layout(
                    &game.simulation.runtime_state().scene().borrow(),
                    &self.preferences,
                    self.general_open,
                )
            } else {
                player_settings::Menu::default()
            };
            update_hover(
                &mut self.hovered,
                game,
                self.settings_hover,
                self.general_open,
                &settings,
            );
        }
        self.was_playing = self.game.as_ref().is_some_and(Gameplay::needs_update);
        self.publish(g, false, fraction);
        Ok(())
    }

    fn draw(
        &mut self,
        root: &mut egui::Ui,
        g: &mut Gui,
        _: Option<&ballance_client::gui::RenderAdapterInfo>,
    ) {
        self.draw_status(root, g);
    }

    fn overlays(
        &mut self,
        g: &mut Gui,
        images: &mut bevy::prelude::Assets<bevy::prelude::Image>,
    ) -> Vec<ballance_client::render::overlay::Overlay> {
        self.collect_overlays(g, images)
    }

    fn draw_viewport(&mut self, root: &mut egui::Ui, g: &mut Gui) {
        self.draw_controls(root, g);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hover {
    Guest(u32),
    Setting(Control),
}

fn update_hover(
    previous: &mut Option<Hover>,
    game: &mut Gameplay,
    setting: Option<Control>,
    general_open: bool,
    settings: &player_settings::Menu,
) {
    let hovered = if game.needs_update() {
        setting.map(Hover::Setting).or_else(|| {
            if general_open {
                return None;
            }
            let shared = game.simulation.runtime_state().scene();
            hovered_button(&shared.borrow(), settings).map(Hover::Guest)
        })
    } else {
        None
    };
    if hovered.is_some() && hovered != *previous {
        game.audio.play_cue(b"Menu_click.wav");
    }
    *previous = hovered;
}

fn hovered_button(
    scene: &ballance_host::scene::SceneContext,
    settings: &player_settings::Menu,
) -> Option<u32> {
    let button = scene.pick_2d(scene.mouse_position).ok()??;
    if !settings.show_entity(button) {
        return None;
    }
    let object = scene.object(button).ok()?;
    let material = object.properties.get("material")?.object_id().ok()??;
    let highlighted = scene
        .object(material)
        .ok()?
        .name
        .eq_ignore_ascii_case(b"M_Button_Over");
    (highlighted || player_settings::graphics_choice_hover_material(scene, button).is_some())
        .then_some(button)
}

pub(crate) fn run(options: Options, runtime: GameplayRuntime, menu: Option<Box<dyn PlayerMenu>>) {
    let mut frontend = PlayerApp::new(runtime, menu);
    if options.profile.is_some()
        && let Some(limit) = std::env::var("BALLANCE_PLAYER_PROFILE_LIMIT")
            .ok()
            .and_then(|limit| limit.parse().ok())
            .filter(|limit| player_settings::FRAME_LIMITS.contains(limit))
    {
        frontend.preferences.frame_limit = limit;
    }
    ballance_client::gui::run_app(options, WINDOW, frontend);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ballance_host::assets::parameter::Value;

    #[test]
    fn player_menu_hover_queues_audio_once_per_entry() {
        let pack = ResourcePack::empty_native(["test", "Level_01"]);
        let config = SimulationConfig {
            entry_resource: "test".into(),
            ..Default::default()
        };
        let mut game =
            Gameplay::new(pack, config, GameplayRuntime::Rules, Entry::Original, 1).unwrap();
        {
            let scene = &mut game.simulation.runtime_state_mut().edit_world().scene;
            let button = scene.create(27, b"button".to_vec(), "test", true).unwrap();
            let material = scene
                .create(30, b"M_Button_Over".to_vec(), "test", true)
                .unwrap();
            scene.object_mut(button).unwrap().properties.insert(
                "material".into(),
                Value::object([0x55ab12cd, 0x22ae6a8b], Some(material)),
            );
        }

        let mut hovered = None;
        for (position, expected) in [
            ([-1., -1.], 0),
            ([0.5, 0.5], 1),
            ([0.5, 0.5], 0),
            ([-1., -1.], 0),
            ([0.5, 0.5], 1),
        ] {
            game.simulation
                .runtime_state_mut()
                .edit_world()
                .scene
                .mouse_position = position;
            update_hover(
                &mut hovered,
                &mut game,
                None,
                false,
                &player_settings::Menu::default(),
            );
            let voices = game.audio.take_instances();
            assert_eq!(voices.len(), expected);
            assert!(voices.iter().all(|sound| sound.file == b"Menu_click.wav"));
        }
    }
}
