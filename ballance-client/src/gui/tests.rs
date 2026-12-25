use super::*;
use crate::test_recording::TestRecording as Recording;
type Gui = super::Gui<Recording>;
type Player = crate::player::Player<Recording>;

#[test]
fn msaa_defaults_to_four_samples_and_accepts_explicit_overrides() {
    assert_eq!(msaa_setting(None), Msaa::Sample4);
    assert_eq!(msaa_setting(Some("4x")), Msaa::Sample4);
    assert_eq!(msaa_setting(Some(" 2X ")), Msaa::Sample2);
    assert_eq!(msaa_setting(Some("off")), Msaa::Off);
}

fn idle_player() -> Player {
    let pack = ResourcePack::empty_native(["test", "Level_01"]);
    Player::new(
        pack,
        SimulationConfig {
            entry_resource: "test".into(),
            ..Default::default()
        },
    )
}

#[test]
fn replay_at_16x_keeps_rendering_and_handling_input_while_physics_is_blocked() {
    use ballance_core::{
        Simulation,
        physics::{
            DeltaTime,
            world::{DriverOutput, PhysicsDriver, WorldCommand},
        },
        tas_support::{BmlCompatibility, sr_timer::SrTimerVersion},
    };
    use std::sync::Mutex;

    struct SlowStep {
        steps: usize,
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    impl PhysicsDriver for SlowStep {
        fn name(&self) -> &str {
            "stalled test solver"
        }
        fn advance(
            &mut self,
            _: &[WorldCommand],
            _: f32,
        ) -> ballance_core::physics::Result<DriverOutput> {
            self.steps += 1;
            if self.steps == 40 {
                self.entered.send(()).unwrap();
                self.release
                    .get_mut()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
            }
            Ok(DriverOutput::default())
        }
    }

    struct TestStudio;
    impl Frontend<Recording> for TestStudio {
        fn draw(&mut self, ui: &mut egui::Ui, g: &mut Gui, _: Option<&RenderAdapterInfo>) {
            ui.label(format!("Input {}", g.player.as_ref().unwrap().cursor));
        }
        fn tick(&mut self, g: &mut Gui, input: DeviceInput<'_>) -> Result<()> {
            if input.focused && input.keys.just_pressed(KeyCode::F6) {
                g.playback(PlaybackAction::Pause)?;
            }
            Ok(())
        }
        fn confirm_close(&mut self, _: &mut Gui) -> Result<bool> {
            Ok(true)
        }
    }

    let (entered, blocked) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let movie = Recording::new(
        (0..120)
            .map(|i| {
                (
                    DeltaTime::from_millis(if i % 2 == 0 { 12. } else { 20. }).unwrap(),
                    1 << (i % 4),
                )
            })
            .collect(),
    )
    .unwrap();
    let mut player = idle_player();
    player.movie = Some(movie.clone());
    let mut g = Gui::empty(Options::default());
    let worker = replay::Worker::spawn_fixture(move || {
        let mut player = idle_player();
        let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 1).unwrap();
        player.set_fixture_simulation(
            Simulation::with_physics_driver(
                player.pack.clone(),
                SimulationConfig {
                    entry_resource: "test".into(),
                    ..Default::default()
                },
                hooks,
                Box::new(SlowStep {
                    steps: 0,
                    entered,
                    release: Mutex::new(resume),
                }),
            )
            .unwrap(),
        );
        player.movie = Some(movie);
        player
    })
    .unwrap();
    g.replay = Some(worker);
    g.player = Some(player);
    g.game_camera = false;
    g.follow = false;
    g.replay_speed(16.).unwrap();
    g.playback(PlaybackAction::Start).unwrap();

    let mut app = App::new();
    app.insert_non_send(g)
        .insert_non_send(AppFrontend::<Recording>(Box::new(TestStudio)))
        .init_resource::<Time>()
        .init_resource::<WinitSettings>()
        .init_resource::<ButtonInput<KeyCode>>()
        .init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<AccumulatedMouseMotion>()
        .init_resource::<AccumulatedMouseScroll>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<fixed::FixedMaterial>>()
        .init_resource::<bevy_egui::EguiUserTextures>()
        .add_systems(
            Update,
            (
                tick::<Recording>,
                render_scene::<Recording>,
                camera::<Recording>,
                ui::draw::<Recording>,
            )
                .chain(),
        )
        .add_systems(Last, update_pacing::<Recording>);
    let mut window = Window {
        focused: true,
        ..Default::default()
    };
    window.set_cursor_position(Some(Vec2::new(100., 100.)));
    app.world_mut().spawn((window, PrimaryWindow));
    let camera = app
        .world_mut()
        .spawn((ViewCamera, Transform::default(), Projection::default()))
        .id();
    let context = app.world_mut().spawn(bevy_egui::PrimaryEguiContext).id();
    let ctx = app
        .world_mut()
        .get_mut::<bevy_egui::EguiContext>(context)
        .unwrap()
        .get_mut()
        .clone();
    let draw = |app: &mut App| {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640., 480.),
                )),
                ..Default::default()
            },
            |_| app.update(),
        );
        output.textures_delta.clear();
        output.shapes.len()
    };
    blocked.recv_timeout(Duration::from_secs(3)).unwrap();
    draw(&mut app);
    let frozen_at = app
        .world()
        .non_send::<Gui>()
        .player
        .as_ref()
        .unwrap()
        .cursor;
    assert!((1..40).contains(&frozen_at));
    let old_camera = *app.world().get::<Transform>(camera).unwrap();
    let begin = Instant::now();
    let mut slowest_ui_frame = Duration::ZERO;
    for frame in 1..=12 {
        let deadline = begin + Duration::from_secs_f64(frame as f64 / 120.);
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        app.world_mut()
            .resource_mut::<AccumulatedMouseScroll>()
            .delta = Vec2::Y;
        let draw_begin = Instant::now();
        assert!(draw(&mut app) > 0);
        slowest_ui_frame = slowest_ui_frame.max(draw_begin.elapsed());
        assert_eq!(
            app.world().resource::<WinitSettings>().focused_mode,
            UpdateMode::Continuous
        );
        assert_eq!(
            app.world()
                .non_send::<Gui>()
                .player
                .as_ref()
                .unwrap()
                .cursor,
            frozen_at
        );
    }
    assert_ne!(*app.world().get::<Transform>(camera).unwrap(), old_camera);
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .press(KeyCode::F6);
    draw(&mut app);
    assert!(
        app.world()
            .non_send::<Gui>()
            .player
            .as_ref()
            .unwrap()
            .transport_pending
    );
    assert!(
        begin.elapsed() < Duration::from_secs(1),
        "GUI waited for the solver"
    );
    eprintln!(
        "12 GUI updates while the solver was blocked for {:.1} ms, slowest update {:.2} ms",
        begin.elapsed().as_secs_f64() * 1000.,
        slowest_ui_frame.as_secs_f64() * 1000.
    );

    release.send(()).unwrap();
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .reset_all();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        draw(&mut app);
        let g = app.world().non_send::<Gui>();
        let p = g.player.as_ref().unwrap();
        assert!(p.error.is_none(), "{:?}", p.error);
        if !p.transport_pending {
            assert!(p.cursor >= 40);
            assert!(!p.playing);
            assert!(p.fixture_simulation().is_none());
            let observed = p.observation().unwrap();
            let expected = p.movie.as_ref().unwrap().input_at(p.cursor - 1).unwrap();
            assert_eq!(observed.delta, expected.delta);
            assert_eq!(observed.input.as_ref(), Some(&expected.state));
            return;
        }
        std::thread::yield_now();
    }
    panic!("worker never applied the queued pause");
}

fn pacing_app() -> App {
    let mut g = Gui::empty(Options::default());
    g.player = Some(idle_player());
    let mut app = App::new();
    app.insert_non_send(g)
        .init_resource::<WinitSettings>()
        .add_systems(Last, update_pacing::<Recording>);
    app
}

#[test]
fn panel_edge_resize_or_ui_pointer_capture_keeps_game_camera() {
    let mut g = Gui::empty(Options::default());
    g.viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640., 480.));
    g.pointer_captured = true;
    let mut app = App::new();
    app.insert_non_send(g)
        .init_resource::<Assets<Image>>()
        .init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<AccumulatedMouseMotion>()
        .init_resource::<AccumulatedMouseScroll>()
        .add_systems(Update, camera::<Recording>);
    let mut window = Window::default();
    window.set_cursor_position(Some(Vec2::new(2., 100.)));
    let window = app.world_mut().spawn((window, PrimaryWindow)).id();
    app.world_mut().spawn((
        ViewCamera,
        Transform::from_xyz(60., 80., 110.).looking_at(Vec3::ZERO, Vec3::Y),
        Projection::default(),
    ));
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Left);
    app.update();
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .clear();
    app.world_mut()
        .resource_mut::<AccumulatedMouseMotion>()
        .delta = Vec2::new(24., 0.);
    app.world_mut()
        .get_mut::<Window>(window)
        .unwrap()
        .set_cursor_position(Some(Vec2::new(26., 100.)));
    app.update();
    let g = app.world().non_send::<Gui>();
    assert!(
        g.game_camera,
        "resizing a panel must not detach game camera"
    );
    assert!(g.follow);
}

#[test]
fn left_drag_orbits_and_right_drag_pans_only_when_the_gesture_starts_in_the_viewport() {
    let mut g = Gui::empty(Options::default());
    g.viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640., 480.));
    let mut app = App::new();
    app.insert_non_send(g)
        .init_resource::<Assets<Image>>()
        .init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<AccumulatedMouseMotion>()
        .init_resource::<AccumulatedMouseScroll>()
        .add_systems(Update, camera::<Recording>);
    let mut window = Window::default();
    window.set_cursor_position(Some(Vec2::new(200., 100.)));
    let window = app.world_mut().spawn((window, PrimaryWindow)).id();
    app.world_mut().spawn((
        ViewCamera,
        Transform::from_xyz(60., 80., 110.).looking_at(Vec3::ZERO, Vec3::Y),
        Projection::default(),
    ));
    // Left click without dragging keeps the game camera.
    app.world_mut()
        .resource_mut::<AccumulatedMouseMotion>()
        .delta = Vec2::new(20., 0.);
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Left);
    app.update();
    assert!(
        app.world().non_send::<Gui>().game_camera,
        "a plain click keeps the game camera"
    );
    // Left drag inside viewport orbits the view angle without panning the camera center.
    let initial_yaw = app.world().non_send::<Gui>().yaw;
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .clear();
    app.world_mut()
        .resource_mut::<AccumulatedMouseMotion>()
        .delta = Vec2::new(12., -4.);
    app.world_mut()
        .get_mut::<Window>(window)
        .unwrap()
        .set_cursor_position(Some(Vec2::new(212., 96.)));
    app.update();
    let g = app.world().non_send::<Gui>();
    assert!(!g.game_camera && g.follow);
    assert_eq!(g.center, Vec3::ZERO);
    assert_ne!(g.yaw, initial_yaw);

    // Right drag inside viewport pans the camera position and detaches follow mode.
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .reset_all();
    app.update();
    app.world_mut()
        .get_mut::<Window>(window)
        .unwrap()
        .set_cursor_position(Some(Vec2::new(200., 100.)));
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Right);
    app.update();
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .clear();
    app.world_mut()
        .resource_mut::<AccumulatedMouseMotion>()
        .delta = Vec2::new(12., -4.);
    app.world_mut()
        .get_mut::<Window>(window)
        .unwrap()
        .set_cursor_position(Some(Vec2::new(212., 96.)));
    app.update();
    let g = app.world().non_send::<Gui>();
    assert!(!g.game_camera && !g.follow);
    assert_ne!(g.center, Vec3::ZERO);

    // A right drag starting outside the viewport (on a panel) must not pan when entering the scene.
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .reset_all();
    app.update();
    app.world_mut().non_send_mut::<Gui>().center = Vec3::ZERO;
    app.world_mut()
        .get_mut::<Window>(window)
        .unwrap()
        .set_cursor_position(Some(Vec2::new(700., 100.)));
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .press(MouseButton::Right);
    app.update();
    app.world_mut()
        .resource_mut::<ButtonInput<MouseButton>>()
        .clear();
    app.world_mut()
        .get_mut::<Window>(window)
        .unwrap()
        .set_cursor_position(Some(Vec2::new(200., 100.)));
    app.update();
    assert_eq!(
        app.world().non_send::<Gui>().center,
        Vec3::ZERO,
        "a panel drag entering the scene must not pan"
    );
}

fn assert_idle(app: &mut App) {
    app.update();
    for focused in [true, false] {
        let UpdateMode::Reactive {
            wait,
            react_to_device_events,
            react_to_window_events,
            react_to_user_events,
        } = app.world().resource::<WinitSettings>().update_mode(focused)
        else {
            panic!("idle GUI must wait for events");
        };
        assert!(wait >= Duration::from_secs(5));
        assert!(!react_to_device_events);
        assert!(react_to_window_events && react_to_user_events);
    }
}

fn assert_active(app: &mut App) {
    app.update();
    for focused in [true, false] {
        assert_eq!(
            app.world().resource::<WinitSettings>().update_mode(focused),
            UpdateMode::Continuous
        );
    }
}

#[test]
fn idle_and_paused_playback_sleep_but_transport_work_keeps_ticking() {
    let mut app = pacing_app();
    assert_idle(&mut app);
    app.world_mut()
        .non_send_mut::<Gui>()
        .player
        .as_mut()
        .unwrap()
        .restart(false)
        .unwrap();
    assert_active(&mut app); // startup without autoplay
    {
        let mut g = app.world_mut().non_send_mut::<Gui>();
        let p = g.player.as_mut().unwrap();
        p.starting = false;
        p.fixture.mode = Mode::Game;
        p.playing = true;
    }
    assert_active(&mut app);
    app.world_mut()
        .non_send_mut::<Gui>()
        .playback(PlaybackAction::Pause)
        .unwrap();
    assert_idle(&mut app);
    app.world_mut()
        .non_send_mut::<Gui>()
        .playback(PlaybackAction::Step)
        .unwrap();
    assert_active(&mut app); // paused single step
    {
        let mut g = app.world_mut().non_send_mut::<Gui>();
        let p = g.player.as_mut().unwrap();
        p.update(16., &Default::default(), Duration::from_secs(1));
        assert_eq!(p.cursor, 1);
    }
    assert_idle(&mut app);
    app.world_mut()
        .non_send_mut::<Gui>()
        .player
        .as_mut()
        .unwrap()
        .seek_target = Some(2);
    assert_active(&mut app);
    app.world_mut()
        .non_send_mut::<Gui>()
        .playback(PlaybackAction::Level(1))
        .unwrap();
    assert_idle(&mut app);
}

#[test]
fn loading_polls_its_channel_and_screenshots_stay_awake_through_readback() {
    let mut app = pacing_app();
    let (_tx, rx) = mpsc::channel();
    app.world_mut().non_send_mut::<Gui>().loader = Some(rx);
    app.update();
    assert!(matches!(
        app.world().resource::<WinitSettings>().focused_mode,
        UpdateMode::Reactive { wait, .. } if wait <= Duration::from_millis(50)
    ));
    {
        let mut g = app.world_mut().non_send_mut::<Gui>();
        g.loader = None;
        g.options.screenshot = Some("unused.png".into());
    }
    assert_active(&mut app);
    app.world_mut().non_send_mut::<Gui>().screenshot_done = true;
    let request = app.world_mut().spawn(Screenshot::primary_window()).id();
    assert_active(&mut app);
    app.world_mut().despawn(request);
    assert_idle(&mut app);
}

#[test]
fn window_switches_presentation_mode_when_screen_sync_changes() {
    let mut app = App::new();
    app.insert_non_send(super::Gui::<NoReplay>::empty(Options::default()))
        .add_systems(Update, update_window::<NoReplay>);
    let window = app
        .world_mut()
        .spawn((Window::default(), PrimaryWindow))
        .id();
    let present_mode = |app: &App| app.world().get::<Window>(window).unwrap().present_mode;
    let frame_latency = |app: &App| {
        app.world()
            .get::<Window>(window)
            .unwrap()
            .desired_maximum_frame_latency
    };
    for (sync, expected_mode, expected_latency) in [
        (false, PresentMode::Mailbox, NonZero::new(2)),
        (true, PresentMode::Fifo, NonZero::new(2)),
    ] {
        app.world_mut()
            .non_send_mut::<super::Gui<NoReplay>>()
            .sync_to_screen = sync;
        app.update();
        assert_eq!(present_mode(&app), expected_mode);
        assert_eq!(frame_latency(&app), expected_latency);
    }
}

#[test]
fn metal_drawable_tracker_reapplies_after_surface_reconfigure() {
    let mut tracker = MetalDrawableTracker::new(PresentMode::Fifo, 1440, 900, 3);
    // Steady state does nothing.
    assert_eq!(tracker.step(PresentMode::Fifo, 1440, 900, 3), None);
    // Disabling VSync triggers Bevy's configure_surface on this frame, so we
    // defer re-applying drawable count until the next extract when render is idle.
    assert_eq!(tracker.step(PresentMode::Mailbox, 1440, 900, 2), None);
    assert_eq!(tracker.step(PresentMode::Mailbox, 1440, 900, 2), Some(2));
    assert_eq!(tracker.step(PresentMode::Mailbox, 1440, 900, 2), None);
    // Resizing while VSync is off also triggers configure_surface, so re-apply 2.
    assert_eq!(tracker.step(PresentMode::Mailbox, 1600, 1000, 2), None);
    assert_eq!(tracker.step(PresentMode::Mailbox, 1600, 1000, 2), Some(2));
    assert_eq!(tracker.step(PresentMode::Mailbox, 1600, 1000, 2), None);
    // Re-enabling VSync restores triple buffering on the next extract.
    assert_eq!(tracker.step(PresentMode::Fifo, 1600, 1000, 3), None);
    assert_eq!(tracker.step(PresentMode::Fifo, 1600, 1000, 3), Some(3));
    assert_eq!(tracker.step(PresentMode::Fifo, 1600, 1000, 3), None);
}

#[test]
fn resuming_after_idle_does_not_consume_the_paused_wall_time() {
    let mut app = pacing_app();
    app.init_resource::<Time>()
        .init_resource::<ButtonInput<KeyCode>>()
        .init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<AccumulatedMouseMotion>()
        .init_resource::<AccumulatedMouseScroll>()
        .add_systems(Update, tick::<Recording>);
    app.world_mut().spawn((Window::default(), PrimaryWindow));
    {
        let mut g = app.world_mut().non_send_mut::<Gui>();
        let p = g.player.as_mut().unwrap();
        p.restart(false).unwrap();
        p.starting = false;
        p.fixture.mode = Mode::Game;
    }
    assert_idle(&mut app);
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs(5));
    app.world_mut()
        .non_send_mut::<Gui>()
        .playback(PlaybackAction::Start)
        .unwrap();
    app.update();
    assert_eq!(
        app.world()
            .non_send::<Gui>()
            .player
            .as_ref()
            .unwrap()
            .cursor,
        0
    );
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_millis(17));
    app.update();
    assert_eq!(
        app.world()
            .non_send::<Gui>()
            .player
            .as_ref()
            .unwrap()
            .cursor,
        2
    );
}

#[test]
fn animated_lighting_updates_one_shared_buffer_without_material_uploads() {
    use bevy::{asset::AssetApp, render::storage::ShaderBuffer};
    let mut g = Gui::empty(Options::default());
    let mut player = idle_player();
    player.pack = ResourcePack::empty_native(["base"]);
    g.player = Some(player);
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<fixed::FixedMaterial>()
        .init_asset::<ShaderBuffer>()
        .insert_non_send(g)
        .add_systems(Update, lighting::sync::<Recording>);
    let materials = (0..429)
        .map(|_| {
            app.world_mut()
                .resource_mut::<Assets<fixed::FixedMaterial>>()
                .add(fixed::FixedMaterial::default())
        })
        .collect::<Vec<_>>();
    app.update();
    app.world_mut()
        .resource_mut::<Messages<AssetEvent<ShaderBuffer>>>()
        .drain()
        .for_each(drop);
    app.world_mut()
        .resource_mut::<Messages<AssetEvent<fixed::FixedMaterial>>>()
        .drain()
        .for_each(drop);
    for step in 1..=32 {
        let color = 0xff000000 | (step << 16);
        app.world_mut()
            .non_send_mut::<Gui>()
            .player
            .as_mut()
            .unwrap()
            .pack
            .prepare("base", "animate ambient light", |source| {
                let mut settings = [0; 9];
                settings[1] = color;
                source.lifecycle.settings = Some(settings);
                Ok(())
            })
            .unwrap();
        for expected_uploads in [1, 0] {
            app.update();
            let uploads = app
                .world_mut()
                .resource_mut::<Messages<AssetEvent<fixed::FixedMaterial>>>()
                .drain()
                .filter(|e| matches!(e, AssetEvent::Modified { .. }))
                .count();
            assert_eq!(
                uploads, 0,
                "light animation must not rebuild material bindings"
            );
            let uploads = app
                .world_mut()
                .resource_mut::<Messages<AssetEvent<ShaderBuffer>>>()
                .drain()
                .filter(|e| matches!(e, AssetEvent::Modified { .. }))
                .count();
            assert_eq!(uploads, expected_uploads);
            let buffers = app.world().resource::<Assets<ShaderBuffer>>();
            assert_eq!(buffers.len(), 1);
            let expected = ShaderBuffer::from(fixed::Lighting {
                ambient: Vec4::from_array(ballance_host::assets::appearance::rgba(color)),
                ..default()
            });
            assert_eq!(
                buffers.get(fixed::LIGHTING_BUFFER.id()).unwrap().data,
                expected.data
            );
            let assets = app.world().resource::<Assets<fixed::FixedMaterial>>();
            assert_eq!(assets.len(), materials.len());
            assert!(
                materials
                    .iter()
                    .all(|m| assets.get(m).unwrap().lighting == fixed::LIGHTING_BUFFER)
            );
        }
    }
}

#[test]
fn idle_egui_integration_stops_requesting_redraws() {
    use bevy::asset::AssetApp;
    let mut g = Gui::empty(Options::default());
    g.player = Some(idle_player());
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        bevy::input::InputPlugin,
        AssetPlugin::default(),
        WindowPlugin::default(),
    ))
    .init_asset::<Image>()
    .init_asset::<bevy::shader::Shader>()
    .add_plugins(EguiPlugin::default())
    .insert_non_send(g)
    .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(
        Duration::from_secs_f64(1. / 60.),
    ));
    ui::install::<Recording>(&mut app);
    app.world_mut()
        .resource_mut::<bevy_egui::EguiGlobalSettings>()
        .auto_create_primary_context = false;
    let entity = app
        .world_mut()
        .spawn((Camera2d, bevy_egui::PrimaryEguiContext))
        .id();
    app.finish();
    app.cleanup();
    for frame in 0..30 {
        app.update();
        let ctx = app
            .world_mut()
            .get_mut::<bevy_egui::EguiContext>(entity)
            .unwrap()
            .get_mut()
            .clone();
        if frame >= 25 {
            assert!(
                !ctx.has_requested_repaint(),
                "idle frame {frame}: {:?}",
                ctx.repaint_causes()
            );
            assert_eq!(
                app.world_mut()
                    .resource_mut::<Messages<bevy::window::RequestRedraw>>()
                    .drain()
                    .count(),
                0,
                "idle GUI must not keep waking the window loop"
            );
        }
    }
}

#[test]
fn idle_ui_stops_requesting_repaints_without_input() {
    let mut g = Gui::empty(Options::default());
    g.player = Some(idle_player());
    g.target_id = Some(egui::TextureId::User(1));
    let mut app = App::new();
    app.insert_non_send(g)
        .init_resource::<bevy_egui::EguiUserTextures>()
        .add_systems(Update, ui::draw::<Recording>);
    let entity = app.world_mut().spawn(bevy_egui::PrimaryEguiContext).id();
    let ctx = app
        .world_mut()
        .get_mut::<bevy_egui::EguiContext>(entity)
        .unwrap()
        .get_mut()
        .clone();
    for frame in 0..30 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440., 900.),
            )),
            time: Some(frame as f64 / 60.),
            ..default()
        };
        ctx.run_ui(input, |_| app.update()).textures_delta.clear();
        if frame >= 25 {
            assert!(
                !ctx.has_requested_repaint(),
                "idle frame {frame}: {:?}",
                ctx.repaint_causes()
            );
        }
    }
}

#[test]
fn authored_camera_does_not_require_an_observation_or_a_ball() {
    let pack = ResourcePack::empty_native(["test", "Level_01"]);
    let mut player = Player::new(
        pack,
        SimulationConfig {
            entry_resource: "test".into(),
            ..Default::default()
        },
    );
    player.restart(false).unwrap();
    assert!(player.observation().is_none());
    {
        let shared = player.presentation_scene().unwrap();
        let mut scene = shared.borrow_mut();
        let camera = scene.create(34, b"camera".to_vec(), "test", true).unwrap();
        scene.environment.insert(
            "active_camera".into(),
            ballance_host::assets::parameter::Value::object([0, 0], Some(camera)),
        );
    }
    let mut gui = Gui::empty(Options::default());
    gui.player = Some(player);
    gui.live_view = true;
    assert!(
        authored_view(&gui).is_some(),
        "camera must remain available without ball observations"
    );
}

#[test]
fn target_camera_follows_a_quarter_turn_instead_of_retaining_saved_orientation() {
    let saved = Transform::from_xyz(0., 10., 10.).looking_at(Vec3::ZERO, Vec3::Y);
    let turned = target_view(
        Transform {
            translation: Vec3::new(10., 10., 0.),
            ..saved
        },
        Vec3::ZERO,
    );
    assert!(turned.forward().dot((-turned.translation).normalize()) > 0.99999);
    let horizontal = |t: Transform| Vec2::new(t.forward().x, t.forward().z).normalize();
    assert!(horizontal(saved).dot(horizontal(turned)).abs() < 0.00001);
    assert_eq!(turned.translation, Vec3::new(10., 10., 0.));
}
#[test]
fn target_camera_stays_upright_through_a_full_turn_with_a_stale_saved_basis() {
    let saved = Transform::from_xyz(0., 35., 22.).looking_at(Vec3::ZERO, Vec3::Y);
    for degrees in 0..=360 {
        let angle = (degrees as f32).to_radians();
        let view = target_view(
            Transform {
                translation: Vec3::new(angle.sin() * 22., 35., angle.cos() * 22.),
                ..saved
            },
            Vec3::ZERO,
        );
        assert!(view.up().y > 0., "camera inverted at {degrees} degrees");
        assert!(
            view.right().y.abs() < 0.00001,
            "camera rolled at {degrees} degrees"
        );
        assert!(view.forward().dot((-view.translation).normalize()) > 0.99999);
    }
}
#[test]
fn recorded_game_camera_rotates_four_quarters_without_inverting() {
    use ballance_core::runtime::GameplayRuntime;
    for runtime in [GameplayRuntime::Virtools, GameplayRuntime::Rules] {
        check_recorded_game_camera(runtime);
    }
}

fn check_recorded_game_camera(runtime: ballance_core::runtime::GameplayRuntime) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (pack, config) =
        ballance_core::resources::load_for_runtime(&root, b"..", 1, runtime).unwrap();
    let mut p = Player::new(pack, config).with_gameplay_runtime(runtime);
    p.movie = Some(
        Recording::decode(
            &std::fs::read(root.join("../fixtures/tas/HS01_37c3b04d633b.tas")).unwrap(),
        )
        .unwrap(),
    );
    p.seek(900).unwrap();
    while p.starting || p.seek_target.is_some() {
        p.update(16., &Default::default(), Duration::from_secs(1));
        assert!(p.error.is_none(), "{:?}", p.error);
    }
    p.fixture.mode = Mode::Game;
    p.playing = true;
    let mut g = Gui::empty(Options::default());
    g.player = Some(p);
    g.live_view = true;
    let horizontal = |view: Transform| Vec2::new(view.forward().x, view.forward().z).normalize();
    let start = authored_view(&g).unwrap().0;
    let ball = g
        .player
        .as_ref()
        .unwrap()
        .observation()
        .unwrap()
        .ball
        .as_ref()
        .unwrap();
    assert!(
        start
            .forward()
            .dot((scene::position(ball.position) - start.translation).normalize())
            > 0.995,
        "{runtime:?} camera must keep the ball in view after the recorded turn",
    );
    let initial = horizontal(start);
    for quarter in 1..=4 {
        for frame in 0..120 {
            let mut input = InputState::default();
            input.keyboard.set(0x2a, true, false);
            input.keyboard.set(0xcd, frame < 8, frame == 8);
            let p = g.player.as_mut().unwrap();
            p.update(1000. / 120., &input, Duration::from_secs(1));
            assert!(p.error.is_none(), "{:?}", p.error);
            let view = authored_view(&g).unwrap().0;
            assert!(view.up().y > 0., "quarter {quarter}, frame {frame}");
            assert!(view.right().y.abs() < 0.00001);
        }
        let alignment = initial.dot(horizontal(authored_view(&g).unwrap().0));
        match quarter {
            1 | 3 => assert!(alignment.abs() < 0.02, "quarter {quarter}: {alignment}"),
            2 => assert!(alignment < -0.99, "half turn: {alignment}"),
            4 => assert!(alignment > 0.99, "full turn: {alignment}"),
            _ => unreachable!(),
        }
    }
    let before = authored_view(&g).unwrap().0;
    g.game_camera = false;
    assert!(authored_view(&g).is_none());
    g.game_camera = true;
    assert_eq!(authored_view(&g).unwrap().0, before);
}

#[test]
fn render_index_tracks_created_and_deleted_scene_objects() {
    let mut scene = ballance_host::scene::SceneContext::default();
    let mut index = SceneObjects::default();
    index.refresh(&scene, 0, 1);
    let sprite = scene.create(37, b"sprite".to_vec(), "test", true).unwrap();
    index.refresh(&scene, 0, 1);
    assert_eq!(index.sprites, [sprite]);
    let stamp = index.stamp;
    scene
        .set_matrix(sprite, ballance_host::scene::identity(), false)
        .unwrap();
    scene.object_mut(sprite).unwrap().hidden = true;
    index.refresh(&scene, 0, 1);
    assert_eq!(index.stamp, stamp);
    scene.delete(&std::collections::BTreeSet::from([sprite]));
    index.refresh(&scene, 0, 1);
    assert!(index.sprites.is_empty() && index.entities.is_empty());
}

#[test]
fn live_scene_submits_ball_reward_sprites_and_particle_modes() {
    use ballance_core::runtime::GameplayRuntime;
    for runtime in [GameplayRuntime::Virtools, GameplayRuntime::Rules] {
        check_live_scene_submits_ball_reward_sprites(runtime);
    }
}

fn check_live_scene_submits_ball_reward_sprites(runtime: ballance_core::runtime::GameplayRuntime) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (pack, config) =
        ballance_core::resources::load_for_runtime(&root, b"..", 1, runtime).unwrap();
    let mut player = Player::new(pack, config)
        .with_gameplay_runtime(runtime)
        .with_replay_skip_opening()
        .unwrap();
    player.movie = Some(
        Recording::decode(
            &std::fs::read(root.join("../fixtures/tas/HS01_37c3b04d633b.tas")).unwrap(),
        )
        .unwrap(),
    );
    player.seek(900).unwrap();
    for _ in 0..1000 {
        player.update(1000. / 60., &Default::default(), Duration::from_millis(100));
        assert!(player.error.is_none(), "{:?}", player.error);
        if !player.starting && player.seek_target.is_none() {
            break;
        }
    }
    assert_eq!(player.cursor, 900);
    let ball = player.observation().unwrap().ball.as_ref().unwrap();
    let position = scene::position(ball.position);
    let shared = player.presentation_scene().unwrap();
    {
        let scene = shared.borrow();
        let id = player
            .observation()
            .unwrap()
            .world
            .as_ref()
            .unwrap()
            .level
            .as_ref()
            .unwrap()
            .ball_entity
            .unwrap();
        let object = scene.object(id).unwrap();
        assert!(scene.object(object.parent.unwrap()).unwrap().hidden);
        assert!(!object.hidden);
        assert!(object.current_mesh.is_some());
    }
    let mut g = Gui::empty(Options {
        assets: root.clone(),
        ..Default::default()
    });
    g.player = Some(player);
    g.view = SceneView::new(&root).unwrap();
    let mut app = App::new();
    app.insert_non_send(g)
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<fixed::FixedMaterial>>()
        .init_resource::<Assets<bevy::render::storage::ShaderBuffer>>()
        .init_resource::<Assets<Image>>()
        .add_systems(
            Update,
            (
                render_scene::<Recording>,
                sprites::render::<Recording>,
                background::sync::<Recording>,
                particles::render::<Recording>,
            )
                .chain(),
        );
    app.world_mut().spawn((ViewCamera, Transform::IDENTITY));
    app.update();
    let expected = authored_view(app.world().non_send::<Gui>()).unwrap().0;
    assert!(
        expected
            .forward()
            .dot((position - expected.translation).normalize())
            > 0.995,
        "the real TAS camera must keep the ball in view after its recorded camera turn"
    );
    let mut g = app.world_mut().non_send_mut::<Gui>();

    g.playback(PlaybackAction::Home).unwrap();
    assert!(!g.follow && !g.game_camera);
    assert!(authored_view(&g).is_none());
    let world = app.world_mut();
    let mut sky = world.query_filtered::<(&Mesh3d, &fixed::FixedMaterial3d), With<bevy::camera::visibility::RenderLayers>>();
    let faces: Vec<_> = sky.iter(world).collect();
    assert_eq!(
        faces.len(),
        5,
        "the live sky must render all four sides and its bottom"
    );
    assert_eq!(
        faces
            .iter()
            .filter(|(mesh, _)| world
                .resource::<Assets<Mesh>>()
                .get(&mesh.0)
                .unwrap()
                .indices()
                .unwrap()
                .len()
                == 12)
            .count(),
        1,
        "the bottom fan must contain four triangles"
    );
    let mut crates = world.query_filtered::<
        Has<scene::StaticGameMesh>,
        (With<scene::GameMesh>, With<scene::PushBoxMesh>),
    >();
    assert_eq!(
        crates.iter(world).collect::<Vec<_>>(),
        [false; 3],
        "all three level 1 crates need individual transforms before the first push"
    );
    let mut query = world.query_filtered::<
        (&Transform, &Visibility, &Mesh3d),
        (With<scene::GameMesh>, With<scene::PlayerBallMesh>),
    >();
    let models = query
        .iter(world)
        .filter(|(t, v, _)| t.translation.distance(position) < 0.001 && **v == Visibility::Visible)
        .collect::<Vec<_>>();
    assert!(
        !models.is_empty(),
        "the player mesh must be identified at the simulated position for probe exclusion"
    );
    let meshes = world.resource::<Assets<Mesh>>();
    assert!(
        models
            .iter()
            .any(|(_, _, m)| meshes.get(&m.0).unwrap().count_vertices() > 100)
    );
    let materials = world.resource::<Assets<fixed::FixedMaterial>>();
    assert!(
        materials
            .iter()
            .any(|(_, m)| m.blend == Some([2, 2]) && !m.depth_write),
        "the authored cloud layer must use One/One blending without depth writes"
    );
    let mut sprites = world.query_filtered::<&fixed::FixedMaterial3d, With<sprites::GameSprite>>();
    assert!(
        sprites.iter(world).count() >= 21,
        "the three point rewards need their seven sprites each"
    );
    assert!(
        sprites
            .iter(world)
            .filter(|m| world
                .resource::<Assets<fixed::FixedMaterial>>()
                .get(&m.0)
                .unwrap()
                .surface
                .alpha_test
                .x
                == 5)
            .count()
            >= 21,
        "the reward texture's black color key must be cut out even on an opaque material"
    );
    // Live material changes must reach both mesh and sprite consumers,
    // while the resource's saved material remains untouched.
    let color = [0.2, 0.4, 0.6, 0.3];
    let mut changed = Vec::new();
    {
        let mut scene = shared.borrow_mut();
        for object in scene.objects().filter(|o| {
            o.class == 30 && (o.name == b"P_Extra_Point_SilverBall" || o.name == b"ShadowPolyBig")
        }) {
            changed.push(object.id);
        }
        assert!(!changed.is_empty());
        for id in changed {
            scene.object_mut(id).unwrap().properties.insert(
                "diffuse".into(),
                ballance_host::assets::parameter::Value::floats(
                    ballance_host::assets::parameter::COLOR,
                    color,
                ),
            );
        }
    }
    app.world_mut().clear_trackers();
    app.update();
    let world = app.world_mut();
    let mut unchanged_meshes =
        world.query_filtered::<Entity, (With<scene::GameMesh>, Changed<Transform>)>();
    assert_eq!(
        unchanged_meshes.iter(world).count(),
        0,
        "material edits must not rewrite every stationary mesh transform"
    );
    let mut changed_sprites =
        world.query_filtered::<&fixed::FixedMaterial3d, With<sprites::GameSprite>>();
    assert!(changed_sprites.iter(world).any(|m| {
        world
            .resource::<Assets<fixed::FixedMaterial>>()
            .get(&m.0)
            .unwrap()
            .surface
            .diffuse
            == Vec4::from_array(color)
    }));
    let mut changed_meshes =
        world.query_filtered::<&fixed::FixedMaterial3d, With<scene::GameMesh>>();
    assert!(changed_meshes.iter(world).any(|m| {
        world
            .resource::<Assets<fixed::FixedMaterial>>()
            .get(&m.0)
            .unwrap()
            .surface
            .diffuse
            == Vec4::from_array(color)
    }));
}

#[test]
fn native_runtime_displays_score_hud_matching_virtools() {
    use ballance_core::runtime::GameplayRuntime;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let sample_score = |runtime: GameplayRuntime, target_frame: usize| {
        let (pack, config) =
            ballance_core::resources::load_for_runtime(&root, b"..", 1, runtime).unwrap();
        let mut p = Player::new(pack, config)
            .with_gameplay_runtime(runtime)
            .with_replay_skip_opening()
            .unwrap();
        p.movie = Some(
            Recording::decode(
                &std::fs::read(root.join("../fixtures/tas/HS01_37c3b04d633b.tas")).unwrap(),
            )
            .unwrap(),
        );
        p.seek(target_frame).unwrap();
        while p.starting || p.seek_target.is_some() {
            p.update(16., &Default::default(), Duration::from_secs(1));
            assert!(p.error.is_none(), "{:?}", p.error);
        }
        let sim = p.fixture.simulation.as_ref().unwrap();
        let shared = sim.runtime_state().scene();
        let scene = shared.borrow();
        let params = sim.runtime_state().parameters();
        let binding = scene
            .render_bindings
            .values()
            .find(|b| {
                scene
                    .object(b.target)
                    .is_ok_and(|o| o.name == b"Interface_Points_digits")
            })
            .expect("missing Interface_Points_digits render binding");
        assert!(scene.visible_2d(binding.target).unwrap());
        let text = params
            .read(binding.inputs[1])
            .expect("score HUD text parameter must evaluate")
            .string()
            .unwrap()
            .to_vec();
        let mut view = SceneView::new(&root).unwrap();
        let mut images = Assets::<Image>::default();
        let overlays = crate::render::overlay::collect(
            &scene,
            &crate::player::capture_presentation_parameters(&scene, params),
            &mut view,
            &mut images,
        );
        (text, overlays.len())
    };
    for frame in [900, 1500] {
        let virtools = sample_score(GameplayRuntime::Virtools, frame);
        let native = sample_score(GameplayRuntime::Rules, frame);
        assert!(
            !virtools.0.is_empty(),
            "score text should be non-empty at frame {frame}"
        );
        assert_eq!(
            native, virtools,
            "native score HUD must match Virtools at frame {frame}"
        );
    }
}

#[test]
fn fit_viewport_centers_guest_aspect_for_pillarbox_and_letterbox() {
    let pillar = fit_viewport(2880, 1800, [640., 480.]);
    assert_eq!(pillar.physical_position, UVec2::new(240, 0));
    assert_eq!(pillar.physical_size, UVec2::new(2400, 1800));

    let letter = fit_viewport(1200, 1200, [640., 480.]);
    assert_eq!(letter.physical_position, UVec2::new(0, 150));
    assert_eq!(letter.physical_size, UVec2::new(1200, 900));

    let exact = fit_viewport(1280, 960, [640., 480.]);
    assert_eq!(exact.physical_position, UVec2::ZERO);
    assert_eq!(exact.physical_size, UVec2::new(1280, 960));
}

#[test]
fn player_setup_renders_3d_directly_to_primary_window_with_egui_on_view_camera() {
    let mut g = Gui::empty(Options::default());
    g.fit_guest_viewport = true;
    let mut app = App::new();
    app.insert_non_send(g)
        .init_resource::<bevy_egui::EguiGlobalSettings>()
        .init_resource::<Assets<Image>>()
        .add_systems(Startup, setup::<Recording>);
    app.world_mut().spawn((
        Window {
            resolution: bevy::window::WindowResolution::new(2880, 1800),
            ..Default::default()
        },
        PrimaryWindow,
    ));
    app.update();

    assert!(
        app.world().non_send::<Gui>().target.is_none(),
        "direct swapchain mode must not allocate an offscreen viewport image"
    );
    assert_eq!(
        app.world_mut()
            .query::<&Camera2d>()
            .iter(app.world())
            .count(),
        0,
        "direct swapchain mode must not spawn a separate Camera2d pass"
    );
    assert_eq!(
        app.world_mut()
            .query::<&Camera3d>()
            .iter(app.world())
            .count(),
        1,
        "sky and world must share a single Camera3d view"
    );

    let mut view_q = app
        .world_mut()
        .query_filtered::<(&Camera, Has<bevy_egui::PrimaryEguiContext>), With<ViewCamera>>();
    let (view, has_egui) = view_q.single(app.world()).unwrap();
    assert!(has_egui);
    assert!(matches!(view.clear_color, ClearColorConfig::Custom(_)));
    assert!(matches!(
        view.output_mode,
        CameraOutputMode::Write {
            blend_state: Some(BlendState::REPLACE),
            clear_color: ClearColorConfig::Custom(_),
        }
    ));
    assert_eq!(
        view.viewport
            .as_ref()
            .map(|v| (v.physical_position, v.physical_size)),
        Some((UVec2::new(240, 0), UVec2::new(2400, 1800)))
    );
}

#[test]
fn incremental_live_presentation_sync_tracks_object_mutations_and_deletions() {
    use ballance_host::scene::SceneContext;

    let mut src = SceneContext::default();
    let entity = src.create(33, b"Ball".to_vec(), "Level_01", false).unwrap();
    let hud = src
        .create(27, b"HudLabel".to_vec(), "Level_01", false)
        .unwrap();
    let mut dst = src.live_presentation_scene();

    let mut moved = ballance_host::scene::identity();
    moved[3] = [12.5, 4.0, -8.0, 1.0];
    src.set_matrix_with_parent_frame(entity, moved, false, None)
        .unwrap();
    src.object_mut(hud).unwrap().hidden = true;

    src.sync_live_presentation_into(&mut dst);
    assert_eq!(dst.object(entity).unwrap().matrix, Some(moved));
    assert!(dst.object(hud).unwrap().hidden);
    assert_eq!(dst.visual_revision(), src.visual_revision());

    let mut doomed = std::collections::BTreeSet::new();
    doomed.insert(hud);
    src.delete(&doomed);
    src.sync_live_presentation_into(&mut dst);
    assert!(dst.object(hud).is_err());
    assert_eq!(dst.object(entity).unwrap().matrix, Some(moved));
}

#[test]
fn fit_aspect_viewport_supports_4x3_16x9_and_fill() {
    let v43 = fit_aspect_viewport(1920, 1080, [640., 480.], AspectRatio::Classic4x3);
    assert_eq!(v43.physical_size, UVec2::new(1440, 1080));
    assert_eq!(v43.physical_position, UVec2::new(240, 0));

    let v169 = fit_aspect_viewport(1440, 900, [640., 480.], AspectRatio::Wide16x9);
    assert_eq!(v169.physical_size, UVec2::new(1440, 810));
    assert_eq!(v169.physical_position, UVec2::new(0, 45));

    let vfill = fit_aspect_viewport(1440, 900, [640., 480.], AspectRatio::Fill);
    assert_eq!(vfill.physical_size, UVec2::new(1440, 900));
    assert_eq!(vfill.physical_position, UVec2::ZERO);

    assert_eq!(AspectRatio::Classic4x3.next(), AspectRatio::Wide16x9);
    assert_eq!(AspectRatio::Wide16x9.next(), AspectRatio::Fill);
    assert_eq!(AspectRatio::Fill.next(), AspectRatio::Classic4x3);
}

#[test]
fn file_drag_and_drop_updates_hover_state_and_invokes_frontend() {
    use std::sync::{Arc, Mutex};

    struct DropRecorder {
        dropped: Arc<Mutex<Vec<(Vec<PathBuf>, bool)>>>,
    }
    impl Frontend<Recording> for DropRecorder {
        fn files_dropped(
            &mut self,
            _desktop: &mut Gui,
            paths: Vec<PathBuf>,
            shift_held: bool,
        ) -> Result<()> {
            self.dropped.lock().unwrap().push((paths, shift_held));
            Ok(())
        }
    }

    let dropped = Arc::new(Mutex::new(Vec::new()));
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<ButtonInput<KeyCode>>()
        .init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<AccumulatedMouseMotion>()
        .init_resource::<AccumulatedMouseScroll>();
    let window = app
        .world_mut()
        .spawn((Window::default(), PrimaryWindow))
        .id();
    attach_frontend(
        &mut app,
        Gui::empty(Options::default()),
        DropRecorder {
            dropped: dropped.clone(),
        },
    );

    let file_a = PathBuf::from("/tmp/example_a.tas");
    let file_b = PathBuf::from("/tmp/example_b.tas");
    app.world_mut()
        .write_message(bevy::window::FileDragAndDrop::HoveredFile {
            window,
            path_buf: file_a.clone(),
        });
    app.update();
    assert_eq!(
        app.world().non_send::<Gui>().hovered_files(),
        std::slice::from_ref(&file_a)
    );

    app.world_mut()
        .write_message(bevy::window::FileDragAndDrop::HoveredFileCanceled { window });
    app.update();
    assert!(app.world().non_send::<Gui>().hovered_files().is_empty());

    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .press(KeyCode::ShiftLeft);
    app.world_mut()
        .write_message(bevy::window::FileDragAndDrop::DroppedFile {
            window,
            path_buf: file_a.clone(),
        });
    app.world_mut()
        .write_message(bevy::window::FileDragAndDrop::DroppedFile {
            window,
            path_buf: file_b.clone(),
        });
    app.update();

    assert!(app.world().non_send::<Gui>().hovered_files().is_empty());
    let recorded = dropped.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0], (vec![file_a, file_b], true));
}
