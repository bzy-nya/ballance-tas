use crate::{
    desktop::{Gui, PlayerApp},
    gameplay::Entry,
};
use ballance_core::observation::LevelPhase;
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// The desktop frontend handles navigation and selection. The shared GUI
/// presents the authored menu scene and executes its presentation effects.
pub trait PlayerMenu {
    fn scene_ready(&mut self);
    fn click(&mut self, object: &[u8], assets: &Path) -> PlayerMenuClick;
    fn select_level(&mut self, level: u8, assets: &Path) -> PlayerMenuClick;
    fn level_started(&mut self);
    fn load_failed(&mut self) -> bool;
    fn reopen(&mut self);
}

#[cfg_attr(feature = "virtools", allow(dead_code))]
pub enum PlayerMenuClick {
    Forward,
    Consume,
    MissingLevel(u8),
    LoadLevel(u8),
}

impl PlayerApp {
    pub(super) fn desktop_menu_click(&mut self, g: &mut Gui, point: [f32; 2]) -> bool {
        let Some(menu) = &mut self.menu else {
            return false;
        };
        let Some(game) = self.game.as_ref().filter(|game| game.entry == Entry::Menu) else {
            return false;
        };
        let action = {
            let shared = game.simulation.runtime_state().scene();
            let scene = shared.borrow();
            let Some(object) = scene
                .pick_2d(point)
                .ok()
                .flatten()
                .and_then(|id| scene.object(id).ok())
            else {
                return false;
            };
            menu.click(&object.name, &g.options.assets)
        };
        self.apply_desktop_menu_action(g, action)
    }

    fn apply_desktop_menu_action(&mut self, g: &mut Gui, action: PlayerMenuClick) -> bool {
        match action {
            PlayerMenuClick::Forward => return false,
            PlayerMenuClick::Consume => (),
            PlayerMenuClick::MissingLevel(level) => {
                self.unavailable_level = Some((level, Instant::now() + Duration::from_secs(4)));
            }
            PlayerMenuClick::LoadLevel(level) => {
                self.level = level;
                self.open_level(g);
            }
        }
        true
    }

    pub(super) fn update_player_menu(&mut self, g: &mut Gui) {
        let Some(menu) = &mut self.menu else { return };
        if g.is_loading() {
            return;
        }
        let Some(game) = &mut self.game else {
            return;
        };
        if game.return_to_menu {
            menu.reopen();
            self.open_menu(g, true);
        } else if let Some(level) = game.next_level.take() {
            match menu.select_level(level, &g.options.assets) {
                PlayerMenuClick::LoadLevel(next) => {
                    self.level = next;
                    self.open_level(g);
                }
                PlayerMenuClick::MissingLevel(missing) => {
                    menu.reopen();
                    self.open_menu(g, true);
                    self.unavailable_level =
                        Some((missing, Instant::now() + Duration::from_secs(4)));
                }
                PlayerMenuClick::Forward | PlayerMenuClick::Consume => {
                    menu.reopen();
                    self.open_menu(g, true);
                }
            }
        } else if game.entry == Entry::Menu {
            if let Some(level) = game.level_selection.take() {
                let action = menu.select_level(level, &g.options.assets);
                let missing = matches!(action, PlayerMenuClick::MissingLevel(_));
                self.apply_desktop_menu_action(g, action);
                if missing {
                    self.restore_desktop_picker(g);
                }
                return;
            }
            if g.error.is_some() && menu.load_failed() {
                self.restore_desktop_picker(g);
                return;
            }
            if game.simulation.hooks().phase() == Some(LevelPhase::Menu) {
                menu.scene_ready();
            }
        } else if g.error.is_some() && menu.load_failed() {
            let error = g.error.clone();
            menu.reopen();
            self.open_menu(g, true);
            g.error = error;
        } else if let Some(error) = &game.error {
            let error = error.to_owned();
            menu.reopen();
            self.open_menu(g, true);
            g.error = Some(error);
        } else if game.simulation.hooks().phase() == Some(LevelPhase::Playing) {
            menu.level_started();
        }
    }

    fn restore_desktop_picker(&mut self, g: &mut Gui) {
        let Some(game) = &mut self.game else { return };
        let sim = &mut game.simulation;
        let scene = sim.runtime_state().scene();
        let script = scene.borrow().find("Menu", b"Menu_Start", 8);
        if let Err(error) = script.and_then(|script| sim.set_script_active(script, true, true)) {
            g.error = Some(error.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ballance_client::gui::{
        DeviceInput, Frontend, LoadedAssets, Options, attach_frontend,
        bevy::{
            input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll},
            prelude::*,
            window::PrimaryWindow,
        },
        egui,
    };
    use ballance_client::player::{NoReplay, Player};
    use ballance_core::{Result, resources::ResourcePack, runtime::GameplayRuntime};
    use std::{
        cell::{Cell, RefCell},
        fs,
        rc::Rc,
        thread,
    };

    struct TestFrontend(Rc<RefCell<PlayerApp>>);

    impl Frontend<NoReplay> for TestFrontend {
        fn start(&mut self, gui: &mut Gui) {
            self.0.borrow_mut().start(gui);
        }

        fn assets_loaded(&mut self, gui: &mut Gui, assets: LoadedAssets) -> Result<()> {
            self.0.borrow_mut().assets_loaded(gui, assets)
        }

        fn tick(&mut self, gui: &mut Gui, input: DeviceInput<'_>) -> Result<()> {
            self.0.borrow_mut().tick(gui, input)
        }
    }

    struct TestMenu(Rc<Cell<&'static str>>);

    impl PlayerMenu for TestMenu {
        fn scene_ready(&mut self) {
            if self.0.get() == "opening" {
                self.0.set("main");
            }
        }

        fn click(&mut self, object: &[u8], assets: &Path) -> PlayerMenuClick {
            if self.0.get() == "loading" {
                return PlayerMenuClick::Consume;
            }
            match object {
                b"M_Main_But_1" => {
                    self.0.set("select");
                    PlayerMenuClick::Forward
                }
                b"M_Start_But_01" if ResourcePack::has_native_level(assets, 1) => {
                    PlayerMenuClick::Forward
                }
                b"M_Start_But_01" => PlayerMenuClick::MissingLevel(1),
                name => panic!("unexpected original menu object {name:?}"),
            }
        }

        fn select_level(&mut self, level: u8, assets: &Path) -> PlayerMenuClick {
            if ResourcePack::has_native_level(assets, level) {
                self.0.set("loading");
                PlayerMenuClick::LoadLevel(level)
            } else {
                PlayerMenuClick::MissingLevel(level)
            }
        }

        fn level_started(&mut self) {
            self.0.set("game");
        }

        fn load_failed(&mut self) -> bool {
            self.0.set("failed");
            true
        }

        fn reopen(&mut self) {
            self.0.set("opening");
        }
    }

    fn update(app: &mut App) {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(17));
        app.update();
    }

    fn pickable(gui: &Gui, name: &[u8]) -> Option<[f32; 2]> {
        let game = gui.player.as_ref()?;
        let shared = game.presentation_scene()?;
        let scene = shared.borrow();
        let id = scene.find_global(name, 27)?;
        let [l, t, r, b] = scene.rect_2d(id).ok()?;
        let point = [(l + r) * 0.5, (t + b) * 0.5];
        (scene.pick_2d(point).ok().flatten() == Some(id)).then_some(point)
    }

    fn until(app: &mut App, stage: &str, ready: impl Fn(&Gui) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            update(app);
            let gui = app.world().non_send::<Gui>();
            if let Some(error) = gui
                .error
                .as_ref()
                .or_else(|| gui.player.as_ref().and_then(|p| p.error.as_ref()))
            {
                panic!("unexpected startup or level load failure: {error}");
            }
            if ready(&gui) {
                return;
            }
            if gui.is_loading() {
                thread::sleep(Duration::from_millis(1));
            }
        }
        let gui = app.world().non_send::<Gui>();
        let progress = gui.player.as_ref().map(|p| {
            (
                p.cursor,
                p.playing,
                p.starting,
                p.observation().map(|o| {
                    (
                        o.ball.is_some(),
                        o.input.as_ref().is_some_and(|i| i.keyboard.is_held(0xc8)),
                    )
                }),
            )
        });
        panic!("timed out waiting for {stage}: {progress:?}");
    }

    fn desktop_app(
        options: Options,
        runtime: GameplayRuntime,
        menu: Option<Box<dyn PlayerMenu>>,
    ) -> (App, Rc<RefCell<PlayerApp>>) {
        desktop_app_with_preferences(options, runtime, menu, None)
    }

    fn desktop_app_with_preferences(
        options: Options,
        runtime: GameplayRuntime,
        menu: Option<Box<dyn PlayerMenu>>,
        preference_path: Option<std::path::PathBuf>,
    ) -> (App, Rc<RefCell<PlayerApp>>) {
        let mut app = App::new();
        let frontend = Rc::new(RefCell::new(PlayerApp::with_preference_path(
            runtime,
            menu,
            preference_path,
        )));
        let gui = Gui::empty(options);
        attach_frontend(&mut app, gui, TestFrontend(frontend.clone()));
        app.init_resource::<Time>()
            .init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<ButtonInput<MouseButton>>()
            .init_resource::<AccumulatedMouseMotion>()
            .init_resource::<AccumulatedMouseScroll>();
        app.world_mut().spawn((
            Window {
                focused: true,
                resolution: (1440, 900).into(),
                ..default()
            },
            PrimaryWindow,
        ));
        (app, frontend)
    }

    fn point_window(app: &mut App, name: &[u8]) {
        let world = app.world_mut();
        let point = {
            let mut gui = world.non_send_mut::<Gui>();
            let point = pickable(&gui, name).unwrap();
            let size = gui.guest_size();
            gui.set_viewport(
                egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size[0], size[1])),
                1.,
            );
            point
        };
        world
            .query_filtered::<&mut Window, With<PrimaryWindow>>()
            .single_mut(world)
            .unwrap()
            .set_cursor_position(Some(Vec2::from_array(point)));
    }

    fn click_window(app: &mut App, name: &[u8]) {
        // Authored buttons become pickable while their page is sliding in.
        for _ in 0..75 {
            update(app);
        }
        point_window(app, name);
        update(app);
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Left);
        update(app);
        {
            let mut mouse = app.world_mut().resource_mut::<ButtonInput<MouseButton>>();
            mouse.clear();
            mouse.release(MouseButton::Left);
        }
        update(app);
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .clear();
    }

    fn assert_live_keyboard(app: &mut App) {
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::ArrowUp);
        until(app, "ball movement with the up arrow held", |g| {
            g.player
                .as_ref()
                .and_then(Player::observation)
                .is_some_and(|o| {
                    o.ball
                        .as_ref()
                        .is_some_and(|b| b.velocity[0].hypot(b.velocity[2]) > 0.01)
                        && o.input
                            .as_ref()
                            .is_some_and(|input| input.keyboard.is_held(0xc8))
                })
        });
    }

    #[test]
    fn options_keyboard_includes_general_between_back_and_graphics() {
        use crate::player_settings::Control;

        fn press(app: &mut App, key: KeyCode) {
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .press(key);
            for _ in 0..4 {
                update(app);
                app.world_mut()
                    .resource_mut::<ButtonInput<KeyCode>>()
                    .clear();
            }
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .release(key);
            update(app);
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .clear();
            update(app);
        }

        for runtime in [
            GameplayRuntime::Rules,
            #[cfg(feature = "virtools")]
            GameplayRuntime::Virtools,
        ] {
            let options = Options::default();
            let menu = (runtime == GameplayRuntime::Rules)
                .then(|| Box::new(crate::menu::Menu::new(&options.assets)) as Box<dyn PlayerMenu>);
            let (mut app, frontend) = desktop_app(options, runtime, menu);
            until(&mut app, "main menu options", |g| {
                pickable(g, b"M_Main_But_3").is_some()
            });
            click_window(&mut app, b"M_Main_But_3");
            for _ in 0..75 {
                update(&mut app);
            }
            let graphics = b"M_Options_But_1".as_slice();
            let back = b"M_Options_But_Back".as_slice();
            let highlighted = |name| {
                let player = frontend.borrow();
                let shared = player
                    .game
                    .as_ref()
                    .unwrap()
                    .simulation
                    .runtime_state()
                    .scene();
                let scene = shared.borrow();
                let id = scene.find_global(name, 27).unwrap();
                if let Some((button, mat)) = player.settings_hover_material(&scene)
                    && button == id
                {
                    return scene.object(mat).unwrap().name == b"M_Button_Over";
                }
                let material = scene.object(id).unwrap().properties["material"]
                    .object_id()
                    .unwrap()
                    .unwrap();
                scene.object(material).unwrap().name == b"M_Button_Over"
            };
            // Leave the pointer over Graphics while navigating with held keys.
            point_window(&mut app, graphics);
            update(&mut app);
            assert!(highlighted(graphics), "{runtime:?}");
            press(&mut app, KeyCode::ArrowUp);
            assert_eq!(
                frontend.borrow().settings_hover,
                Some(Control::General),
                "{runtime:?}"
            );
            assert!(!highlighted(graphics) && !highlighted(back));
            press(&mut app, KeyCode::ArrowUp);
            assert!(highlighted(back), "{runtime:?}");
            press(&mut app, KeyCode::ArrowDown);
            assert_eq!(
                frontend.borrow().settings_hover,
                Some(Control::General),
                "{runtime:?}"
            );
            press(&mut app, KeyCode::Enter);
            assert!(frontend.borrow().general_open, "{runtime:?}");
            press(&mut app, KeyCode::Escape);
            assert!(!frontend.borrow().general_open);
            assert_eq!(
                frontend.borrow().settings_hover,
                Some(Control::General),
                "{runtime:?}"
            );
            press(&mut app, KeyCode::ArrowDown);
            assert!(highlighted(graphics), "{runtime:?}");
            assert_eq!(frontend.borrow().settings_hover, None);
            // Mouse movement can reclaim focus. Continue without a pointer.
            point_window(&mut app, back);
            update(&mut app);
            assert!(highlighted(back));
            let world = app.world_mut();
            world
                .query_filtered::<&mut Window, With<PrimaryWindow>>()
                .single_mut(world)
                .unwrap()
                .set_cursor_position(None);
            press(&mut app, KeyCode::ArrowDown);
            assert_eq!(frontend.borrow().settings_hover, Some(Control::General));
            for name in [graphics, b"M_Options_But_2", b"M_Options_But_3", back] {
                press(&mut app, KeyCode::ArrowDown);
                assert!(highlighted(name), "{runtime:?} {name:?}");
            }
            press(&mut app, KeyCode::ArrowDown);
            press(&mut app, KeyCode::ArrowDown);
            assert!(highlighted(graphics));
            press(&mut app, KeyCode::Enter);
            until(&mut app, "graphics settings", |g| {
                pickable(g, b"M_Opt_Gra_Back").is_some()
            });
        }
    }

    #[test]
    fn graphics_sync_changes_the_desktop_on_ok_and_fills_the_selected_button() {
        #[cfg(feature = "virtools")]
        check_graphics_sync(GameplayRuntime::Virtools, None);
        check_graphics_sync(
            GameplayRuntime::Rules,
            Some(Box::new(crate::menu::Menu::new(&Options::default().assets))),
        );
    }

    #[test]
    fn material_detail_toggles_independently_and_survives_restart() {
        use crate::player_settings::Control;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("language");
        let mut gui = Gui::empty(Options::default());
        for enabled in [true, false] {
            let mut player =
                PlayerApp::with_preference_path(GameplayRuntime::Rules, None, Some(path.clone()));
            assert_ne!(player.preferences.material_detail, enabled);
            let action = Control::MaterialDetail.action(&player.preferences);
            player.apply(&mut gui, action).unwrap();
            assert_eq!(gui.material_detail, enabled);
            assert!(!player.preferences.per_pixel_raytrace);
            assert_eq!(
                crate::player_settings::Preferences::load(&path).material_detail,
                enabled
            );
        }
    }

    #[test]
    fn msaa_cycles_applies_to_gui_and_persists_across_restarts() {
        use crate::player_settings::{Control, MsaaSamples, Preferences};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("language");
        let mut gui = Gui::empty(Options::default());
        for (expected_pref, expected_bevy) in [
            (MsaaSamples::Off, Msaa::Off),
            (MsaaSamples::Sample2, Msaa::Sample2),
            (MsaaSamples::Sample4, Msaa::Sample4),
        ] {
            let mut player =
                PlayerApp::with_preference_path(GameplayRuntime::Rules, None, Some(path.clone()));
            let action = Control::Msaa.action(&player.preferences);
            player.apply(&mut gui, action).unwrap();
            assert_eq!(player.preferences.msaa, expected_pref);
            assert_eq!(gui.msaa, expected_bevy);
            assert_eq!(Preferences::load(&path).msaa, expected_pref);
        }
    }

    #[test]
    fn general_and_graphics_pages_support_full_keyboard_navigation() {
        use crate::player_settings::{Control, MsaaSamples};

        fn press(app: &mut App, key: KeyCode) {
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .press(key);
            for _ in 0..4 {
                update(app);
                app.world_mut()
                    .resource_mut::<ButtonInput<KeyCode>>()
                    .clear();
            }
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .release(key);
            update(app);
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .clear();
            update(app);
        }

        for runtime in [
            GameplayRuntime::Rules,
            #[cfg(feature = "virtools")]
            GameplayRuntime::Virtools,
        ] {
            let options = Options::default();
            let menu = (runtime == GameplayRuntime::Rules)
                .then(|| Box::new(crate::menu::Menu::new(&options.assets)) as Box<dyn PlayerMenu>);
            let (mut app, frontend) = desktop_app(options, runtime, menu);
            until(&mut app, "main menu options", |g| {
                pickable(g, b"M_Main_But_3").is_some()
            });
            click_window(&mut app, b"M_Main_But_3");
            for _ in 0..75 {
                update(&mut app);
            }
            // Clear pointer so keyboard navigation owns focus.
            let world = app.world_mut();
            world
                .query_filtered::<&mut Window, With<PrimaryWindow>>()
                .single_mut(world)
                .unwrap()
                .set_cursor_position(None);

            // Navigate to General and open it.
            press(&mut app, KeyCode::ArrowUp);
            assert_eq!(frontend.borrow().settings_hover, Some(Control::General));
            press(&mut app, KeyCode::Enter);
            assert!(frontend.borrow().general_open, "{runtime:?}");

            // General page: ArrowDown -> Language -> Fps(Yes) -> Space toggles show_fps -> ArrowDown -> Back -> Enter closes.
            press(&mut app, KeyCode::ArrowDown);
            assert_eq!(frontend.borrow().settings_hover, Some(Control::Language));
            press(&mut app, KeyCode::ArrowDown);
            assert_eq!(frontend.borrow().settings_hover, Some(Control::Fps(true)));
            press(&mut app, KeyCode::Space);
            assert!(frontend.borrow().preferences.show_fps, "{runtime:?}");
            press(&mut app, KeyCode::ArrowRight);
            assert_eq!(frontend.borrow().settings_hover, Some(Control::Fps(false)));
            press(&mut app, KeyCode::Enter);
            assert!(!frontend.borrow().preferences.show_fps, "{runtime:?}");
            press(&mut app, KeyCode::ArrowDown);
            assert_eq!(
                frontend.borrow().settings_hover,
                Some(Control::Timer(false))
            );
            press(&mut app, KeyCode::ArrowLeft);
            assert_eq!(frontend.borrow().settings_hover, Some(Control::Timer(true)));
            press(&mut app, KeyCode::Enter);
            assert!(frontend.borrow().preferences.show_timer, "{runtime:?}");
            press(&mut app, KeyCode::ArrowDown);
            assert_eq!(frontend.borrow().settings_hover, Some(Control::Back));
            press(&mut app, KeyCode::Enter);
            assert!(!frontend.borrow().general_open, "{runtime:?}");

            // Open Graphics via keyboard.
            press(&mut app, KeyCode::ArrowDown);
            press(&mut app, KeyCode::Enter);
            until(&mut app, "graphics settings", |g| {
                pickable(g, b"M_Opt_Gra_Back").is_some()
            });
            for _ in 0..75 {
                update(&mut app);
            }

            // Graphics 2-column grid: AspectRatio -> Fullscreen -> Clouds -> PerPixelRT -> MaterialDetail -> MSAA -> cycle MSAA -> Escape back.
            press(&mut app, KeyCode::ArrowDown);
            assert_eq!(
                frontend.borrow().settings_hover,
                Some(Control::AspectRatio),
                "{runtime:?}"
            );
            press(&mut app, KeyCode::ArrowRight);
            assert_eq!(
                frontend.borrow().settings_hover,
                Some(Control::Fullscreen),
                "{runtime:?}"
            );
            press(&mut app, KeyCode::ArrowDown); // Clouds (native)
            assert_eq!(frontend.borrow().settings_hover, None, "{runtime:?}");
            press(&mut app, KeyCode::ArrowDown);
            assert_eq!(
                frontend.borrow().settings_hover,
                Some(Control::PerPixelRaytrace),
                "{runtime:?}"
            );
            press(&mut app, KeyCode::ArrowDown);
            assert_eq!(
                frontend.borrow().settings_hover,
                Some(Control::MaterialDetail),
                "{runtime:?}"
            );
            press(&mut app, KeyCode::ArrowDown);
            assert_eq!(
                frontend.borrow().settings_hover,
                Some(Control::Msaa),
                "{runtime:?}"
            );
            assert_eq!(frontend.borrow().preferences.msaa, MsaaSamples::Sample4);
            press(&mut app, KeyCode::Enter);
            assert_eq!(
                frontend.borrow().preferences.msaa,
                MsaaSamples::Off,
                "{runtime:?}"
            );
            assert_eq!(app.world().non_send::<Gui>().msaa, Msaa::Off);
            press(&mut app, KeyCode::Space);
            assert_eq!(
                frontend.borrow().preferences.msaa,
                MsaaSamples::Sample2,
                "{runtime:?}"
            );
            assert_eq!(app.world().non_send::<Gui>().msaa, Msaa::Sample2);

            // Escape returns from Graphics to Options.
            press(&mut app, KeyCode::Escape);
            until(&mut app, "options menu after graphics escape", |g| {
                pickable(g, b"M_Options_But_1").is_some()
            });
        }
    }

    #[test]
    fn graphics_sync_persists_across_player_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let pref_path = dir.path().join("language");
        for expected in [true, false] {
            let (mut app, _) = desktop_app_with_preferences(
                Options::default(),
                GameplayRuntime::Rules,
                Some(Box::new(crate::menu::Menu::new(&Options::default().assets))),
                Some(pref_path.clone()),
            );
            until(&mut app, "main menu options", |g| {
                pickable(g, b"M_Main_But_3").is_some()
            });
            click_window(&mut app, b"M_Main_But_3");
            click_window(&mut app, b"M_Options_But_1");
            for _ in 0..75 {
                update(&mut app);
            }
            let target = if expected {
                b"M_Opt_Gra_SynchYes".as_slice()
            } else {
                b"M_Opt_Gra_SynchNo".as_slice()
            };
            click_window(&mut app, target);
            click_window(&mut app, b"M_Opt_Gra_Back");
            for _ in 0..80 {
                update(&mut app);
            }
            assert_eq!(app.world().non_send::<Gui>().sync_to_screen, expected);
            assert!(!dir.path().join("Database.tdb").exists());
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(dir.path().join("settings.json")).unwrap())
                    .unwrap();
            assert_eq!(saved["sync_to_screen"], serde_json::json!(expected));
            drop(app);

            // Cold restart must start with the saved VSync choice and show it selected in Graphics.
            let (mut restarted, _) = desktop_app_with_preferences(
                Options::default(),
                GameplayRuntime::Rules,
                Some(Box::new(crate::menu::Menu::new(&Options::default().assets))),
                Some(pref_path.clone()),
            );
            assert_eq!(restarted.world().non_send::<Gui>().sync_to_screen, expected);
            until(&mut restarted, "restarted main menu options", |g| {
                pickable(g, b"M_Main_But_3").is_some()
            });
            assert_eq!(restarted.world().non_send::<Gui>().sync_to_screen, expected);
            click_window(&mut restarted, b"M_Main_But_3");
            click_window(&mut restarted, b"M_Options_But_1");
            for _ in 0..75 {
                update(&mut restarted);
            }
            let gui = restarted.world().non_send::<Gui>();
            let shared = gui.player.as_ref().unwrap().presentation_scene().unwrap();
            let scene = shared.borrow();
            let material = |button| {
                let id = scene.find_global(button, 27).unwrap();
                let value = &scene.object(id).unwrap().properties["material"];
                scene
                    .object(value.object_id().unwrap().unwrap())
                    .unwrap()
                    .name
                    .clone()
            };
            let [selected, other] = if expected {
                [
                    b"M_Opt_Gra_SynchYes".as_slice(),
                    b"M_Opt_Gra_SynchNo".as_slice(),
                ]
            } else {
                [
                    b"M_Opt_Gra_SynchNo".as_slice(),
                    b"M_Opt_Gra_SynchYes".as_slice(),
                ]
            };
            assert_eq!(material(selected), b"M_Button_Up");
            assert_eq!(material(other), b"M_Button_Inactive");
        }
    }

    #[test]
    fn plain_text_highscores_load_and_persist_without_database_tdb() {
        let workspace = Options::default().assets;
        let installation = tempfile::tempdir().unwrap();
        let root = installation.path();
        fs::create_dir(root.join("runtime")).unwrap();
        for file in ["menu.pack", "resource.pack"] {
            fs::copy(
                workspace.join("runtime").join(file),
                root.join("runtime").join(file),
            )
            .unwrap();
        }

        let prefs_dir = tempfile::tempdir().unwrap();
        let pref_path = prefs_dir.path().join("language");
        fs::write(
            prefs_dir.path().join("highscores.txt"),
            "[Level 01]\nRunner\t9999\n",
        )
        .unwrap();

        let (mut app, frontend) = desktop_app_with_preferences(
            Options {
                assets: root.to_path_buf(),
                ..Default::default()
            },
            GameplayRuntime::Rules,
            Some(Box::new(crate::menu::Menu::new(root))),
            Some(pref_path.clone()),
        );
        until(&mut app, "main menu loaded without Database.tdb", |g| {
            pickable(g, b"M_Main_But_1").is_some()
        });

        {
            let mut state = frontend.borrow_mut();
            let game = state.game.as_mut().unwrap();
            let scene = &mut game.simulation.runtime_state_mut().edit_world().scene;
            let id = scene.find_global(b"DB_Highscore_Lv01", 52).unwrap();
            let top = &scene.tables[&id].rows[0];
            assert_eq!(
                top,
                &[
                    ballance_host::assets::table::Cell::String(b"Runner".to_vec()),
                    ballance_host::assets::table::Cell::Integer(9999),
                ]
            );
            scene.tables.get_mut(&id).unwrap().rows[0] = vec![
                ballance_host::assets::table::Cell::String(b"Champion".to_vec()),
                ballance_host::assets::table::Cell::Integer(12345),
            ];
            assert!(scene.save_database("base", 0));
        }

        update(&mut app);
        let text = fs::read_to_string(prefs_dir.path().join("highscores.txt")).unwrap();
        assert!(text.contains("[Level 01]"));
        assert!(text.contains("Champion\t12345"));
        assert!(!prefs_dir.path().join("Database.tdb").exists());
    }

    fn check_graphics_sync(runtime: GameplayRuntime, menu: Option<Box<dyn PlayerMenu>>) {
        let (mut app, frontend) = desktop_app(Options::default(), runtime, menu);
        until(&mut app, "main menu options", |g| {
            pickable(g, b"M_Main_But_3").is_some()
        });
        click_window(&mut app, b"M_Main_But_3");
        let yes = b"M_Opt_Gra_SynchYes".as_slice();
        let no = b"M_Opt_Gra_SynchNo".as_slice();
        let current_sync = |app: &App| app.world().non_send::<Gui>().sync_to_screen;
        let initial = current_sync(&app);
        for enabled in [!initial, initial] {
            click_window(&mut app, b"M_Options_But_1");
            for _ in 0..75 {
                update(&mut app);
            }
            check_graphics_choice_hover(&mut app, &frontend, [yes, no]);
            check_graphics_choice_hover(
                &mut app,
                &frontend,
                [b"M_Opt_Gra_CloudsYes", b"M_Opt_Gra_CloudsNo"],
            );
            let [selected, other] = if enabled { [yes, no] } else { [no, yes] };
            click_window(&mut app, selected);
            assert_ne!(current_sync(&app), enabled);
            {
                let gui = app.world().non_send::<Gui>();
                let shared = gui.player.as_ref().unwrap().presentation_scene().unwrap();
                let scene = shared.borrow();
                let material = |button| {
                    let id = scene.find_global(button, 27).unwrap();
                    let value = &scene.object(id).unwrap().properties["material"];
                    &scene
                        .object(value.object_id().unwrap().unwrap())
                        .unwrap()
                        .name
                };
                assert_eq!(material(selected), b"M_Button_Over", "{runtime:?}");
                assert_eq!(material(other), b"M_Button_Inactive", "{runtime:?}");
            }
            click_window(&mut app, b"M_Opt_Gra_Back");
            for _ in 0..80 {
                update(&mut app);
            }
            let gui = app.world().non_send::<Gui>();
            assert_eq!(
                gui.sync_to_screen,
                enabled,
                "{runtime:?} after Graphics OK (Options visible: {}, Graphics visible: {})",
                pickable(gui, b"M_Options_But_1").is_some(),
                pickable(gui, b"M_Opt_Gra_Back").is_some()
            );
            assert!(pickable(gui, b"M_Options_But_1").is_some(), "{runtime:?}");
        }
    }

    fn check_graphics_choice_hover(
        app: &mut App,
        frontend: &RefCell<PlayerApp>,
        names: [&[u8]; 2],
    ) {
        let state = |app: &App| {
            let gui = app.world().non_send::<Gui>();
            let shared = gui.player.as_ref().unwrap().presentation_scene().unwrap();
            let scene = shared.borrow();
            names.map(|name| {
                let id = scene.find_global(name, 27).unwrap();
                let material = scene.object(id).unwrap().properties["material"]
                    .object_id()
                    .unwrap()
                    .unwrap();
                (
                    material,
                    scene.object(material).unwrap().name.clone(),
                    scene.rect_2d(id).unwrap(),
                )
            })
        };
        let mut images = Assets::default();
        let mut drawn = |app: &mut App, bounds: [[f32; 4]; 2]| {
            let mut gui = app.world_mut().non_send_mut::<Gui>();
            let overlays = frontend.borrow().collect_overlays(&mut gui, &mut images);
            bounds.map(|bounds| {
                overlays
                    .iter()
                    .filter(|overlay| overlay.bounds == bounds)
                    .find_map(|overlay| overlay.image.clone())
                    .unwrap()
            })
        };
        let world = app.world_mut();
        world
            .query_filtered::<&mut Window, With<PrimaryWindow>>()
            .single_mut(world)
            .unwrap()
            .set_cursor_position(None);
        for _ in 0..3 {
            update(app);
        }
        let before = state(app);
        let inactive = before
            .iter()
            .position(|(_, name, _)| name == b"M_Button_Inactive")
            .unwrap();
        let selected = 1 - inactive;
        let bounds = std::array::from_fn(|i| before[i].2);
        let idle = drawn(app, bounds);
        point_window(app, names[inactive]);
        for _ in 0..3 {
            update(app);
        }
        let hovering = drawn(app, bounds);
        assert_ne!(
            hovering[inactive],
            idle[inactive],
            "inactive button {} should highlight on hover",
            String::from_utf8_lossy(names[inactive])
        );
        assert_ne!(hovering[inactive], hovering[selected]);
        assert_eq!(
            state(app)[inactive],
            before[inactive],
            "hover must preserve the menu selection"
        );

        point_window(app, names[selected]);
        for _ in 0..3 {
            update(app);
        }
        assert_eq!(
            drawn(app, bounds)[inactive],
            idle[inactive],
            "highlight should clear when the pointer leaves"
        );
    }

    #[cfg(feature = "virtools")]
    #[test]
    fn virtools_desktop_starts_a_level_and_samples_live_input() {
        let (mut app, frontend) = desktop_app(Options::default(), GameplayRuntime::Virtools, None);
        until(&mut app, "main menu", |g| {
            pickable(g, b"M_Main_But_1").is_some()
        });
        click_window(&mut app, b"M_Main_But_1");
        until(&mut app, "level picker", |g| {
            pickable(g, b"M_Start_But_01").is_some()
        });
        click_window(&mut app, b"M_Start_But_01");
        until(&mut app, "level 1 gameplay", |_| {
            let frontend = frontend.borrow();
            frontend.game.as_ref().is_some_and(|game| {
                game.simulation.hooks().phase() == Some(LevelPhase::Playing)
                    && game
                        .simulation
                        .observation()
                        .and_then(|o| o.world.as_ref())
                        .and_then(|world| world.level.as_ref())
                        .is_some_and(|level| level.name == "Level_01")
            })
        });
        assert_live_keyboard(&mut app);
    }

    #[test]
    fn rules_desktop_starts_a_level_and_samples_live_input() {
        let status = Rc::new(Cell::new("opening"));
        let (mut app, _) = desktop_app(
            Options::default(),
            GameplayRuntime::Rules,
            Some(Box::new(TestMenu(status.clone()))),
        );
        until(&mut app, "Rules main menu", |g| {
            status.get() == "main" && pickable(g, b"M_Main_But_1").is_some()
        });
        click_window(&mut app, b"M_Main_But_1");
        until(&mut app, "Rules level picker", |g| {
            pickable(g, b"M_Start_But_01").is_some()
        });
        click_window(&mut app, b"M_Start_But_01");
        until(&mut app, "Rules level gameplay", |_| status.get() == "game");
        assert_live_keyboard(&mut app);
    }

    #[test]
    fn native_player_runs_menu_and_level_from_only_player_and_runtime_packs() {
        let workspace = Options::default().assets;
        let installation = tempfile::tempdir().unwrap();
        let root = installation.path();
        fs::create_dir(root.join("runtime")).unwrap();
        for file in ["menu.pack", "resource.pack", "shared.pack", "Level_01.pack"] {
            fs::copy(
                workspace.join("runtime").join(file),
                root.join("runtime").join(file),
            )
            .unwrap();
        }
        let status = Rc::new(Cell::new("opening"));
        let (mut app, frontend) = desktop_app(
            Options {
                assets: root.to_path_buf(),
                ..Default::default()
            },
            GameplayRuntime::Rules,
            Some(Box::new(TestMenu(status.clone()))),
        );
        until(&mut app, "packed main menu", |g| {
            status.get() == "main" && pickable(g, b"M_Main_But_1").is_some()
        });
        {
            let state = frontend.borrow();
            let game = state.game.as_ref().unwrap();
            let shared = game.simulation.runtime_state().scene();
            let scene = shared.borrow();
            let click_wav = scene.system.file(b"Menu_click.wav").unwrap();
            assert_eq!(&click_wav[..4], b"OggS");
            assert!(
                scene
                    .system
                    .file(b"..\\Textures\\sky\\Sky_A_Back.bmp")
                    .is_some()
            );
            assert!(scene.system.file(b"../Text/Tutorial1.txt").is_some());
        }
        // Verify PNG texture decode from resource.pack works with zero loose Textures/.
        {
            let mut images = Assets::<Image>::default();
            let mut view = ballance_client::render::scene::SceneView::new(root).unwrap();
            let mut gui = app.world_mut().non_send_mut::<Gui>();
            let scene_ref = gui.player.as_ref().unwrap().presentation_scene().unwrap();
            let scene = scene_ref.borrow();
            let sky_tex = scene
                .resources
                .get("MenuLevel")
                .and_then(|r| r.source.presentation.textures.values().next())
                .and_then(|t| t.files.first())
                .cloned();
            assert!(sky_tex.is_some());
            view.predecode_pack_textures(
                &frontend.borrow().game.as_ref().unwrap().pack,
                &std::collections::HashSet::new(),
            );
            assert!(view.warnings.is_empty(), "warnings: {:?}", view.warnings);
            let _ = (&mut images, &mut gui);
        }

        click_window(&mut app, b"M_Main_But_1");
        until(&mut app, "packed level picker", |g| {
            pickable(g, b"M_Start_But_01").is_some()
        });
        click_window(&mut app, b"M_Start_But_01");
        until(&mut app, "packed level gameplay", |_| {
            status.get() == "game"
        });
        assert_live_keyboard(&mut app);
    }

    #[test]
    fn authored_menu_opens_without_any_level_package_and_loads_level_one_only_after_selection() {
        let workspace = Options::default().assets;
        let installation = tempfile::tempdir().unwrap();
        let root = installation.path();
        fs::create_dir(root.join("runtime")).unwrap();
        for file in ["menu.pack", "resource.pack"] {
            fs::copy(
                workspace.join("runtime").join(file),
                root.join("runtime").join(file),
            )
            .unwrap();
        }
        let status = Rc::new(Cell::new("opening"));
        let (mut app, frontend) = desktop_app(
            Options {
                assets: root.to_path_buf(),
                ..Default::default()
            },
            GameplayRuntime::Rules,
            Some(Box::new(TestMenu(status.clone()))),
        );
        until(&mut app, "Rules main menu", |g| {
            status.get() == "main" && pickable(g, b"M_Main_But_1").is_some()
        });

        {
            let state = frontend.borrow();
            let game = state.game.as_ref().unwrap();
            assert!(game.entry == Entry::Menu);
            assert!(game.pack.resource("Level_01").is_err());
            assert!(
                game.simulation
                    .runtime_state()
                    .scene()
                    .borrow()
                    .resources
                    .contains_key("MenuLevel")
            );
        }
        click_window(&mut app, b"M_Main_But_1");
        until(&mut app, "Rules level picker", |g| {
            status.get() == "select" && pickable(g, b"M_Start_But_01").is_some()
        });

        click_window(&mut app, b"M_Start_But_01");
        assert_eq!(
            frontend.borrow().unavailable_level.map(|notice| notice.0),
            Some(1)
        );
        assert!(!app.world().non_send::<Gui>().is_loading());
        frontend.borrow_mut().unavailable_level = None;

        point_window(&mut app, b"M_Start_But_01");
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Enter);
        update(&mut app);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(KeyCode::Enter);
        update(&mut app);
        until(&mut app, "unavailable level notice", |g| {
            frontend.borrow().unavailable_level.is_some()
                && pickable(g, b"M_Start_But_01").is_some()
        });

        for name in ["Level_01.pack", "shared.pack"] {
            fs::copy(
                workspace.join("runtime").join(name),
                root.join("runtime").join(name),
            )
            .unwrap();
        }
        assert!(frontend.borrow().game.as_ref().unwrap().entry == Entry::Menu);
        click_window(&mut app, b"M_Start_But_01");

        until(&mut app, "Rules level gameplay", |_| status.get() == "game");
        let state = frontend.borrow();
        let game = state.game.as_ref().unwrap();
        let scene = game.simulation.runtime_state().scene();
        let scene = scene.borrow();
        assert!(scene.resources.contains_key("Level_01"));
        assert!(!scene.resources.contains_key("Intro"));
        assert!(!scene.resources.contains_key("MenuLevel"));

        // Another load must check this installation even while the first game owns the catalog.
        fs::write(root.join("runtime/shared.pack"), b"different catalog").unwrap();
        let error = ResourcePack::load_native_level(root, 1).err().unwrap();
        assert!(error.0.contains("hash does not match") && error.0.contains("shared.pack"));
    }

    #[test]
    fn rules_desktop_next_level_from_end_menu_loads_level_two() {
        let (mut app, frontend) = desktop_app(
            Options::default(),
            GameplayRuntime::Rules,
            Some(Box::new(crate::menu::Menu::new(&Options::default().assets))),
        );
        until(&mut app, "Rules main menu", |g| {
            pickable(g, b"M_Main_But_1").is_some()
        });
        click_window(&mut app, b"M_Main_But_1");
        until(&mut app, "Rules level picker", |g| {
            pickable(g, b"M_Start_But_01").is_some()
        });
        click_window(&mut app, b"M_Start_But_01");
        until(&mut app, "Level 1 playing", |_| {
            frontend
                .borrow()
                .game
                .as_ref()
                .is_some_and(|game| game.simulation.hooks().phase() == Some(LevelPhase::Playing))
        });
        // Enable god_mode in Level 1's live scene and re-init Gameplay_Init + Gameplay_Events
        // so pressing Digit3 exercises the full Level_Finish -> Menu_Score -> Highscore -> Menu_End flow.
        {
            let mut state = frontend.borrow_mut();
            let game = state.game.as_mut().unwrap();
            let scene = game.simulation.runtime_state().scene();
            let settings = scene.borrow().find_global(b"GameSettings", 52).unwrap();
            let mut edit = game.simulation.runtime_state_mut().edit_world();
            let params = edit.parameters;
            edit.scene
                .tables
                .get_mut(&settings)
                .unwrap()
                .set_cell(
                    0,
                    6,
                    &ballance_host::assets::parameter::Value::integer(1),
                    &params,
                )
                .unwrap();
            drop(edit);
            let scene = game.simulation.runtime_state().scene();
            let init = scene.borrow().find_global(b"Gameplay_Init", 8).unwrap();
            let events = scene.borrow().find_global(b"Gameplay_Events", 8).unwrap();
            game.simulation.set_script_active(init, true, true).unwrap();
            drop(state);
            for _ in 0..3 {
                update(&mut app);
            }
            let mut state = frontend.borrow_mut();
            let game = state.game.as_mut().unwrap();
            game.simulation
                .set_script_active(events, true, true)
                .unwrap();
        }
        for _ in 0..3 {
            update(&mut app);
        }
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Digit3);
        for _ in 0..5 {
            update(&mut app);
        }
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        // Wait for OnLevelFinish -> press Space to skip finish wait -> Menu_Score -> Highscore -> Menu_End
        until(&mut app, "Level 1 finished", |_| {
            frontend
                .borrow()
                .game
                .as_ref()
                .is_some_and(|game| game.simulation.hooks().phase() == Some(LevelPhase::Finished))
        });
        // Advance through finish wait -> Menu_Score -> Menu_HighscoreEntry -> Menu_Highscore -> Menu_End.
        let mut reached_end = false;
        let mut ticks = 0u32;
        for _ in 0..1600 {
            let (end_visible, high_entry_ok, high_next) = {
                let gui = app.world().non_send::<Gui>();
                if let Some(error) = gui
                    .error
                    .as_ref()
                    .or_else(|| gui.player.as_ref().and_then(|p| p.error.as_ref()))
                {
                    panic!("unexpected error during end sequence: {error}");
                }
                if pickable(&gui, b"M_End_But_5").is_some() {
                    reached_end = true;
                    break;
                }
                let end_vis = gui
                    .player
                    .as_ref()
                    .and_then(|p| p.presentation_scene())
                    .is_some_and(|shared| {
                        let scene = shared.borrow();
                        scene
                            .find_global(b"M_End_But_5", 27)
                            .and_then(|id| scene.visible_2d(id).ok())
                            .unwrap_or(false)
                    });
                (
                    end_vis,
                    pickable(&gui, b"M_HighEntry_But_1").is_some(),
                    pickable(&gui, b"M_Highscore_But_Back").is_some(),
                )
            };
            if high_entry_ok {
                click_window(&mut app, b"M_HighEntry_But_1");
            } else if high_next {
                click_window(&mut app, b"M_Highscore_But_Back");
            } else if !end_visible {
                if ticks % 10 == 0 {
                    app.world_mut()
                        .resource_mut::<ButtonInput<KeyCode>>()
                        .press(KeyCode::Space);
                } else if ticks % 10 == 2 {
                    app.world_mut()
                        .resource_mut::<ButtonInput<KeyCode>>()
                        .clear();
                }
            } else {
                app.world_mut()
                    .resource_mut::<ButtonInput<KeyCode>>()
                    .clear();
            }
            update(&mut app);
            ticks += 1;
        }
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        assert!(reached_end, "did not reach Menu_End after Level_Finish");
        click_window(&mut app, b"M_End_But_5");
        until(&mut app, "Level 2 playing", |_| {
            let state = frontend.borrow();
            state.level == 2
                && state.game.as_ref().is_some_and(|game| {
                    game.simulation.hooks().phase() == Some(LevelPhase::Playing)
                        && game
                            .simulation
                            .runtime_state()
                            .scene()
                            .borrow()
                            .resources
                            .contains_key("Level_02")
                })
        });
    }
}
