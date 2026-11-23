//! Native application shell. Bevy owns presentation, core owns the game state.
mod audio;
mod background;
#[cfg(test)]
mod benchmark;
mod devices;
mod frame_rates;
mod keyboard;
mod lighting;
mod particles;
pub mod replay;
mod sprites;
mod trace;
mod ui;
#[cfg(test)]
use crate::player::Mode;
use crate::{
    player::{NoReplay, Player, ReplaySource},
    render::{fixed, scene},
};
use ballance_core::{
    Error, Result, SimulationConfig, observation::GameEvent, resources::ResourcePack,
};
pub use bevy;
use bevy::{
    camera::RenderTarget,
    input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll},
    prelude::*,
    render::{
        RenderPlugin,
        renderer::RenderDevice,
        settings::{Backends, WgpuSettings},
        view::screenshot::{Screenshot, save_to_disk},
    },
    window::{CursorOptions, PresentMode, PrimaryWindow},
    winit::{UpdateMode, WinitSettings},
};
pub use bevy::{
    input::ButtonInput, math::Vec3, prelude::KeyCode, render::renderer::RenderAdapterInfo,
};
pub use bevy_egui::egui;
use bevy_egui::{EguiContexts, EguiPlugin, EguiPrimaryContextPass};
pub use devices::DeviceInput;
use scene::{SceneView, VisualObject};
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};
pub use ui::fit_overlay_label;
#[cfg(test)]
use {ballance_core::input::InputState, std::time::Instant};

#[derive(Clone)]
pub struct Options {
    pub assets: PathBuf,
    pub screenshot: Option<PathBuf>,
    pub renderer: Renderer,
    pub exit_after_screenshot: bool,
    /// Capture 90 seconds of frame timings after simulation starts.
    pub profile: Option<PathBuf>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renderer {
    Vulkan,
    Metal,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            assets: Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets"),
            screenshot: None,
            renderer: Renderer::Vulkan,
            exit_after_screenshot: false,
            profile: None,
        }
    }
}
/// Application policy for a desktop window.
pub trait Frontend<R: ReplaySource>: 'static {
    fn start(&mut self, _desktop: &mut Gui<R>) {}
    fn assets_loaded(&mut self, desktop: &mut Gui<R>, assets: LoadedAssets) -> Result<()> {
        desktop.install_assets(assets, 1);
        Ok(())
    }
    fn tick(&mut self, _desktop: &mut Gui<R>, _input: DeviceInput<'_>) -> Result<()> {
        Ok(())
    }
    fn draw(
        &mut self,
        _root: &mut egui::Ui,
        _desktop: &mut Gui<R>,
        _adapter: Option<&RenderAdapterInfo>,
    ) {
    }
    fn overlays(
        &mut self,
        _desktop: &mut Gui<R>,
        _images: &mut Assets<Image>,
    ) -> Vec<crate::render::overlay::Overlay> {
        Vec::new()
    }
    fn draw_viewport(&mut self, _root: &mut egui::Ui, _desktop: &mut Gui<R>) {}
    /// Receive ordered step events in addition to the coalesced scene.
    fn replay_events(&mut self, _cursor: usize, _events: &[GameEvent]) {}
    fn confirm_close(&mut self, _desktop: &mut Gui<R>) -> Result<bool> {
        Ok(true)
    }
}

struct AppFrontend<R: ReplaySource>(Box<dyn Frontend<R>>);

pub struct WindowOptions {
    pub title: &'static str,
    pub fit_guest_viewport: bool,
    pub confirm_close: bool,
}

pub fn run_app<R: ReplaySource>(
    options: Options,
    window: WindowOptions,
    frontend: impl Frontend<R>,
) {
    let mut app = create_app(options, window, frontend);
    app.run();
}

fn create_app<R: ReplaySource>(
    options: Options,
    window: WindowOptions,
    frontend: impl Frontend<R>,
) -> App {
    let backends = match options.renderer {
        Renderer::Vulkan => Backends::VULKAN,
        Renderer::Metal => Backends::METAL,
    };
    let profile = options.profile.clone();
    let mut gui = Gui::<R>::empty(options);
    gui.fit_guest_viewport = window.fit_guest_viewport;
    let mut app = App::new();
    attach_frontend(&mut app, gui, frontend);
    // Keep Bevy's default renderer configuration. The CPU mesh instance
    // builder misrenders CK meshes on Metal, and the default render executor
    // lets pipelining dispatch surface creation to the main thread.
    app.insert_resource(WinitSettings::desktop_app())
        .insert_resource(ClearColor(Color::srgb(0.025, 0.043, 0.065)))
        .add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    close_when_requested: !window.confirm_close,
                    primary_window: Some(Window {
                        title: window.title.into(),
                        resolution: (1440, 900).into(),
                        ..default()
                    }),
                    ..default()
                })
                .set(RenderPlugin {
                    render_creation: WgpuSettings {
                        backends: Some(backends),
                        ..default()
                    }
                    .into(),
                    ..default()
                }),
        )
        .add_plugins(EguiPlugin::default())
        .add_systems(Startup, setup::<R>)
        .add_systems(
            First,
            frame_rates::pace::<R>.before(bevy::time::TimeSystems),
        )
        .add_systems(
            Update,
            (
                update_window::<R>,
                render_scene::<R>,
                camera::<R>,
                sprites::render::<R>,
                background::sync::<R>,
                lighting::sync::<R>,
                particles::render::<R>,
                audio::sync::<R>,
                capture::<R>,
            )
                .chain()
                .after(tick::<R>),
        )
        // UI actions run in PostUpdate; choose the next update mode afterwards.
        .add_systems(Last, (frame_rates::sample::<R>, update_pacing::<R>).chain());
    if window.confirm_close {
        app.add_systems(Last, close_window::<R>.before(bevy::window::ExitSystems));
    }
    ui::install::<R>(&mut app);
    fixed::install(&mut app);
    if let Some(path) = profile {
        if let Err(error) = trace::install::<R>(&mut app, &path) {
            eprintln!("Cannot write frame profile {}: {error}", path.display());
        }
    } else {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../local/reports/gui-hitches.jsonl");
        if let Err(error) = trace::install_hitches::<R>(&mut app, &path) {
            eprintln!("Cannot write hitch log {}: {error}", path.display());
        }
    }
    app
}

/// Attach an application to a host with existing window and device resources.
pub fn attach_frontend<R: ReplaySource>(
    app: &mut App,
    mut gui: Gui<R>,
    mut frontend: impl Frontend<R>,
) {
    frontend.start(&mut gui);
    app.insert_non_send(gui)
        .insert_non_send(AppFrontend::<R>(Box::new(frontend)))
        .add_systems(Update, tick::<R>);
}

fn close_window<R: ReplaySource>(
    mut g: NonSendMut<Gui<R>>,
    mut frontend: NonSendMut<AppFrontend<R>>,
    mut closed: MessageReader<bevy::window::WindowCloseRequested>,
    primary: Query<(), With<PrimaryWindow>>,
    mut exit: MessageWriter<bevy::app::AppExit>,
) {
    if closed
        .read()
        .any(|request| primary.contains(request.window))
    {
        match frontend.0.confirm_close(&mut g) {
            Ok(true) => {
                exit.write(bevy::app::AppExit::Success);
            }
            Ok(false) => {}
            Err(error) => g.error = Some(error.to_string()),
        }
    }
}

fn update_pacing<R: ReplaySource>(
    g: NonSend<Gui<R>>,
    mut settings: ResMut<WinitSettings>,
    screenshots: Query<(), With<Screenshot>>,
) {
    let active = g.is_active()
        || (g.options.screenshot.is_some() && !g.screenshot_done)
        || !screenshots.is_empty();
    *settings = if active {
        // Keep playback, startup, seeking, single steps and GPU readback moving.
        WinitSettings::continuous()
    } else if g.loader.is_some() {
        // The loader reports through an mpsc channel, not a window event.
        let mode = UpdateMode::reactive_low_power(Duration::from_millis(50));
        WinitSettings {
            focused_mode: mode,
            unfocused_mode: mode,
        }
    } else {
        WinitSettings {
            // Ignore raw device activity in other windows while idle.
            focused_mode: UpdateMode::reactive_low_power(Duration::from_secs(5)),
            ..WinitSettings::desktop_app()
        }
    };
}
#[derive(Component)]
struct ViewCamera;
fn setup<R: ReplaySource>(
    mut commands: Commands,
    mut clusters: ResMut<bevy::light::cluster::GlobalClusterSettings>,
    mut egui: ResMut<bevy_egui::EguiGlobalSettings>,
    mut g: NonSendMut<Gui<R>>,
    mut images: ResMut<Assets<Image>>,
) {
    egui.auto_create_primary_context = false;
    // CK materials own their fixed-function lights; clustered PBR lighting is unused.
    clusters.gpu_clustering = None;
    let target = images.add(Image::new_target_texture(
        1280,
        720,
        bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
        None,
    ));
    g.target = Some(target.clone());
    commands.spawn((
        Camera3d::default(),
        Camera {
            order: -2,
            ..default()
        },
        RenderTarget::Image(target.clone().into()),
        background::SkyCamera,
        bevy::camera::visibility::RenderLayers::layer(1),
        bevy::core_pipeline::tonemapping::Tonemapping::None,
        Transform::IDENTITY,
    ));
    commands.spawn((
        Camera3d::default(),
        Camera {
            order: -1,
            clear_color: ClearColorConfig::None,
            ..default()
        },
        RenderTarget::Image(target.into()),
        ViewCamera,
        bevy::core_pipeline::tonemapping::Tonemapping::None,
        Transform::from_xyz(60., 80., 110.).looking_at(Vec3::ZERO, Vec3::Y),
    ));
    commands.spawn((Camera2d, bevy_egui::PrimaryEguiContext));
}
pub struct LoadedAssets {
    pub pack: ResourcePack,
    pub config: SimulationConfig,
    view: SceneView,
}

type Loaded = Result<LoadedAssets>;
#[derive(Default)]
struct SceneObjects {
    stamp: Option<(u64, u64, u8)>,
    runtime: bool,
    entities: Vec<u32>,
    lights: Vec<u32>,
    sprites: Vec<u32>,
    skies: Vec<u32>,
}
impl SceneObjects {
    fn refresh(
        &mut self,
        scene: &virtools_runtime::context::SceneContext,
        revision: u64,
        level: u8,
    ) {
        self.skies.clear();
        let stamp = (revision, scene.data_array_binding_revision(), level);
        if self.stamp == Some(stamp) {
            return;
        }
        self.stamp = Some(stamp);
        self.entities.clear();
        self.lights.clear();
        self.sprites.clear();
        let level_name = format!("Level_{level:02}");
        let lower = level_name.to_ascii_lowercase();
        self.runtime = scene.resources.iter().any(|(key, r)| {
            key.to_ascii_lowercase().contains(&lower)
                || r.source
                    .document
                    .objects
                    .iter()
                    .any(|o| o.name.eq_ignore_ascii_case(level_name.as_bytes()))
        });
        // Membership changes on load/create/delete; transforms and visibility
        // stay live and are read on every frame from this small set of IDs.
        for object in scene.objects() {
            if object.matrix.is_some() {
                self.entities.push(object.id);
            }
            match object.class {
                37 => self.sprites.push(object.id),
                38 | 39 => self.lights.push(object.id),
                _ => {}
            }
        }
    }
}
#[derive(Clone, Copy)]
struct CameraDrag {
    button: MouseButton,
    start: Vec2,
    active: bool,
}
pub struct Gui<R: ReplaySource = NoReplay> {
    pub options: Options,
    fit_guest_viewport: bool,
    pub frame_limit: u32,
    pub sync_to_screen: bool,
    pub cursor_visible: bool,
    pub exit_requested: bool,
    loader: Option<mpsc::Receiver<Loaded>>,
    pub player: Option<Player<R>>,
    replay: Option<replay::Worker<R>>,
    reset_replay_view: bool,
    view: SceneView,
    scene_objects: SceneObjects,
    audio: audio::AudioView,
    particles: particles::ParticleView,
    sprites: sprites::SpriteView,
    sky: background::SkyView,
    frame_rates: frame_rates::FrameRates,
    pub volume: f32,
    guest_size: [f32; 2],
    pub movie_path: Option<PathBuf>,
    pub error: Option<String>,
    viewport: egui::Rect,
    ui_scale: f32,
    target: Option<Handle<Image>>,
    target_id: Option<egui::TextureId>,
    keyboard_captured: bool,
    camera_drag: Option<CameraDrag>,
    center: Vec3,
    yaw: f32,
    pitch: f32,
    distance: f32,
    pub follow: bool,
    pub game_camera: bool,
    live_view: bool,
    pub revision: u64,
    stale_entities: Vec<Entity>,
    screenshot_ticks: usize,
    screenshot_done: bool,
}
/// Transport operations used by a replay frontend.
#[derive(Clone, Copy)]
pub enum PlaybackAction {
    Level(u8),
    Start,
    Pause,
    Step,
    Restart,
    Seek(usize),
    Home,
}

impl<R: ReplaySource> Gui<R> {
    pub fn empty(options: Options) -> Self {
        Self {
            options,
            fit_guest_viewport: false,
            frame_limit: 0,
            sync_to_screen: true,
            cursor_visible: true,
            exit_requested: false,
            loader: None,
            player: None,
            replay: None,
            reset_replay_view: false,
            view: SceneView::default(),
            scene_objects: SceneObjects::default(),
            audio: audio::AudioView::default(),
            particles: particles::ParticleView::default(),
            sprites: sprites::SpriteView::default(),
            sky: background::SkyView::default(),
            frame_rates: frame_rates::FrameRates::default(),
            volume: 0.7,
            guest_size: [640., 480.],
            movie_path: None,
            error: None,
            viewport: egui::Rect::NOTHING,
            ui_scale: 1.,
            target: None,
            target_id: None,
            keyboard_captured: false,
            camera_drag: None,
            center: Vec3::ZERO,
            yaw: 0.45,
            pitch: 0.7,
            distance: 100.,
            follow: true,
            game_camera: true,
            live_view: false,
            revision: 0,
            stale_entities: Vec::new(),
            screenshot_ticks: 0,
            screenshot_done: false,
        }
    }
    /// Run asset preparation on a background thread. Keep the current scene
    /// available until a replacement has successfully loaded when requested.
    pub fn load_assets_with(
        &mut self,
        keep_scene: bool,
        load: impl FnOnce() -> Result<(ResourcePack, SimulationConfig)> + Send + 'static,
    ) {
        if !keep_scene {
            self.player = None;
            self.replay = None;
            self.reset_replay_view = false;
            self.replace_view(SceneView::default());
        }
        self.error = None;
        self.cursor_visible = true;
        let root = self.options.assets.clone();
        let (tx, rx) = mpsc::channel();
        self.loader = Some(rx);
        std::thread::spawn(move || {
            let result = load().and_then(|(pack, config)| {
                Ok(LoadedAssets {
                    pack,
                    config,
                    view: SceneView::new(&root)?,
                })
            });
            let _ = tx.send(result);
        });
    }

    pub fn install_assets(&mut self, assets: LoadedAssets, level: u8) {
        let LoadedAssets { pack, config, view } = assets;
        self.update_guest_size(&config.system);
        let mut player = Player::new(pack, config);
        player.level = level;
        self.player = Some(player);
        self.replace_view(view);
        self.home();
    }

    fn replace_view(&mut self, view: SceneView) {
        self.audio.forget_sources();
        self.stale_entities.extend(self.view.drain_entities());
        self.view = view;
        self.revision += 1;
    }

    pub fn update_guest_size(&mut self, system: &virtools_runtime::system::VirtualSystem) {
        if let Some(mode) = system
            .drivers
            .get(system.current_driver as usize)
            .and_then(|driver| driver.modes.get(system.current_mode as usize))
        {
            self.guest_size = [mode.width as f32, mode.height as f32];
        }
    }

    pub fn viewport(&self) -> egui::Rect {
        self.viewport
    }

    pub fn set_viewport(&mut self, viewport: egui::Rect, scale: f32) {
        self.viewport = viewport;
        self.ui_scale = scale;
    }

    pub fn guest_size(&self) -> [f32; 2] {
        self.guest_size
    }

    pub fn scene_view_mut(&mut self) -> &mut SceneView {
        &mut self.view
    }

    pub fn render_fps(&self) -> Option<f64> {
        self.frame_rates.render_fps()
    }

    fn is_active(&self) -> bool {
        #[cfg(test)]
        if self.replay.is_none()
            && let Some(p) = &self.player
        {
            return p.needs_update();
        }
        self.player.as_ref().is_some_and(|p| {
            p.transport_pending
                || (p.error.is_none() && (p.playing || p.starting || p.seek_target.is_some()))
        })
    }

    pub fn is_loading(&self) -> bool {
        self.loader.is_some()
    }

    pub fn visible_entities(&self) -> usize {
        self.view.visible
    }

    pub fn asset_warnings(&self) -> &[String] {
        &self.view.warnings
    }

    pub fn home(&mut self) {
        let Some(p) = &self.player else {
            return;
        };
        let Ok(level) = p.pack.resource(&format!("Level_{:02}", p.level)) else {
            return;
        };
        let focus = p
            .pack
            .resource("Levelinit")
            .and_then(|init| {
                p.pack.resource("Balls").and_then(|balls| {
                    ballance_core::level::definition::LevelData::read(
                        &level,
                        &init,
                        &balls,
                        &format!("Level_{:02}.NMO", p.level),
                    )
                })
            })
            .ok()
            .and_then(|d| {
                d.reset_points
                    .get(d.starting_resetpoint)
                    .or_else(|| d.starts.first())
                    .map(|o| o.world_matrix[3])
            });
        self.center = focus
            .map(|p| scene::position([p[0], p[1], p[2]]))
            .unwrap_or(Vec3::ZERO);
        self.distance = 95.;
        self.yaw = 0.45;
        self.pitch = 0.72;
    }
    fn guest_position(&self, screen: egui::Pos2) -> Option<[f32; 2]> {
        let rect = self.viewport;
        if !rect.is_positive() || !rect.contains(screen) {
            return None;
        }
        let offset = screen - rect.min;
        Some([
            offset.x / rect.width() * self.guest_size[0],
            offset.y / rect.height() * self.guest_size[1],
        ])
    }
    pub fn playback(&mut self, action: PlaybackAction) -> Result<()> {
        if matches!(action, PlaybackAction::Home) {
            self.game_camera = false;
            self.follow = false;
            self.home();
        } else if let (Some(p), Some(worker)) = (&mut self.player, &mut self.replay) {
            if p.movie.is_none()
                && !matches!(action, PlaybackAction::Pause | PlaybackAction::Level(_))
            {
                return Err(Error("Open a recording first".into()));
            }
            worker.send(replay::Action::Transport(action))?;
            if let PlaybackAction::Level(level) = action {
                p.stop();
                p.level = level;
                self.revision += 1;
            }
            if let PlaybackAction::Seek(target) = &action {
                p.seek_target = Some(*target);
            }
            self.reset_replay_view |= match &action {
                PlaybackAction::Restart | PlaybackAction::Seek(_) => true,
                PlaybackAction::Start => !p.has_simulation() || p.ended() || p.error.is_some(),
                _ => false,
            };
            p.transport_pending = true;
            p.playing = matches!(action, PlaybackAction::Start);
            if matches!(action, PlaybackAction::Level(_)) {
                self.home();
            }
        } else {
            #[cfg(not(test))]
            if self.player.is_some() {
                return Err(Error("No replay worker is configured".into()));
            }
        }
        #[cfg(test)]
        if self.replay.is_none()
            && !matches!(action, PlaybackAction::Home)
            && let Some(p) = &mut self.player
        {
            if p.mode == Mode::Replay {
                return Err(Error("No replay worker is configured".into()));
            }
            #[cfg(test)]
            if p.mode == Mode::Replay
                && p.movie.is_none()
                && matches!(
                    action,
                    PlaybackAction::Start | PlaybackAction::Step | PlaybackAction::Restart
                )
            {
                return Err(Error("Open a recording first".into()));
            }
            match action {
                PlaybackAction::Level(level) => {
                    p.stop();
                    p.level = level;
                    self.revision += 1;
                    self.home();
                }
                PlaybackAction::Start => {
                    if p.simulation.is_none() || p.ended() || p.error.is_some() {
                        p.restart(true)?;
                        self.revision += 1;
                    } else {
                        p.playing = true;
                    }
                }
                PlaybackAction::Pause => p.pause(),
                PlaybackAction::Step => p.step_once()?,
                PlaybackAction::Restart => {
                    p.restart(self.fit_guest_viewport)?;
                    self.revision += 1;
                }
                PlaybackAction::Seek(target) => {
                    p.seek(target)?;
                    self.revision += 1;
                }
                PlaybackAction::Home => {}
            }
        }
        self.error = None;
        Ok(())
    }

    pub fn open_recording(&mut self, movie: R, level: Option<u8>) -> Result<()> {
        let p = self
            .player
            .as_mut()
            .ok_or_else(|| Error("Assets are still loading".into()))?;
        let level = level.unwrap_or(p.level);
        if let Some(worker) = &mut self.replay {
            worker.send(replay::Action::Open {
                level,
                movie: Some(movie.clone()),
            })?;
        }
        p.stop();
        p.movie = Some(movie);
        p.level = level;
        p.transport_pending = self.replay.is_some();
        self.revision += 1;
        self.reset_replay_view = false;
        Ok(())
    }

    pub fn change_recording(&mut self, first_change: usize, target: usize) -> Result<()> {
        let p = self
            .player
            .as_mut()
            .ok_or_else(|| Error("Assets are still loading".into()))?;
        if let Some(worker) = &mut self.replay {
            let movie = p
                .movie
                .as_ref()
                .ok_or_else(|| Error("Open a recording first".into()))?;
            worker.send(replay::Action::Edit {
                movie: movie.clone(),
                first_change,
                target,
            })?;
            p.transport_pending = true;
            p.playing = false;
            p.seek_target = Some(target);
            self.reset_replay_view = true;
        } else {
            #[cfg(not(test))]
            return Err(Error("No replay worker is configured".into()));
            #[cfg(test)]
            {
                p.pause();
                if first_change < p.cursor {
                    self.revision += 1;
                    if let Err(error) = p.restart(false).and_then(|()| p.seek(target)) {
                        p.stop();
                        return Err(error);
                    }
                } else if target > p.cursor {
                    p.seek(target)?;
                }
            }
        }
        Ok(())
    }

    pub fn replay_speed(&mut self, speed: f64) -> Result<()> {
        if !speed.is_finite() || speed <= 0. {
            return Err(Error("Replay speed must be positive and finite".into()));
        }
        if let Some(p) = &mut self.player {
            if let Some(worker) = &mut self.replay {
                worker.send(replay::Action::Speed(speed))?;
            }
            p.speed = speed;
        }
        Ok(())
    }

    pub fn start_replay_worker(&mut self, task: replay::Task<R>) -> Result<()> {
        self.replay = Some(replay::Worker::spawn(task)?);
        Ok(())
    }

    pub fn poll_replay(&mut self, mut events: impl FnMut(usize, &[GameEvent])) {
        let (Some(worker), Some(p)) = (&self.replay, &mut self.player) else {
            return;
        };
        if let Some(mail) = worker.poll() {
            for row in mail.events {
                if row.movie_epoch == worker.movie_epoch {
                    events(row.cursor, &row.events);
                }
            }
            if let Some(status) = mail.latest.filter(|status| status.epoch == worker.epoch) {
                events(status.cursor(), &[]);
                status.apply(p);
                if std::mem::take(&mut self.reset_replay_view) {
                    self.revision += 1;
                }
            }
            if mail.audio.epoch == worker.epoch {
                p.audio.receive(mail.audio.starts, mail.audio.instances);
            }
        }
        if !worker.alive() {
            p.playing = false;
            p.starting = false;
            p.seek_target = None;
            p.transport_pending = false;
            p.error
                .get_or_insert_with(|| "TAS replay worker stopped".into());
        }
    }
}
fn tick<R: ReplaySource>(
    trace: Option<Res<trace::Trace>>,
    mut g: NonSendMut<Gui<R>>,
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse: Res<ButtonInput<MouseButton>>,
    motion: Res<AccumulatedMouseMotion>,
    scroll: Res<AccumulatedMouseScroll>,
    window: Query<&Window, With<PrimaryWindow>>,
    mut frontend: Option<NonSendMut<AppFrontend<R>>>,
    #[cfg(test)] mut was_playing: Local<bool>,
    #[cfg(test)] mut was_starting: Local<bool>,
) {
    let _span = trace.as_deref().and_then(|t| t.span("simulation"));
    if let Some(loader) = &g.loader {
        match loader.try_recv() {
            Ok(result) => {
                g.loader = None;
                let result = result.and_then(|assets| {
                    if let Some(frontend) = frontend.as_deref_mut() {
                        frontend.0.assets_loaded(&mut g, assets)
                    } else {
                        g.install_assets(assets, 1);
                        Ok(())
                    }
                });
                if let Err(error) = result {
                    g.error = Some(error.to_string());
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                g.loader = None;
                g.error = Some("Asset loader stopped".into());
            }
        }
    }
    let input = devices::sample(
        &g,
        time.delta(),
        &keys,
        &mouse,
        &motion,
        &scroll,
        window.single().ok(),
    );
    if let Some(frontend) = frontend.as_deref_mut() {
        if let Err(error) = frontend.0.tick(&mut g, input) {
            g.error = Some(error.to_string());
        }
    }
    if g.replay.is_some() {
        g.poll_replay(|cursor, events| {
            if let Some(frontend) = frontend.as_deref_mut() {
                frontend.0.replay_events(cursor, events);
            }
        });
    }
    #[cfg(test)]
    {
        if g.replay.is_none()
            && let Some(p) = &mut g.player
        {
            let host_ms = if *was_playing || (*was_starting && p.starting) {
                time.delta_secs_f64() * 1000.
            } else {
                0.
            };
            p.update(host_ms, &InputState::default(), Duration::from_millis(7));
        }
        *was_playing = g.player.as_ref().is_some_and(|p| p.playing);
        *was_starting = g.player.as_ref().is_some_and(|p| p.starting);
    }
}

fn update_window<R: ReplaySource>(
    g: NonSend<Gui<R>>,
    mut window: Query<(&mut Window, &mut CursorOptions), With<PrimaryWindow>>,
    mut exit: MessageWriter<bevy::app::AppExit>,
) {
    if g.exit_requested {
        exit.write(bevy::app::AppExit::Success);
    }
    if let Ok((mut window, mut options)) = window.single_mut() {
        if options.visible != g.cursor_visible {
            options.visible = g.cursor_visible;
        }
        let present_mode = if g.sync_to_screen {
            PresentMode::Fifo
        } else {
            PresentMode::AutoNoVsync
        };
        if window.present_mode != present_mode {
            window.present_mode = present_mode;
        }
    }
}

fn active_level<R: ReplaySource>(player: &Player<R>) -> Option<u8> {
    let world = player.observation()?.world.as_ref()?;
    world
        .level
        .as_ref()?
        .name
        .strip_prefix("Level_")?
        .parse()
        .ok()
}

fn render_scene<R: ReplaySource>(
    trace: Option<Res<trace::Trace>>,
    mut g: NonSendMut<Gui<R>>,
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<fixed::FixedMaterial>>,
    mut images: ResMut<Assets<Image>>,
) {
    let _span = trace.as_deref().and_then(|t| t.span("scene"));
    let mut scene_objects = std::mem::take(&mut g.scene_objects);
    for entity in g.stale_entities.drain(..) {
        commands.entity(entity).despawn();
    }
    let Some(p) = &g.player else {
        g.live_view = false;
        return;
    };
    if p.error.is_some() {
        return;
    }
    let level_number = if g.fit_guest_viewport {
        active_level(p).unwrap_or(p.level)
    } else {
        p.level
    };
    let level = format!("Level_{level_number:02}");
    let shared = p.presentation_scene();
    let live_scene = shared.as_ref().map(|shared| shared.borrow());
    let mut objects = Vec::new();
    let mut runtime = false;
    if let Some(scene) = &live_scene {
        scene_objects.refresh(scene, g.revision, level_number);
        runtime = g.fit_guest_viewport || scene_objects.runtime;
        if runtime {
            for &id in &scene_objects.entities {
                let Ok(o) = scene.object(id) else {
                    continue;
                };
                // TT Sky is drawn with its own projection and depth pass.
                if o.properties.contains_key("sky_distortion") {
                    scene_objects.skies.push(o.id);
                    continue;
                }
                let (Some(matrix), Some(mesh)) = (o.matrix, o.current_mesh) else {
                    continue;
                };
                if let Ok(mesh) = scene.object(mesh) {
                    if let Some(source) = scene.resources.get(&mesh.resource) {
                        // Runtime Show/Hide already applies explicit hierarchy
                        // operations. A hidden transform frame does not hide
                        // a child which the game has individually shown.
                        let hidden = o.hidden;
                        let generated = scene.generated_meshes.get(&mesh.id).map(|(data, map)| {
                            scene::GeneratedMesh {
                                mesh: std::sync::Arc::new(data.clone()),
                                materials: map
                                    .iter()
                                    .map(|id| {
                                        scene.object(*id).ok().and_then(|m| {
                                            scene.resources.get(&m.resource).map(|r| {
                                                scene::MaterialBinding {
                                                    source: r.source.clone(),
                                                    local: m.local,
                                                    global: *id,
                                                }
                                            })
                                        })
                                    })
                                    .collect(),
                            }
                        });
                        let namespace = if generated.is_some() {
                            format!("procedural:{}", mesh.id)
                        } else {
                            mesh.resource.clone()
                        };
                        let mesh_index = if generated.is_some() {
                            mesh.id
                        } else {
                            mesh.local
                        };
                        objects.push(VisualObject {
                            state: fixed::DrawState::read(&o.properties),
                            key: format!("live:{}", o.id),
                            resource: namespace,
                            source: source.source.clone(),
                            mesh: Some(mesh_index),
                            generated,
                            matrix,
                            hidden,
                        });
                    }
                }
            }
        }
    }
    if !runtime {
        if let Ok(source) = p.pack.resource(&level) {
            for (&id, entity) in &source.entities {
                if entity.current_mesh.is_some() {
                    objects.push(VisualObject {
                        state: Default::default(),
                        key: format!("preview:{id}"),
                        generated: None,
                        resource: level.clone(),
                        source: source.clone(),
                        mesh: entity.current_mesh,
                        matrix: entity.world_matrix,
                        hidden: source.hidden(id),
                    });
                }
            }
        }
    }
    g.live_view = runtime;
    g.scene_objects = scene_objects;
    let generation = format!("{}:{}:{runtime}", g.revision, level);
    g.view.sync(
        &generation,
        objects,
        live_scene.as_deref().filter(|_| runtime),
        &mut commands,
        &mut meshes,
        &mut materials,
        &mut images,
    );
}
fn capture<R: ReplaySource>(mut g: NonSendMut<Gui<R>>, mut commands: Commands) {
    if g.options.screenshot.is_some()
        && !g.screenshot_done
        && g.player
            .as_ref()
            .is_some_and(|p| !p.starting && !p.transport_pending)
        && g.player.as_ref().is_some_and(|p| p.seek_target.is_none())
    {
        g.screenshot_ticks += 1;
        if g.screenshot_ticks == 180 {
            let mut capture = commands.spawn(Screenshot::primary_window());
            capture.observe(save_to_disk(g.options.screenshot.clone().unwrap()));
            if g.options.exit_after_screenshot {
                capture.observe(
                    |_: On<bevy::render::view::screenshot::ScreenshotCaptured>,
                     mut exit: MessageWriter<bevy::app::AppExit>| {
                        exit.write(bevy::app::AppExit::Success);
                    },
                );
            }
            g.screenshot_done = true;
        }
    }
}
fn camera<R: ReplaySource>(
    trace: Option<Res<trace::Trace>>,
    mut g: NonSendMut<Gui<R>>,
    window: Query<&Window, With<PrimaryWindow>>,
    buttons: Res<ButtonInput<MouseButton>>,
    motion: Res<AccumulatedMouseMotion>,
    scroll: Res<AccumulatedMouseScroll>,
    mut camera: Query<(&mut Transform, &mut Projection), With<ViewCamera>>,
    mut images: ResMut<Assets<Image>>,
    device: Option<Res<RenderDevice>>,
) {
    let _span = trace.as_deref().and_then(|t| t.span("camera"));
    let Ok(window) = window.single() else {
        return;
    };
    let Ok((mut transform, mut projection)) = camera.single_mut() else {
        return;
    };
    let rect = g.viewport;
    if rect.is_positive() {
        if let Some(mut image) = g.target.as_ref().and_then(|h| images.get_mut(h)) {
            let mut width = rect.width() * g.ui_scale;
            let mut height = rect.height() * g.ui_scale;
            let limit = if g.fit_guest_viewport {
                let limit = device.as_deref().map_or(4096., |device| {
                    device.limits().max_texture_dimension_2d as f32
                });
                // Only downscale if the viewport exceeds the GPU texture limit.
                let scale = (limit / width.max(height)).min(1.);
                width *= scale;
                height *= scale;
                limit
            } else {
                4096.
            };
            let size = bevy::render::render_resource::Extent3d {
                width: width.round().clamp(1., limit) as u32,
                height: height.round().clamp(1., limit) as u32,
                depth_or_array_layers: 1,
            };
            if image.texture_descriptor.size != size {
                image.resize(size);
            }
        }
    }
    let cursor = window.cursor_position();
    let over_viewport = !g.fit_guest_viewport
        && cursor.is_some_and(|p| {
            rect.contains(egui::pos2(
                p.x * window.scale_factor() / g.ui_scale,
                p.y * window.scale_factor() / g.ui_scale,
            ))
        });
    if !window.focused
        || g.camera_drag
            .is_some_and(|drag| !buttons.pressed(drag.button))
    {
        g.camera_drag = None;
    }
    if let Some(cursor) = cursor
        && window.focused
        && over_viewport
        && g.camera_drag.is_none()
    {
        g.camera_drag = [MouseButton::Left, MouseButton::Right]
            .into_iter()
            .find(|&button| buttons.just_pressed(button))
            .map(|button| CameraDrag {
                button,
                start: cursor,
                active: false,
            });
    }
    if let (Some(drag), Some(cursor)) = (&mut g.camera_drag, cursor)
        && cursor.distance_squared(drag.start) > 9.
    {
        drag.active = true;
    }
    // Own a gesture only when it starts inside the scene. A click on the
    // game's menu must not detach its camera, and a panel drag must not pan it.
    let moving = motion.delta != Vec2::ZERO;
    let drag = g
        .camera_drag
        .filter(|drag| drag.active)
        .map(|drag| drag.button);
    let pan = drag == Some(MouseButton::Left) && moving;
    let orbit = drag == Some(MouseButton::Right) && moving;
    let zoom = window.focused && over_viewport && scroll.delta.y != 0.;
    if pan || orbit || zoom {
        if g.game_camera {
            if let Some(ball) = g
                .player
                .as_ref()
                .and_then(|p| p.observation())
                .and_then(|o| o.ball.as_ref())
            {
                g.center = scene::position(ball.position);
            }
            let offset = transform.translation - g.center;
            let distance = offset.length().max(0.001);
            g.distance = distance;
            g.yaw = offset.x.atan2(offset.z);
            g.pitch = (offset.y / distance).asin().clamp(0.05, 1.5);
            g.game_camera = false;
        }
        if orbit {
            g.game_camera = false;
            g.yaw -= motion.delta.x * 0.006;
            g.pitch = (g.pitch + motion.delta.y * 0.006).clamp(0.05, 1.5);
        }
        if pan {
            let right = transform.right().as_vec3();
            let up = transform.up().as_vec3();
            let distance = g.distance;
            g.center += (-right * motion.delta.x + up * motion.delta.y) * distance * 0.0015;
            g.follow = false;
            g.game_camera = false;
        }
        if zoom {
            g.distance = (g.distance * (-scroll.delta.y * 0.10).exp()).clamp(3., 3000.);
        }
    }
    if g.follow && !g.game_camera {
        if let Some(ball) = g
            .player
            .as_ref()
            .and_then(|p| p.observation())
            .and_then(|o| o.ball.as_ref())
        {
            g.center = scene::position(ball.position);
        }
    }
    let (sy, cy) = g.yaw.sin_cos();
    let (sp, cp) = g.pitch.sin_cos();
    *transform =
        Transform::from_translation(g.center + Vec3::new(sy * cp, sp, cy * cp) * g.distance)
            .looking_at(g.center, Vec3::Y);
    // Returning to the editor camera also restores its lens.
    if let Projection::Perspective(p) = &mut *projection {
        p.fov = std::f32::consts::FRAC_PI_4;
        p.near = 0.1;
        p.far = 10_000.;
    }
    if let Some((view, camera)) = authored_view(&g) {
        *transform = view;
        if let (Some(camera), Projection::Perspective(p)) = (camera, &mut *projection) {
            let aspect = (rect.width() / rect.height()).max(0.1);
            p.fov = 2. * ((camera.horizontal_fov * 0.5).tan() / aspect).atan();
            p.near = camera.near.max(0.01);
            p.far = camera.far.max(p.near + 1.);
        }
    }
}
fn authored_view<R: ReplaySource>(
    g: &Gui<R>,
) -> Option<(
    Transform,
    Option<virtools_runtime::assets::appearance::Camera>,
)> {
    if !g.game_camera || !g.live_view {
        return None;
    }
    let shared = g.player.as_ref()?.presentation_scene()?;
    let scene = shared.borrow();
    let id = scene.environment.get("active_camera")?.object_id().ok()??;
    let object = scene.object(id).ok()?;
    let mut view = scene::transform(object.matrix?);
    view.scale = Vec3::ONE;
    let camera = scene.camera(id).ok().flatten();
    // CKRenderedScene::PrepareCameras runs LookAt for CKTargetCamera before
    // drawing. Its saved orientation is not the final view after an orbit.
    if let Some(target) = scene
        .camera_target(id)
        .ok()
        .flatten()
        .and_then(|id| scene.matrix(id).ok())
    {
        view = target_view(
            view,
            scene::position([target[3][0], target[3][1], target[3][2]]),
        );
    }
    Some((view, camera))
}

fn target_view(mut view: Transform, target: Vec3) -> Transform {
    let direction = target - view.translation;
    if direction.length() < f32::EPSILON {
        return view;
    }
    let forward = direction.normalize();
    let right = forward.cross(Vec3::Y);
    let up = right.cross(forward);
    if up.y == 0. {
        return view;
    }
    // The authored matrix retains its pre-orbit basis in the headless scene.
    // CK's renderer writes LookAt back each frame, so its old-up continuity
    // check uses the previous view. Applying that check to the saved basis
    // instead rolls the game camera 180 degrees after a horizontal half-turn.
    // Ballance's target cameras orbit upright around the world Y axis.
    view.rotation = Quat::from_mat3(&Mat3::from_cols(
        right.normalize(),
        up.normalize(),
        -forward,
    ));
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_recording::TestRecording as Recording;
    type Gui = super::Gui<Recording>;
    type Player = crate::player::Player<Recording>;

    fn idle_player() -> Player {
        let pack = ResourcePack::decode([(
            "test.nmo".into(),
            include_bytes!("../../../fixtures/assets/two-nodes.nmo").to_vec(),
        )])
        .unwrap();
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
            player.simulation = Some(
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
                assert!(p.simulation.is_none());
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
    fn left_drag_pans_only_when_the_gesture_starts_in_the_viewport() {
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
            .press(MouseButton::Left);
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
            p.mode = Mode::Game;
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
        for (sync, expected) in [(false, PresentMode::AutoNoVsync), (true, PresentMode::Fifo)] {
            app.world_mut()
                .non_send_mut::<super::Gui<NoReplay>>()
                .sync_to_screen = sync;
            app.update();
            assert_eq!(present_mode(&app), expected);
        }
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
            p.mode = Mode::Game;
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
        player.pack = ResourcePack::decode([(
            "base.nmo".into(),
            include_bytes!("../../../fixtures/assets/two-nodes.nmo").to_vec(),
        )])
        .unwrap();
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
                    ambient: Vec4::from_array(virtools_runtime::assets::appearance::rgba(color)),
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
        let pack = ResourcePack::decode([(
            "test.nmo".into(),
            include_bytes!("../../../fixtures/assets/two-nodes.nmo").to_vec(),
        )])
        .unwrap();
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
            let shared = player.simulation.as_ref().unwrap().session().scene();
            let mut scene = shared.borrow_mut();
            let camera = scene.create(34, b"camera".to_vec(), "test", true).unwrap();
            scene.environment.insert(
                "active_camera".into(),
                virtools_runtime::assets::parameter::Value::object([0, 0], Some(camera)),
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
        p.mode = Mode::Game;
        p.playing = true;
        let mut g = Gui::empty(Options::default());
        g.player = Some(p);
        g.live_view = true;
        let horizontal =
            |view: Transform| Vec2::new(view.forward().x, view.forward().z).normalize();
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
        let mut scene = virtools_runtime::context::SceneContext::default();
        let mut index = SceneObjects::default();
        index.refresh(&scene, 0, 1);
        let sprite = scene.create(37, b"sprite".to_vec(), "test", true).unwrap();
        index.refresh(&scene, 0, 1);
        assert_eq!(index.sprites, [sprite]);
        let stamp = index.stamp;
        scene
            .set_matrix(sprite, virtools_runtime::context::identity(), false)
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

    fn check_live_scene_submits_ball_reward_sprites(
        runtime: ballance_core::runtime::GameplayRuntime,
    ) {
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
        let shared = player.simulation.as_ref().unwrap().session().scene();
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
        let mut sky = world.query_filtered::<(&Mesh3d, &MeshMaterial3d<fixed::FixedMaterial>), With<bevy::camera::visibility::RenderLayers>>();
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
        let mut query =
            world.query_filtered::<(&Transform, &Visibility, &Mesh3d), With<scene::GameMesh>>();
        let models = query
            .iter(world)
            .filter(|(t, v, _)| {
                t.translation.distance(position) < 0.001 && **v == Visibility::Visible
            })
            .collect::<Vec<_>>();
        assert!(
            !models.is_empty(),
            "live ball must reach the renderer at the simulated position"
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
        let mut sprites = world
            .query_filtered::<&MeshMaterial3d<fixed::FixedMaterial>, With<sprites::GameSprite>>();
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
                o.class == 30
                    && (o.name == b"P_Extra_Point_SilverBall" || o.name == b"ShadowPolyBig")
            }) {
                changed.push(object.id);
            }
            assert!(!changed.is_empty());
            for id in changed {
                scene.object_mut(id).unwrap().properties.insert(
                    "diffuse".into(),
                    virtools_runtime::assets::parameter::Value::floats(
                        virtools_runtime::assets::parameter::COLOR,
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
        let mut changed_sprites = world
            .query_filtered::<&MeshMaterial3d<fixed::FixedMaterial>, With<sprites::GameSprite>>();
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
            world.query_filtered::<&MeshMaterial3d<fixed::FixedMaterial>, With<scene::GameMesh>>();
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
}
