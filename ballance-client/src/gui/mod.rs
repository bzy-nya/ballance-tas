//! Native application shell. Bevy owns presentation, core owns the game state.
mod audio;
mod background;
#[cfg(test)]
mod benchmark;
mod devices;
mod frame_rates;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
mod icon;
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
    render::{fixed, game_pass::GamePass, scene},
};
use ballance_core::{
    Error, Result, SimulationConfig, observation::GameEvent, resources::ResourcePack,
};
pub use bevy;
use bevy::{
    camera::{CameraOutputMode, RenderTarget, Viewport},
    input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll},
    prelude::*,
    render::{
        RenderPlugin,
        render_resource::BlendState,
        renderer::RenderDevice,
        settings::{Backends, WgpuSettings},
        view::screenshot::{Screenshot, save_to_disk},
    },
    window::{CursorOptions, MonitorSelection, PresentMode, PrimaryWindow, WindowMode},
    winit::{UpdateMode, WinitSettings},
};
pub use bevy::{
    input::ButtonInput, math::Vec3, prelude::KeyCode, render::renderer::RenderAdapterInfo,
};
pub use bevy_egui::egui;
use bevy_egui::{EguiContexts, EguiPlugin, EguiPrimaryContextPass};
pub use devices::DeviceInput;
pub use scene::GhostBall;
use scene::{SceneView, VisualObject};
use std::{
    num::NonZero,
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

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum AspectRatio {
    #[default]
    Classic4x3,
    Wide16x9,
    Fill,
}

impl AspectRatio {
    pub fn next(self) -> Self {
        match self {
            Self::Classic4x3 => Self::Wide16x9,
            Self::Wide16x9 => Self::Fill,
            Self::Fill => Self::Classic4x3,
        }
    }
}
impl Default for Options {
    fn default() -> Self {
        Self {
            assets: Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets"),
            screenshot: None,
            renderer: if cfg!(target_os = "macos") {
                Renderer::Metal
            } else {
                Renderer::Vulkan
            },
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
    /// Handle files dropped onto the primary window.
    fn files_dropped(
        &mut self,
        _desktop: &mut Gui<R>,
        _paths: Vec<PathBuf>,
        _shift_held: bool,
    ) -> Result<()> {
        Ok(())
    }
    fn confirm_close(&mut self, _desktop: &mut Gui<R>) -> Result<bool> {
        Ok(true)
    }
}

struct AppFrontend<R: ReplaySource>(Box<dyn Frontend<R>>);

pub struct WindowOptions {
    pub title: &'static str,
    pub icon_png: &'static [u8],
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
    #[cfg(target_os = "macos")]
    let renderer = options.renderer;
    let mut gui = Gui::<R>::empty(options);
    gui.fit_guest_viewport = window.fit_guest_viewport;
    let mut app = App::new();
    attach_frontend(&mut app, gui, frontend);
    let (initial_present_mode, initial_frame_latency, initial_window_mode) = {
        let gui = app.world().non_send::<Gui<R>>();
        (
            target_present_mode(gui.sync_to_screen),
            Some(target_frame_latency(
                gui.sync_to_screen,
                gui.fullscreen || gui.per_pixel_raytrace || gui.anisotropic_filtering,
            )),
            target_window_mode(gui.fullscreen),
        )
    };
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
                        mode: initial_window_mode,
                        present_mode: initial_present_mode,
                        desired_maximum_frame_latency: initial_frame_latency,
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
                })
                .set(bevy::pbr::PbrPlugin {
                    prepass_enabled: false,
                    add_default_deferred_lighting_plugin: false,
                    gltf_enable_standard_materials: false,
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
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    icon::install(&mut app, window.icon_png);
    ui::install::<R>(&mut app);
    crate::render::rt::install(&mut app);
    fixed::install(&mut app);
    app.add_plugins(GamePass);
    #[cfg(target_os = "macos")]
    if renderer == Renderer::Metal {
        install_metal_drawable_sync(&mut app);
    }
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
    app.add_message::<bevy::window::FileDragAndDrop>()
        .insert_non_send(gui)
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
fn fit_viewport(physical_width: u32, physical_height: u32, [gw, gh]: [f32; 2]) -> Viewport {
    let pw = physical_width.max(1);
    let ph = physical_height.max(1);
    let gw = gw.max(1.);
    let gh = gh.max(1.);
    let scale = (pw as f32 / gw).min(ph as f32 / gh);
    let vw = (gw * scale).round().clamp(1., pw as f32) as u32;
    let vh = (gh * scale).round().clamp(1., ph as f32) as u32;
    Viewport {
        physical_position: UVec2::new((pw - vw) / 2, (ph - vh) / 2),
        physical_size: UVec2::new(vw, vh),
        ..default()
    }
}
fn fit_aspect_viewport(
    physical_width: u32,
    physical_height: u32,
    guest_size: [f32; 2],
    aspect_ratio: AspectRatio,
) -> Viewport {
    let pw = physical_width.max(1);
    let ph = physical_height.max(1);
    match aspect_ratio {
        AspectRatio::Classic4x3 => fit_viewport(pw, ph, guest_size),
        AspectRatio::Wide16x9 => fit_viewport(pw, ph, [16., 9.]),
        AspectRatio::Fill => Viewport {
            physical_position: UVec2::ZERO,
            physical_size: UVec2::new(pw, ph),
            ..default()
        },
    }
}
fn parse_msaa_env() -> Option<Msaa> {
    match std::env::var("BALLANCE_MSAA")
        .ok()
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("0" | "1" | "off" | "none" | "false") => Some(Msaa::Off),
        Some("2" | "2x") => Some(Msaa::Sample2),
        Some("4" | "4x") => Some(Msaa::Sample4),
        _ => None,
    }
}
#[cfg(test)]
fn default_msaa() -> Msaa {
    parse_msaa_env().unwrap_or(Msaa::Sample4)
}
fn setup<R: ReplaySource>(
    mut commands: Commands,
    mut clusters: ResMut<bevy::light::cluster::GlobalClusterSettings>,
    mut egui: ResMut<bevy_egui::EguiGlobalSettings>,
    mut g: NonSendMut<Gui<R>>,
    mut images: ResMut<Assets<Image>>,
    window: Query<&Window, With<PrimaryWindow>>,
) {
    egui.auto_create_primary_context = false;
    // CK materials own their fixed-function lights; clustered PBR lighting is unused.
    clusters.gpu_clustering = None;
    if g.fit_guest_viewport {
        // Render sky + 3D world in a single Camera3d directly into the primary
        // window swapchain using a centered aspect-fitted viewport, and attach
        // Egui overlays to ViewCamera so there is no intermediate image or blit.
        g.target = None;
        let initial_viewport = window
            .single()
            .ok()
            .filter(|w| w.physical_width() > 0 && w.physical_height() > 0)
            .map(|w| {
                fit_aspect_viewport(
                    w.physical_width(),
                    w.physical_height(),
                    g.guest_size,
                    g.aspect_ratio,
                )
            });
        commands.spawn((
            Camera3d::default(),
            Camera {
                order: -1,
                clear_color: ClearColorConfig::Custom(Color::BLACK),
                output_mode: CameraOutputMode::Write {
                    blend_state: Some(BlendState::REPLACE),
                    clear_color: ClearColorConfig::Custom(Color::BLACK),
                },
                viewport: initial_viewport,
                ..default()
            },
            g.effective_msaa(),
            ViewCamera,
            bevy::core_pipeline::tonemapping::Tonemapping::None,
            Transform::from_xyz(60., 80., 110.).looking_at(Vec3::ZERO, Vec3::Y),
            bevy_egui::PrimaryEguiContext,
        ));
        return;
    }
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
            order: -1,
            clear_color: ClearColorConfig::Custom(Color::BLACK),
            ..default()
        },
        g.effective_msaa(),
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
    stamp: Option<(u64, u64, u64, u64, u8)>,
    runtime: bool,
    entities: Vec<u32>,
    lights: Vec<u32>,
    sprites: Vec<u32>,
    skies: Vec<u32>,
}
impl SceneObjects {
    fn refresh(&mut self, scene: &ballance_host::scene::SceneContext, revision: u64, level: u8) {
        let stamp = (
            revision,
            scene.visual_instance_id(),
            scene.visual_full_revision(),
            scene.data_array_binding_revision(),
            level,
        );
        if self.stamp == Some(stamp) {
            return;
        }
        self.stamp = Some(stamp);
        self.entities.clear();
        self.lights.clear();
        self.sprites.clear();
        self.skies.clear();
        let level_name = format!("Level_{level:02}");
        let lower = level_name.to_ascii_lowercase();
        self.runtime = scene.resources.iter().any(|(key, r)| {
            key.to_ascii_lowercase().contains(&lower)
                || r.source
                    .objects
                    .iter()
                    .any(|o| o.name.eq_ignore_ascii_case(level_name.as_bytes()))
        });
        // Membership changes on load/create/delete; transforms and visibility
        // stay live and are read on every frame from this small set of IDs.
        for object in scene.objects() {
            if object.matrix.is_some() {
                self.entities.push(object.id);
                if object.properties.contains_key("sky_distortion") {
                    self.skies.push(object.id);
                }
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
    pub aspect_ratio: AspectRatio,
    pub fullscreen: bool,
    pub anisotropic_filtering: bool,
    pub per_pixel_raytrace: bool,
    pub msaa: Msaa,
    msaa_override: bool,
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
    sky_clip_from_local: Mat4,
    view_clip_from_world: Option<Mat4>,
    frame_rates: frame_rates::FrameRates,
    pub volume: f32,
    guest_size: [f32; 2],
    pub movie_path: Option<PathBuf>,
    pub error: Option<String>,
    viewport: egui::Rect,
    overlay_viewport: egui::Rect,
    ui_scale: f32,
    target: Option<Handle<Image>>,
    target_id: Option<egui::TextureId>,
    keyboard_captured: bool,
    pointer_captured: bool,
    pointer_dragging_ui: bool,
    camera_drag: Option<CameraDrag>,
    center: Vec3,
    yaw: f32,
    pitch: f32,
    distance: f32,
    pub follow: bool,
    pub game_camera: bool,
    pub ghost_ball: Option<GhostBall>,
    live_view: bool,
    pub revision: u64,
    stale_entities: Vec<Entity>,
    hovered_files: Vec<PathBuf>,
    egui_shift_held: bool,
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
        let env_msaa = parse_msaa_env();
        Self {
            options,
            fit_guest_viewport: false,
            frame_limit: 0,
            sync_to_screen: true,
            aspect_ratio: AspectRatio::Classic4x3,
            fullscreen: false,
            anisotropic_filtering: false,
            per_pixel_raytrace: std::env::var("BALLANCE_RT")
                .ok()
                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on")),
            msaa: env_msaa.unwrap_or(Msaa::Sample4),
            msaa_override: env_msaa.is_some(),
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
            sky_clip_from_local: Mat4::IDENTITY,
            view_clip_from_world: None,
            frame_rates: frame_rates::FrameRates::default(),
            volume: 0.7,
            guest_size: [640., 480.],
            movie_path: None,
            error: None,
            viewport: egui::Rect::NOTHING,
            overlay_viewport: egui::Rect::NOTHING,
            ui_scale: 1.,
            target: None,
            target_id: None,
            keyboard_captured: false,
            pointer_captured: false,
            pointer_dragging_ui: false,
            camera_drag: None,
            center: Vec3::ZERO,
            yaw: 0.45,
            pitch: 0.7,
            distance: 100.,
            follow: true,
            game_camera: true,
            ghost_ball: None,
            live_view: false,
            revision: 0,
            stale_entities: Vec::new(),
            hovered_files: Vec::new(),
            egui_shift_held: false,
            screenshot_ticks: 0,
            screenshot_done: false,
        }
    }

    pub fn hovered_files(&self) -> &[PathBuf] {
        &self.hovered_files
    }

    pub fn set_hovered_files(&mut self, paths: Vec<PathBuf>) {
        self.hovered_files = paths;
    }
    fn effective_msaa(&self) -> Msaa {
        // Under hardware ray tracing, drop default 4x MSAA to 2x MSAA to halve
        // TBDR tile memory and attachment bandwidth at high DPI/fullscreen.
        if !self.msaa_override && self.per_pixel_raytrace && self.msaa == Msaa::Sample4 {
            Msaa::Sample2
        } else {
            self.msaa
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
        let already_uploaded = self.view.cached_image_keys();
        let (tx, rx) = mpsc::channel();
        self.loader = Some(rx);
        std::thread::spawn(move || {
            let result = load().and_then(|(pack, config)| {
                let mut view = SceneView::new(&root)?;
                view.predecode_pack_textures(&pack, &already_uploaded);
                Ok(LoadedAssets { pack, config, view })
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

    fn replace_view(&mut self, mut view: SceneView) {
        self.audio.forget_sources();
        self.stale_entities.extend(self.view.drain_entities());
        view.carry_caches_from(&mut self.view);
        self.view = view;
        self.revision += 1;
    }

    pub fn update_guest_size(&mut self, system: &ballance_host::scene::system::VirtualSystem) {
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

    pub fn overlay_viewport(&self) -> egui::Rect {
        if self.overlay_viewport.is_positive() {
            self.overlay_viewport
        } else {
            self.viewport
        }
    }

    pub fn set_viewport(&mut self, viewport: egui::Rect, scale: f32) {
        self.viewport = viewport;
        self.overlay_viewport = viewport;
        self.ui_scale = scale;
    }

    pub(crate) fn set_viewports(
        &mut self,
        viewport: egui::Rect,
        overlay_viewport: egui::Rect,
        scale: f32,
    ) {
        self.viewport = viewport;
        self.overlay_viewport = overlay_viewport;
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

    pub fn is_live_view(&self) -> bool {
        self.live_view
    }

    /// Project a native CK world point (`[x, y, z]`) into viewport UI coordinates.
    pub fn project_world_point(&self, ck_pos: [f32; 3]) -> Option<egui::Pos2> {
        let rect = self.viewport;
        if !rect.is_positive() {
            return None;
        }
        let clip_from_world = self.view_clip_from_world?;
        let p = scene::position(ck_pos);
        let clip = clip_from_world * p.extend(1.0);
        if clip.w <= 1e-4 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        Some(egui::pos2(
            rect.left() + (ndc.x * 0.5 + 0.5) * rect.width(),
            rect.top() + (0.5 - ndc.y * 0.5) * rect.height(),
        ))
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
        let rect = self.overlay_viewport();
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
                PlaybackAction::Restart => true,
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
            if p.fixture.mode == Mode::Replay {
                return Err(Error("No replay worker is configured".into()));
            }
            match action {
                PlaybackAction::Level(level) => {
                    p.stop();
                    p.level = level;
                    self.revision += 1;
                    self.home();
                }
                PlaybackAction::Start => {
                    if p.fixture.simulation.is_none() || p.ended() || p.error.is_some() {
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
                let replaces_scene = status.replaces_scene();
                events(status.cursor(), &[]);
                status.apply(p);
                if replaces_scene && std::mem::take(&mut self.reset_replay_view) {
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
    window: Query<(Entity, &Window), With<PrimaryWindow>>,
    file_drops: Option<MessageReader<bevy::window::FileDragAndDrop>>,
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
    let primary_window = window.single().ok();
    let primary_entity = primary_window.map(|(entity, _)| entity);
    let mut dropped_files = Vec::new();
    if let Some(mut drops) = file_drops {
        for event in drops.read() {
            match event {
                bevy::window::FileDragAndDrop::HoveredFile { window, path_buf }
                    if primary_entity.is_none_or(|primary| *window == primary) =>
                {
                    if !g.hovered_files.contains(path_buf) {
                        g.hovered_files.push(path_buf.clone());
                    }
                }
                bevy::window::FileDragAndDrop::HoveredFileCanceled { window }
                    if primary_entity.is_none_or(|primary| *window == primary) =>
                {
                    g.hovered_files.clear();
                }
                bevy::window::FileDragAndDrop::DroppedFile { window, path_buf }
                    if primary_entity.is_none_or(|primary| *window == primary) =>
                {
                    g.hovered_files.clear();
                    dropped_files.push(path_buf.clone());
                }
                _ => {}
            }
        }
    }
    // Poll replay before frontend.tick so overlays and ghost ball sync against
    // the exact live frame that render_scene is about to draw on this tick.
    if g.replay.is_some() {
        g.poll_replay(|cursor, events| {
            if let Some(frontend) = frontend.as_deref_mut() {
                frontend.0.replay_events(cursor, events);
            }
        });
    }
    let input = devices::sample(
        &g,
        time.delta(),
        &keys,
        &mouse,
        &motion,
        &scroll,
        primary_window.map(|(_, w)| w),
    );
    if let Some(frontend) = frontend.as_deref_mut() {
        if let Err(error) = frontend.0.tick(&mut g, input) {
            g.error = Some(error.to_string());
        }
        if !dropped_files.is_empty() {
            let shift_held = g.egui_shift_held
                || keys.pressed(KeyCode::ShiftLeft)
                || keys.pressed(KeyCode::ShiftRight);
            if let Err(error) = frontend.0.files_dropped(&mut g, dropped_files, shift_held) {
                g.error = Some(error.to_string());
            }
        }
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

fn target_present_mode(sync_to_screen: bool) -> PresentMode {
    if sync_to_screen {
        PresentMode::Fifo
    } else {
        // Prefer tear-free triple-buffered Mailbox (Fast Sync) when VSync is off
        // so backends that support it (Vulkan/DX12) avoid mid-scanout tearing,
        // falling back to Immediate -> Fifo only when Mailbox is unavailable.
        PresentMode::Mailbox
    }
}

fn target_frame_latency(sync_to_screen: bool, _high_load_present: bool) -> NonZero<u32> {
    if sync_to_screen {
        // Triple buffering keeps VSync steady across occasional frame spikes.
        NonZero::new(2).unwrap()
    } else {
        match std::env::var("BALLANCE_NO_VSYNC_DRAWABLES")
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("2") => NonZero::new(1).unwrap(),
            // Keep 3 drawables (triple buffering) by default even when VSync is
            // off: on macOS Metal, dropping CAMetalLayer.maximumDrawableCount to 2
            // with displaySyncEnabled = NO causes front-buffer contention, severe
            // tearing, and 25-35ms nextDrawable stalls.
            _ => NonZero::new(2).unwrap(),
        }
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MetalDrawableTracker {
    present_mode: PresentMode,
    width: u32,
    height: u32,
    desired_drawables: usize,
    reapply_next_frame: bool,
}

#[cfg(any(target_os = "macos", test))]
impl MetalDrawableTracker {
    fn new(present_mode: PresentMode, width: u32, height: u32, desired_drawables: usize) -> Self {
        Self {
            present_mode,
            width,
            height,
            desired_drawables,
            reapply_next_frame: false,
        }
    }

    /// Returns `Some(count)` when `CAMetalLayer.maximumDrawableCount` should be
    /// updated on the main thread before this frame's `prepare_windows` runs.
    ///
    /// Bevy 0.19 reconfigures `wgpu::Surface` whenever `present_mode` or size
    /// changes without updating `configuration.desired_maximum_frame_latency`,
    /// which resets `maximumDrawableCount` to the initial surface setting.
    /// Re-applying on the following `ExtractSchedule` (main thread, render
    /// thread idle) restores the requested drawable count without recreating
    /// the Metal sublayer.
    fn step(
        &mut self,
        present_mode: PresentMode,
        width: u32,
        height: u32,
        desired_drawables: usize,
    ) -> Option<usize> {
        let reconfigured =
            self.present_mode != present_mode || self.width != width || self.height != height;
        let latency_changed = self.desired_drawables != desired_drawables;
        let apply_now = self.reapply_next_frame || (latency_changed && !reconfigured);

        self.present_mode = present_mode;
        self.width = width;
        self.height = height;
        self.desired_drawables = desired_drawables;
        self.reapply_next_frame = reconfigured;

        apply_now.then_some(desired_drawables)
    }
}

#[cfg(target_os = "macos")]
fn install_metal_drawable_sync(app: &mut App) {
    use bevy::render::{ExtractSchedule, RenderApp};
    if let Some(render) = app.get_sub_app_mut(RenderApp) {
        render.add_systems(ExtractSchedule, sync_metal_drawable_count);
    }
}

#[cfg(target_os = "macos")]
fn sync_metal_drawable_count(
    windows: bevy::render::Extract<Query<(Entity, &Window, &bevy::window::RawHandleWrapper)>>,
    mut trackers: Local<std::collections::HashMap<Entity, MetalDrawableTracker>>,
) {
    for (entity, window, handle) in &windows {
        let width = window.resolution.physical_width().max(1);
        let height = window.resolution.physical_height().max(1);
        let desired_drawables = window
            .desired_maximum_frame_latency
            .map(|latency| (latency.get() as usize + 1).clamp(2, 3))
            .unwrap_or(3);
        if let Some(tracker) = trackers.get_mut(&entity) {
            if let Some(count) = tracker.step(window.present_mode, width, height, desired_drawables)
            {
                set_metal_drawable_count(handle, count);
            }
        } else {
            trackers.insert(
                entity,
                MetalDrawableTracker::new(window.present_mode, width, height, desired_drawables),
            );
        }
    }
}

#[cfg(target_os = "macos")]
fn set_metal_drawable_count(handle: &bevy::window::RawHandleWrapper, desired_drawables: usize) {
    use objc2::{
        MainThreadMarker, msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject},
    };
    let Some(_mtm) = MainThreadMarker::new() else {
        return;
    };
    let wgpu::rwh::RawWindowHandle::AppKit(appkit) = handle.get_window_handle() else {
        return;
    };
    let Some(metal_cls) = AnyClass::get(c"CAMetalLayer") else {
        return;
    };
    let count = desired_drawables.clamp(2, 3);
    // SAFETY: `ExtractSchedule` runs on the main thread while the render thread
    // is idle; `appkit.ns_view` is a live `NSView` owned by `RawHandleWrapper`.
    unsafe {
        let ns_view: &AnyObject = appkit.ns_view.cast().as_ref();
        let root_layer: Option<Retained<AnyObject>> = msg_send![ns_view, layer];
        if let Some(root_layer) = root_layer {
            apply_drawable_count_recursive(&root_layer, metal_cls, count);
        }
    }
}

#[cfg(target_os = "macos")]
unsafe fn apply_drawable_count_recursive(
    layer: &objc2::runtime::AnyObject,
    metal_cls: &objc2::runtime::AnyClass,
    count: usize,
) {
    use objc2::{msg_send, rc::Retained, runtime::AnyObject};
    let is_metal: bool = unsafe { msg_send![layer, isKindOfClass: metal_cls] };
    if is_metal {
        let current: usize = unsafe { msg_send![layer, maximumDrawableCount] };
        if current != count {
            let _: () = unsafe { msg_send![layer, setMaximumDrawableCount: count] };
        }
        return;
    }
    let sublayers: Option<Retained<AnyObject>> = unsafe { msg_send![layer, sublayers] };
    if let Some(sublayers) = sublayers {
        let len: usize = unsafe { msg_send![&*sublayers, count] };
        for i in 0..len {
            let child: *const AnyObject = unsafe { msg_send![&*sublayers, objectAtIndex: i] };
            if let Some(child) = unsafe { child.as_ref() } {
                unsafe { apply_drawable_count_recursive(child, metal_cls, count) };
            }
        }
    }
}

fn target_window_mode(fullscreen: bool) -> WindowMode {
    if fullscreen {
        WindowMode::BorderlessFullscreen(MonitorSelection::Current)
    } else {
        WindowMode::Windowed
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
        let mode = target_window_mode(g.fullscreen);
        if window.mode != mode {
            window.mode = mode;
        }
        let present_mode = target_present_mode(g.sync_to_screen);
        if window.present_mode != present_mode {
            window.present_mode = present_mode;
        }
        let frame_latency = Some(target_frame_latency(
            g.sync_to_screen,
            g.fullscreen || g.per_pixel_raytrace || g.anisotropic_filtering,
        ));
        if window.desired_maximum_frame_latency != frame_latency {
            window.desired_maximum_frame_latency = frame_latency;
        }
    }
}

fn active_level<R: ReplaySource>(player: &Player<R>) -> Option<u8> {
    let world = player.observation()?.world.as_ref()?;
    let name = &world.level.as_ref()?.name;
    let level = name.strip_prefix("Level_")?.parse().ok()?;
    let shared = player.presentation_scene()?;
    let scene = shared.borrow();
    scene
        .resources
        .keys()
        .any(|key| key.eq_ignore_ascii_case(name))
        .then_some(level)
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
    let g = &mut *g;
    g.view
        .set_anisotropic_filtering(g.anisotropic_filtering, &mut images);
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
    let level = if g.fit_guest_viewport {
        active_level(p).unwrap_or(p.level)
    } else {
        p.level
    };
    let shared = p.presentation_scene();
    let scene = shared.as_ref().map(|shared| shared.borrow());
    let scene_objects = &mut g.scene_objects;
    if let Some(scene) = &scene {
        scene_objects.refresh(scene, g.revision, level);
    }
    let live = scene
        .as_deref()
        .filter(|_| g.fit_guest_viewport || scene_objects.runtime);
    g.live_view = live.is_some();
    let generation = scene::SceneGeneration {
        revision: g.revision,
        level,
        live: g.live_view,
    };
    if let Some(scene) = live {
        g.view.sync_live(
            generation,
            scene,
            &scene_objects.entities,
            &mut scene_objects.skies,
            &mut commands,
            &mut meshes,
            &mut materials,
            &mut images,
        );
    } else {
        let preview = {
            let name = format!("Level_{level:02}");
            p.pack.resource(&name).ok().map(|source| (name, source))
        };
        let preview_objects = preview.iter().flat_map(|(name, source)| {
            source.entities.iter().filter_map(|(&id, entity)| {
                Some(VisualObject {
                    id,
                    resource: std::borrow::Cow::Borrowed(name.as_str()),
                    source,
                    mesh: Some(entity.current_mesh?),
                    matrix: entity.world_matrix,
                    hidden: source.hidden(id),
                    generated: None,
                    state: Default::default(),
                })
            })
        });
        g.view.sync(
            generation,
            preview_objects,
            None,
            &mut commands,
            &mut meshes,
            &mut materials,
            &mut images,
        );
    }
    let balls = p.pack.resource("Balls").ok();
    g.view.sync_ghost_ball(
        g.ghost_ball.as_ref(),
        balls.as_ref(),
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
    mut view_camera: Query<
        (
            Option<&mut Camera>,
            &mut Transform,
            &mut Projection,
            Option<&mut Msaa>,
        ),
        With<ViewCamera>,
    >,
    mut images: ResMut<Assets<Image>>,
    device: Option<Res<RenderDevice>>,
) {
    let _span = trace.as_deref().and_then(|t| t.span("camera"));
    let Ok(window) = window.single() else {
        return;
    };
    let Ok((mut view_cam, mut transform, mut projection, mut view_msaa)) = view_camera.single_mut()
    else {
        return;
    };
    let target_msaa = g.effective_msaa();
    if let Some(msaa) = view_msaa.as_deref_mut()
        && *msaa != target_msaa
    {
        *msaa = target_msaa;
    }
    if g.fit_guest_viewport && g.target.is_none() {
        let pw = window.physical_width();
        let ph = window.physical_height();
        if pw > 0 && ph > 0 {
            let vp = fit_aspect_viewport(pw, ph, g.guest_size, g.aspect_ratio);
            if let Some(cam) = view_cam.as_deref_mut()
                && !cam.viewport.as_ref().is_some_and(|v| {
                    v.physical_position == vp.physical_position
                        && v.physical_size == vp.physical_size
                })
            {
                cam.viewport = Some(vp.clone());
            }
            if !g.viewport.is_positive() {
                let sf = window.scale_factor().max(1e-3);
                let rect = egui::Rect::from_min_size(
                    egui::pos2(
                        vp.physical_position.x as f32 / sf,
                        vp.physical_position.y as f32 / sf,
                    ),
                    egui::vec2(
                        vp.physical_size.x as f32 / sf,
                        vp.physical_size.y as f32 / sf,
                    ),
                );
                let overlay = ui::fit_rect(rect, g.guest_size, sf);
                g.set_viewports(rect, overlay, sf);
            }
        }
    }
    let rect = g.viewport;
    if rect.is_positive() {
        if let Some(target) = g.target.as_ref() {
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
            // Check size read-only first so `Assets::get_mut` does not emit
            // `AssetEvent::Modified` and force GPU image re-preparation every frame.
            if images
                .get(target)
                .is_some_and(|image| image.texture_descriptor.size != size)
                && let Some(mut image) = images.get_mut(target)
            {
                image.resize(size);
            }
        }
    }
    let cursor = window.cursor_position();
    let over_viewport = !g.fit_guest_viewport
        && !g.pointer_captured
        && cursor.is_some_and(|p| {
            let inner = if rect.width() > 16. && rect.height() > 16. {
                rect.shrink(6.)
            } else {
                rect
            };
            inner.contains(egui::pos2(
                p.x * window.scale_factor() / g.ui_scale,
                p.y * window.scale_factor() / g.ui_scale,
            ))
        });
    if !window.focused
        || g.pointer_dragging_ui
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
    let (view, lens) = if let Some((view, camera)) = authored_view(&g) {
        let lens = camera.map(|camera| {
            let aspect = (rect.width() / rect.height()).max(0.1);
            // Keep Hor+ scaling on wider aspect ratios so widescreen expands
            // the horizontal view instead of cropping vertically.
            let fov_aspect = if g.fit_guest_viewport {
                let base = (g.guest_size[0] / g.guest_size[1].max(1.)).max(0.1);
                aspect.min(base)
            } else {
                aspect
            };
            let fov = 2. * ((camera.horizontal_fov * 0.5).tan() / fov_aspect).atan();
            let near = camera.near.max(0.01);
            (fov, near, camera.far.max(near + 1.))
        });
        (view, lens)
    } else {
        let (sy, cy) = g.yaw.sin_cos();
        let (sp, cp) = g.pitch.sin_cos();
        let view =
            Transform::from_translation(g.center + Vec3::new(sy * cp, sp, cy * cp) * g.distance)
                .looking_at(g.center, Vec3::Y);
        (view, None)
    };
    transform.set_if_neq(view);
    // Returning to the editor camera also restores its lens.
    let lens = lens.unwrap_or((std::f32::consts::FRAC_PI_4, 0.1, 10_000.));
    if matches!(&*projection, Projection::Perspective(p) if (p.fov, p.near, p.far) != lens)
        && let Projection::Perspective(p) = &mut *projection
    {
        (p.fov, p.near, p.far) = lens;
    }
    g.view_clip_from_world = if rect.is_positive() {
        let aspect = (rect.width() / rect.height()).max(0.1);
        let proj = Mat4::perspective_rh(lens.0, aspect, lens.1, lens.2);
        Some(proj * view.to_matrix().inverse())
    } else {
        None
    };
}
fn authored_view<R: ReplaySource>(
    g: &Gui<R>,
) -> Option<(Transform, Option<ballance_host::assets::appearance::Camera>)> {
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
mod tests;
