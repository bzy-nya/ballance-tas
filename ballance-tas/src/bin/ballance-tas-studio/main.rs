//! TAS Studio panels and recording document lifecycle.
mod cli;
mod drop;
mod editor;
mod library;
mod reference;
mod replay;
mod timeline;
mod ui;
mod widgets;

use ballance_tas::{player::Player, tas::Recording};
use ballance_client::gui::{
    self as desktop, DeviceInput, Frontend, LoadedAssets, PlaybackAction, WindowOptions, egui,
};
pub use ballance_client::gui::Options as DesktopOptions;
use ballance_core::{
    Error, Result, SimulationConfig, resources::ResourcePack, runtime::GameplayRuntime,
};
use desktop::{ButtonInput, KeyCode, RenderAdapterInfo};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

type Gui = desktop::Gui<Recording>;
type DesktopPlayer = ballance_client::player::Player<Recording>;

#[derive(Default)]
pub struct Options {
    pub desktop: DesktopOptions,
    pub level: Option<u8>,
    pub autoplay: bool,
    pub gameplay_runtime: GameplayRuntime,
    pub tas: Option<PathBuf>,
    pub reference: Option<PathBuf>,
    pub reference_offset_ms: f64,
    /// Rebuild and pause at this input frame before taking the screenshot.
    pub screenshot_frame: Option<usize>,
}

fn main() {
    match cli::options() {
        Ok(Some(options)) => run(options),
        Ok(None) => (),
        Err(error) => {
            eprintln!("{error}\n{}", cli::USAGE);
            std::process::exit(2);
        }
    }
}

pub fn run(options: Options) {
    let startup_tas = options.tas.clone();
    let startup_ref = options.reference.clone();
    let mut workspace = Workspace {
        startup_movie: options.tas,
        startup_reference: options.reference,
        startup_reference_offset_ms: options.reference_offset_ms,
        initial_level: options.level,
        autoplay: options.autoplay,
        gameplay_runtime: options.gameplay_runtime,
        screenshot_frame: options.screenshot_frame,
        saved_volume: 0.7,
        show_contacts_3d: true,
        ..Default::default()
    };
    if let Some(storage) = library::default_storage_path() {
        workspace.library.load_persisted(storage);
    }
    if let Some(path) = startup_tas.as_deref() {
        workspace.library.preload_directory_of(path);
    }
    if let Some(path) = startup_ref.as_deref() {
        workspace.library.preload_directory_of(path);
    }
    desktop::run_app(
        options.desktop,
        WindowOptions {
            title: "Ballance TAS",
            icon_png: include_bytes!("../../../../assets/desktop/icons/ballance-tas-gui.png"),
            fit_guest_viewport: false,
            confirm_close: true,
        },
        workspace,
    );
}

#[derive(Clone)]
struct CustomLevel {
    name: String,
    path: PathBuf,
    canonical_dir: Option<PathBuf>,
    slot: u8,
}

struct PendingReloadMovie {
    movie: Recording,
    path: Option<PathBuf>,
    dirty: bool,
}

const SPEED_PRESETS: [f64; 8] = [0.1, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0];
const STEP_REPEAT_DELAY: Duration = Duration::from_millis(280);
const STEP_REPEAT_INTERVAL: Duration = Duration::from_millis(45);
/// Avoid 1-frame `Updating…` / `Seeking…` status flashes and Input panel dimming on fast steps.
const BUSY_INDICATOR_DELAY: Duration = Duration::from_millis(120);

struct StepRepeat {
    key: KeyCode,
    next_at: std::time::Instant,
}

#[derive(Default)]
struct Workspace {
    startup_movie: Option<PathBuf>,
    startup_reference: Option<PathBuf>,
    startup_reference_offset_ms: f64,
    initial_level: Option<u8>,
    loaded_level: Option<u8>,
    custom_levels: Vec<CustomLevel>,
    active_custom_level: Option<usize>,
    pending_custom_level: Option<usize>,
    pending_reload_movie: Option<PendingReloadMovie>,
    autoplay: bool,
    gameplay_runtime: GameplayRuntime,
    screenshot_frame: Option<usize>,
    library: library::Library,
    library_filter: String,
    filter_current_level: bool,
    current_movie_canonical: Option<PathBuf>,
    saved_volume: f32,
    show_contacts_3d: bool,
    scan_pack: Option<ResourcePack>,
    scan_config: Option<SimulationConfig>,
    scanner: timeline::MarkerScanner,
    reference: reference::ReferenceTrack,
    editor: editor::Editor,
    timeline: timeline::Timeline,
    hovered_preview: Option<(Vec<PathBuf>, Vec<drop::ClassifiedFile>)>,
    step_repeat: Option<StepRepeat>,
    busy_since: Option<std::time::Instant>,
}

enum Action {
    AddCustomLevel,
    SelectCustomLevel(usize),
    RemoveCustomLevel(usize),
    ImportLibraryFolder,
    ImportLibraryFiles,
    RemoveLibraryFolder(usize),
    RemoveLibraryFile(PathBuf),
    Movie,
    NewMovie,
    SaveMovie { save_as: bool },
    PickReference,
    SetReference(PathBuf),
    ClearReference,
    SetReferenceOffsetMs(f64),
    AlignReferenceOffset,
    SetKeyCapture(bool),
    Speed(f64),
    Edit(editor::Edit),
    Open(PathBuf),
    Playback(PlaybackAction),
}

impl Frontend<Recording> for Workspace {
    fn start(&mut self, g: &mut Gui) {
        if self.saved_volume <= 0. {
            self.saved_volume = g.volume.max(0.7);
        }
        let level = self.initial_level.unwrap_or(1);
        self.load_assets_for_level(g, level);
    }

    fn assets_loaded(&mut self, g: &mut Gui, assets: LoadedAssets) -> Result<()> {
        let pack = Player::prepare_replay_pack(assets.pack.clone())?;
        let config = assets.config.clone();
        let runtime = self.gameplay_runtime;
        self.scan_pack = Some(pack.clone());
        self.scan_config = Some(config.clone());
        g.start_replay_worker(Box::new(move |channel| {
            let player = Player::new(pack, config).with_gameplay_runtime(runtime);
            replay::run(player, channel);
        }))?;
        let mut level = self.loaded_level.or(self.initial_level).unwrap_or(1);
        if let Some(custom_idx) = self.pending_custom_level.take() {
            if let Some(slot) =
                (1..=13).find(|lvl| assets.pack.resource(&format!("Level_{lvl:02}")).is_ok())
            {
                level = slot;
                if let Some(entry) = self.custom_levels.get_mut(custom_idx) {
                    entry.slot = slot;
                }
            }
            self.active_custom_level = Some(custom_idx);
            self.loaded_level = Some(level);
        }
        let prev_speed = g.player.as_ref().map(|p| p.speed);
        g.install_assets(assets, level);
        if let Some(speed) = prev_speed
            && (speed - 1.0).abs() > 1e-6
        {
            let _ = g.replay_speed(speed);
        }
        if let Some(reload) = self.pending_reload_movie.take() {
            self.install_opened_movie(g, reload.movie, reload.path, Some(level), reload.dirty)?;
            if let Some(ref_path) = self.startup_reference.take() {
                self.open_reference(g, ref_path)?;
                if self.startup_reference_offset_ms != 0.0 {
                    self.reference
                        .set_offset_ms(self.startup_reference_offset_ms);
                    self.startup_reference_offset_ms = 0.0;
                    self.sync_ghost_ball(g);
                }
            } else {
                self.rescan_reference(g);
            }
            return Ok(());
        }
        if let Some(path) = self.startup_movie.take() {
            self.open_movie(g, path)?;
        }
        if let Some(ref_path) = self.startup_reference.take() {
            self.open_reference(g, ref_path)?;
            if self.startup_reference_offset_ms != 0.0 {
                self.reference
                    .set_offset_ms(self.startup_reference_offset_ms);
                self.startup_reference_offset_ms = 0.0;
                self.sync_ghost_ball(g);
            }
        } else if self.reference.is_active() {
            self.rescan_reference(g);
        }
        if self.autoplay && g.player.as_ref().is_some_and(|p| p.movie.is_some()) {
            g.playback(PlaybackAction::Start)?;
        }
        if let Some(frame) = self.screenshot_frame.take() {
            g.playback(PlaybackAction::Seek(frame))?;
        }
        Ok(())
    }

    fn draw(&mut self, root: &mut egui::Ui, g: &mut Gui, adapter: Option<&RenderAdapterInfo>) {
        if !g.is_loading() && g.error.is_some() {
            self.pending_custom_level = None;
            self.pending_reload_movie = None;
            if let Some(p) = &g.player {
                self.loaded_level = Some(p.level);
            }
        }
        let mut updated = self.scanner.poll(&mut self.timeline);
        updated |= self.reference.poll();
        if updated {
            root.ctx().request_repaint();
        }
        if self.scanner.is_active() || self.reference.is_scanning() {
            root.ctx().request_repaint_after(Duration::from_millis(40));
        }
        self.sync_busy_state(g);
        if self.busy_since.is_some() {
            root.ctx().request_repaint_after(Duration::from_millis(40));
        }
        self.sync_ghost_ball(g);
        let mut actions = Vec::new();
        ui::draw_studio_panels(root, g, self, adapter, &mut actions);
        if !actions.is_empty() {
            root.ctx().request_repaint();
        }
        for action in actions {
            if let Err(error) = self.apply(g, action) {
                g.error = Some(error.to_string());
            }
        }
        self.sync_ghost_ball(g);
        self.sync_hovered_files(g);
        if self.hovered_preview.is_some() {
            ui::draw_drop_overlay(root, g, self);
        }
    }

    fn draw_viewport(&mut self, root: &mut egui::Ui, g: &mut Gui) {
        ui::draw_viewport_hud(root, g, self);
    }

    fn tick(&mut self, g: &mut Gui, input: DeviceInput<'_>) -> Result<()> {
        self.scanner.poll(&mut self.timeline);
        self.reference.poll();
        self.sync_ghost_ball(g);
        if input.focused {
            self.shortcut(g, input.keys)?;
        } else {
            self.step_repeat = None;
        }
        self.sync_busy_state(g);
        Ok(())
    }

    fn replay_events(&mut self, cursor: usize, events: &[ballance_core::observation::GameEvent]) {
        self.timeline.observe(cursor, events);
    }

    fn files_dropped(&mut self, g: &mut Gui, paths: Vec<PathBuf>, shift_held: bool) -> Result<()> {
        self.hovered_preview = None;
        self.handle_dropped_files(g, paths, shift_held)
    }

    fn confirm_close(&mut self, g: &mut Gui) -> Result<bool> {
        self.confirm_movie_change(g)
    }
}

impl Workspace {
    pub(crate) fn selected_custom_level(&self) -> Option<usize> {
        self.pending_custom_level.or(self.active_custom_level)
    }

    pub(crate) fn selected_stock_level(&self, fallback: u8) -> u8 {
        self.loaded_level.unwrap_or(fallback)
    }

    fn active_level_label(&self, level: u8) -> String {
        if let Some(idx) = self.selected_custom_level()
            && let Some(custom) = self.custom_levels.get(idx)
        {
            return custom.name.clone();
        }
        format!("Level {:02}", self.selected_stock_level(level))
    }

    fn sync_busy_state(&mut self, g: &Gui) {
        let transient_busy = g.player.as_ref().is_some_and(|p| {
            p.error.is_none() && !p.starting && (p.transport_pending || p.seek_target.is_some())
        });
        if transient_busy {
            self.busy_since.get_or_insert_with(std::time::Instant::now);
        } else {
            self.busy_since = None;
        }
    }

    fn show_transient_busy(&self, p: &DesktopPlayer) -> bool {
        (p.transport_pending || p.seek_target.is_some())
            && self
                .busy_since
                .is_some_and(|since| since.elapsed() >= BUSY_INDICATOR_DELAY)
    }

    fn stash_current_movie_for_reload(&mut self, g: &mut Gui) -> Result<()> {
        self.apply_frame_draft(g)?;
        let dirty = self.editor.is_dirty();
        self.pending_reload_movie = g
            .player
            .as_ref()
            .and_then(|p| p.movie.clone())
            .map(|movie| PendingReloadMovie {
                movie,
                path: g.movie_path.clone(),
                dirty,
            });
        Ok(())
    }

    fn load_assets_for_level(&mut self, g: &mut Gui, level: u8) {
        let keep_scene = g.player.is_some();
        if g.player.as_ref().is_some_and(|p| p.playing) {
            let _ = g.playback(PlaybackAction::Pause);
        }
        self.scanner.cancel();
        self.reference.cancel_scan();
        if !keep_scene {
            g.ghost_ball = None;
            self.scan_pack = None;
            self.scan_config = None;
        }
        self.active_custom_level = None;
        self.pending_custom_level = None;
        self.loaded_level = Some(level);
        let root = g.options.assets.clone();
        let runtime = self.gameplay_runtime;
        g.load_assets_with(keep_scene, move || {
            ballance_tas::environment::load_for_runtime(&root, b"..", level, runtime)
        });
    }

    fn load_custom_level(&mut self, g: &mut Gui, index: usize) {
        let Some(entry) = self.custom_levels.get(index).cloned() else {
            return;
        };
        let _ = self.stash_current_movie_for_reload(g);
        let keep_scene = g.player.is_some();
        if g.player.as_ref().is_some_and(|p| p.playing) {
            let _ = g.playback(PlaybackAction::Pause);
        }
        self.scanner.cancel();
        self.reference.cancel_scan();
        if !keep_scene {
            g.ghost_ball = None;
            self.scan_pack = None;
            self.scan_config = None;
        }
        self.pending_custom_level = Some(index);
        self.timeline.reset_markers();
        let root = g.options.assets.clone();
        let runtime = self.gameplay_runtime;
        let path = entry.path;
        g.load_assets_with(keep_scene, move || {
            let (pack, config, _slot) =
                ballance_tas::environment::load_custom_level_for_runtime(&root, b"..", &path, runtime)?;
            Ok((pack, config))
        });
    }

    fn rescan_reference(&mut self, g: &Gui) {
        let (Some(pack), Some(config), Some(player)) =
            (&self.scan_pack, &self.scan_config, &g.player)
        else {
            return;
        };
        if self.reference.is_active() {
            self.reference.rescan(
                pack.clone(),
                config.clone(),
                self.gameplay_runtime,
                player.level,
            );
        }
    }

    fn open_reference(&mut self, g: &mut Gui, path: PathBuf) -> Result<()> {
        let movie = Self::read_and_decode_movie(&path)?;
        self.library.preload_directory_of(&path);
        self.reference.set_recording(path, movie);
        self.rescan_reference(g);
        self.sync_ghost_ball(g);
        Ok(())
    }

    pub(crate) fn current_ref_sample(&self, g: &Gui) -> Option<reference::RefSample> {
        if !self.reference.is_active() {
            return None;
        }
        let p = g.player.as_ref()?;
        let displayed = self.timeline.displayed_frame(p.presented_cursor());
        let time_ms = self.timeline.active_ms_or_estimate(displayed)?;
        self.reference.sample_at_time(time_ms)
    }

    fn sync_ghost_ball(&self, g: &mut Gui) {
        g.ghost_ball = self
            .current_ref_sample(g)
            .map(|sample| sample.to_ghost_ball(self.reference.alpha));
    }

    pub(crate) fn start_marker_scan(&mut self, g: &Gui) {
        let (Some(pack), Some(config), Some(player)) =
            (&self.scan_pack, &self.scan_config, &g.player)
        else {
            return;
        };
        let Some(movie) = player.movie.clone() else {
            self.scanner.cancel();
            return;
        };
        self.scanner.start(
            pack.clone(),
            config.clone(),
            self.gameplay_runtime,
            player.level,
            movie,
        );
    }

    fn needs_level_pack_reload(&self, target_level: u8) -> bool {
        self.active_custom_level.is_some()
            || (self.gameplay_runtime == GameplayRuntime::Rules
                && self
                    .loaded_level
                    .is_some_and(|loaded| loaded != target_level))
    }

    fn is_active_library_entry(&self, g: &Gui, entry: &library::LibraryEntry) -> bool {
        if g.movie_path.as_ref() == Some(&entry.path) {
            return true;
        }
        if let (Some(current), Some(candidate)) = (
            self.current_movie_canonical.as_ref(),
            entry.canonical.as_ref(),
        ) {
            return current == candidate;
        }
        false
    }

    fn shortcut(&mut self, g: &mut Gui, keys: &ButtonInput<KeyCode>) -> Result<()> {
        let cmd_or_ctrl = keys.pressed(KeyCode::SuperLeft)
            || keys.pressed(KeyCode::SuperRight)
            || keys.pressed(KeyCode::ControlLeft)
            || keys.pressed(KeyCode::ControlRight);
        let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
        let alt = keys.pressed(KeyCode::AltLeft) || keys.pressed(KeyCode::AltRight);
        if cmd_or_ctrl {
            self.step_repeat = None;
            if keys.just_pressed(KeyCode::KeyS)
                && g.player.as_ref().is_some_and(|p| p.movie.is_some())
            {
                self.save_movie(g, shift)?;
            }
            return Ok(());
        }

        let key_capture = self.editor.key_capture;
        let is_playing = g.player.as_ref().is_some_and(|p| p.playing);
        let frame_count = g
            .player
            .as_ref()
            .and_then(|p| p.movie.as_ref())
            .map_or(0, |movie| movie.frames().len());
        let has_movie = frame_count != 0;
        let cursor = g
            .player
            .as_ref()
            .map_or(0, |p| p.seek_target.unwrap_or(p.cursor));

        // Camera & audio toggles (never collide with Ballance's 9 game keys).
        if keys.just_pressed(KeyCode::Digit1) {
            g.game_camera = true;
            return Ok(());
        }
        if keys.just_pressed(KeyCode::Digit2) {
            g.game_camera = false;
            g.follow = true;
            return Ok(());
        }
        if keys.just_pressed(KeyCode::Digit3) {
            g.game_camera = false;
            g.follow = false;
            return Ok(());
        }
        if keys.just_pressed(KeyCode::KeyM) {
            if g.volume <= 0.001 {
                g.volume = self.saved_volume.max(0.5);
            } else {
                self.saved_volume = g.volume;
                g.volume = 0.0;
            }
            return Ok(());
        }

        // Playback speed ladder: `-` slower, `=`/`+` faster, `0`/`Backspace` reset to 1.0x.
        if let Some(speed) = g.player.as_ref().map(|p| p.speed) {
            if keys.just_pressed(KeyCode::Minus) || keys.just_pressed(KeyCode::NumpadSubtract) {
                let next = SPEED_PRESETS
                    .iter()
                    .copied()
                    .rev()
                    .find(|&preset| preset < speed - 1e-4)
                    .unwrap_or(SPEED_PRESETS[0]);
                g.replay_speed(next)?;
                return Ok(());
            }
            if keys.just_pressed(KeyCode::Equal) || keys.just_pressed(KeyCode::NumpadAdd) {
                let next = SPEED_PRESETS
                    .iter()
                    .copied()
                    .find(|&preset| preset > speed + 1e-4)
                    .unwrap_or(*SPEED_PRESETS.last().unwrap());
                g.replay_speed(next)?;
                return Ok(());
            }
            if keys.just_pressed(KeyCode::Digit0)
                || keys.just_pressed(KeyCode::Numpad0)
                || (!key_capture && keys.just_pressed(KeyCode::Backspace))
            {
                g.replay_speed(1.0)?;
                return Ok(());
            }
        }

        // Frame stepping with smooth hold-to-repeat:
        //   Normal:   ArrowRight / . / F7 (+1f), ArrowLeft / , (-1f)
        //   Shift:    +/-10f (when Key Capture is off)
        //   Alt/Opt:  +/-60f
        let forward_keys: &[KeyCode] = if key_capture {
            &[KeyCode::Period, KeyCode::F7]
        } else {
            &[KeyCode::ArrowRight, KeyCode::Period, KeyCode::F7]
        };
        let backward_keys: &[KeyCode] = if key_capture {
            &[KeyCode::Comma]
        } else {
            &[KeyCode::ArrowLeft, KeyCode::Comma]
        };
        let step_dir = if let Some(&key) = forward_keys.iter().find(|&&k| keys.just_pressed(k)) {
            self.step_repeat = Some(StepRepeat {
                key,
                next_at: std::time::Instant::now() + STEP_REPEAT_DELAY,
            });
            Some(1i8)
        } else if let Some(&key) = backward_keys.iter().find(|&&k| keys.just_pressed(k)) {
            self.step_repeat = Some(StepRepeat {
                key,
                next_at: std::time::Instant::now() + STEP_REPEAT_DELAY,
            });
            Some(-1i8)
        } else if let Some(repeat) = &mut self.step_repeat {
            let valid_key = forward_keys.contains(&repeat.key) || backward_keys.contains(&repeat.key);
            if !valid_key || !keys.pressed(repeat.key) {
                self.step_repeat = None;
                None
            } else if std::time::Instant::now() >= repeat.next_at {
                repeat.next_at = std::time::Instant::now() + STEP_REPEAT_INTERVAL;
                if forward_keys.contains(&repeat.key) {
                    Some(1i8)
                } else {
                    Some(-1i8)
                }
            } else {
                None
            }
        } else {
            None
        };

        if let Some(dir) = step_dir {
            if has_movie {
                let delta = if alt {
                    60
                } else if !key_capture && shift {
                    10
                } else {
                    1
                };
                if dir > 0 {
                    if cursor < frame_count {
                        if delta == 1 {
                            self.playback(g, PlaybackAction::Step)?;
                        } else {
                            self.playback(
                                g,
                                PlaybackAction::Seek(cursor.saturating_add(delta).min(frame_count)),
                            )?;
                        }
                    }
                } else if cursor > 0 {
                    self.playback(g, PlaybackAction::Seek(cursor.saturating_sub(delta)))?;
                }
            }
            return Ok(());
        }

        let toggle_play = keys.just_pressed(KeyCode::KeyK)
            || keys.just_pressed(KeyCode::F5)
            || (!key_capture && has_movie && keys.just_pressed(KeyCode::Space));
        let action = if toggle_play && has_movie {
            Some(if is_playing {
                PlaybackAction::Pause
            } else {
                PlaybackAction::Start
            })
        } else if keys.just_pressed(KeyCode::F6) {
            Some(PlaybackAction::Pause)
        } else if keys.just_pressed(KeyCode::BracketLeft) && has_movie {
            self.timeline
                .prev_checkpoint(cursor)
                .map(PlaybackAction::Seek)
        } else if keys.just_pressed(KeyCode::BracketRight) && has_movie {
            self.timeline
                .next_checkpoint(cursor)
                .map(PlaybackAction::Seek)
        } else if keys.just_pressed(KeyCode::KeyR) && has_movie {
            if !key_capture && shift {
                Some(PlaybackAction::Restart)
            } else {
                Some(PlaybackAction::Seek(0))
            }
        } else if keys.just_pressed(KeyCode::Home) {
            Some(PlaybackAction::Home)
        } else {
            None
        };
        if let Some(action) = action {
            self.playback(g, action)?;
        } else if let Some(player) = &g.player {
            self.editor.capture_keys(player, keys);
        }
        Ok(())
    }

    fn playback(&mut self, g: &mut Gui, action: PlaybackAction) -> Result<()> {
        if !matches!(action, PlaybackAction::Pause | PlaybackAction::Home) {
            self.apply_frame_draft(g)?;
        }
        if let PlaybackAction::Level(level) = action {
            self.timeline.reset_markers();
            if self.needs_level_pack_reload(level) {
                self.stash_current_movie_for_reload(g)?;
                self.load_assets_for_level(g, level);
                return Ok(());
            }
        }
        if matches!(action, PlaybackAction::Step)
            && let Some(p) = &g.player
            && let Some(movie) = &p.movie
        {
            let count = movie.frames().len();
            if let Some(target) = p.seek_target {
                let next = target.saturating_add(1).min(count);
                return if next == target {
                    Ok(())
                } else {
                    g.playback(PlaybackAction::Seek(next))
                };
            }
            if p.cursor >= count {
                return Ok(());
            }
        }
        g.playback(action)?;
        if matches!(action, PlaybackAction::Level(_)) {
            self.start_marker_scan(g);
            self.rescan_reference(g);
        }
        Ok(())
    }

    fn apply(&mut self, g: &mut Gui, action: Action) -> Result<()> {
        match action {
            Action::AddCustomLevel => {
                let mut dialog = rfd::FileDialog::new();
                #[cfg(feature = "virtools")]
                {
                    dialog = dialog.add_filter("Ballance Level", &["pack", "nmo"]);
                }
                #[cfg(not(feature = "virtools"))]
                {
                    dialog = dialog.add_filter("Ballance Level Pack", &["pack"]);
                }
                if let Some(path) = dialog.pick_file() {
                    let index = self.register_custom_level(path);
                    self.load_custom_level(g, index);
                }
            }
            Action::SelectCustomLevel(index) => {
                self.load_custom_level(g, index);
            }
            Action::RemoveCustomLevel(index) => {
                if index < self.custom_levels.len() {
                    let was_active = self.active_custom_level == Some(index);
                    let was_pending = self.pending_custom_level == Some(index);
                    self.custom_levels.remove(index);
                    let adjust = |slot: Option<usize>| match slot {
                        Some(active) if active == index => None,
                        Some(active) if active > index => Some(active - 1),
                        other => other,
                    };
                    self.active_custom_level = adjust(self.active_custom_level);
                    self.pending_custom_level = adjust(self.pending_custom_level);
                    if was_active || was_pending {
                        let fallback = self.loaded_level.unwrap_or(1);
                        self.stash_current_movie_for_reload(g)?;
                        self.load_assets_for_level(g, fallback);
                    }
                }
            }
            Action::Movie => {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Ballance TAS", &["tas"])
                    .pick_file()
                {
                    self.open_movie(g, path)?;
                }
            }
            Action::NewMovie => self.new_movie(g)?,
            Action::SaveMovie { save_as } => {
                self.save_movie(g, save_as)?;
            }
            Action::PickReference => {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Ballance TAS", &["tas"])
                    .pick_file()
                {
                    self.open_reference(g, path)?;
                }
            }
            Action::SetReference(path) => {
                self.open_reference(g, path)?;
            }
            Action::ClearReference => {
                self.reference.clear();
                g.ghost_ball = None;
            }
            Action::SetReferenceOffsetMs(offset_ms) => {
                self.reference.set_offset_ms(offset_ms);
            }
            Action::AlignReferenceOffset => {
                if let Some(p) = &g.player
                    && let Some(ball) = p.observation().and_then(|o| o.ball.as_ref())
                {
                    let displayed = self.timeline.displayed_frame(p.presented_cursor());
                    if let Some(active_ms) = self.timeline.active_ms_or_estimate(displayed)
                        && let Some(offset_ms) = self
                            .reference
                            .align_offset_to_position(active_ms, ball.position)
                    {
                        self.reference.set_offset_ms(offset_ms);
                    }
                }
            }
            Action::SetKeyCapture(enabled) => {
                if enabled && g.player.as_ref().is_some_and(|p| p.playing) {
                    g.playback(PlaybackAction::Pause)?;
                }
                self.editor.key_capture = enabled;
            }
            Action::ImportLibraryFolder => {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    self.library.import_folder(dir);
                }
            }
            Action::ImportLibraryFiles => {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("Ballance TAS", &["tas"])
                    .pick_files()
                {
                    self.library.import_files(files);
                }
            }
            Action::RemoveLibraryFolder(index) => self.library.remove_folder(index),
            Action::RemoveLibraryFile(path) => self.library.remove_file(&path),
            Action::Speed(speed) => g.replay_speed(speed)?,
            Action::Edit(edit) => self.edit_movie(g, edit)?,
            Action::Open(path) => self.open_movie(g, path)?,
            Action::Playback(action) => self.playback(g, action)?,
        }
        g.error = None;
        Ok(())
    }

    fn register_custom_level(&mut self, path: PathBuf) -> usize {
        let canonical = std::fs::canonicalize(&path).ok();
        let existing = self.custom_levels.iter().position(|c| {
            c.path == path
                || canonical
                    .as_ref()
                    .is_some_and(|cand| std::fs::canonicalize(&c.path).ok().as_ref() == Some(cand))
        });
        if let Some(idx) = existing {
            return idx;
        }
        let name = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let canonical_dir = path
            .parent()
            .and_then(|dir| std::fs::canonicalize(dir).ok());
        self.custom_levels.push(CustomLevel {
            name,
            path,
            canonical_dir,
            slot: 1,
        });
        self.custom_levels.len() - 1
    }

    fn sync_hovered_files(&mut self, g: &Gui) {
        let hovered = g.hovered_files();
        if hovered.is_empty() {
            self.hovered_preview = None;
            return;
        }
        if self
            .hovered_preview
            .as_ref()
            .is_some_and(|(paths, _)| paths.as_slice() == hovered)
        {
            return;
        }
        let classified = drop::classify_paths(hovered);
        self.hovered_preview = Some((hovered.to_vec(), classified));
    }

    fn handle_dropped_files(
        &mut self,
        g: &mut Gui,
        paths: Vec<PathBuf>,
        shift_held: bool,
    ) -> Result<()> {
        // Any dropped folder is automatically imported/preloaded into Library.
        let mut dropped_any_dir = false;
        for path in &paths {
            if path.is_dir() {
                dropped_any_dir = true;
                self.library.import_folder(path.clone());
            }
        }
        let classified = drop::classify_paths(&paths);
        let mut plan =
            drop::plan_drop(&classified, self.gameplay_runtime, shift_held).map_err(Error)?;
        // When dropping a folder containing multiple .tas files, preload them all
        // into Library and open the first one without arbitrarily assigning #2 as Ref.
        if dropped_any_dir && plan.movie.is_some() && plan.reference.is_some() {
            plan.reference = None;
        }

        if g.player.is_none() {
            if let Some(movie_path) = plan.movie {
                self.library.preload_directory_of(&movie_path);
                self.startup_movie = Some(movie_path);
            }
            if let Some(ref_path) = plan.reference {
                self.library.preload_directory_of(&ref_path);
                self.startup_reference = Some(ref_path);
            }
            if let Some(level_path) = plan.level {
                let index = self.register_custom_level(level_path);
                self.load_custom_level(g, index);
            }
            g.error = None;
            return Ok(());
        }

        if let Some(level_path) = plan.level {
            let pending_movie = if let Some(movie_path) = plan.movie {
                if !self.confirm_movie_change(g)? {
                    return Ok(());
                }
                let movie = Self::read_and_decode_movie(&movie_path)?;
                self.library.preload_directory_of(&movie_path);
                Some(PendingReloadMovie {
                    movie,
                    path: Some(movie_path),
                    dirty: false,
                })
            } else {
                None
            };
            let index = self.register_custom_level(level_path);
            self.load_custom_level(g, index);
            if let Some(movie) = pending_movie {
                self.pending_reload_movie = Some(movie);
            }
            if let Some(ref_path) = plan.reference {
                self.library.preload_directory_of(&ref_path);
                self.startup_reference = Some(ref_path);
            }
            g.error = None;
            return Ok(());
        }

        if let Some(movie_path) = plan.movie {
            self.open_movie(g, movie_path)?;
            if let Some(ref_path) = plan.reference {
                if self.pending_reload_movie.is_some() {
                    self.library.preload_directory_of(&ref_path);
                    self.startup_reference = Some(ref_path);
                } else {
                    self.open_reference(g, ref_path)?;
                }
            }
        } else if let Some(ref_path) = plan.reference {
            self.open_reference(g, ref_path)?;
        }
        g.error = None;
        Ok(())
    }

    fn read_and_decode_movie(path: &Path) -> Result<Recording> {
        use std::io::Read;
        let limit = ballance_tas::tas::MAX_RECORD_BYTES + 65_536;
        let file = std::fs::File::open(path).map_err(|e| Error(e.to_string()))?;
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Error(e.to_string()))?;
        if bytes.len() > limit {
            return Err(Error(
                "File exceeds the supported TAS recording size".into(),
            ));
        }
        Recording::decode(&bytes)
    }

    fn open_movie(&mut self, g: &mut Gui, path: PathBuf) -> Result<()> {
        if !self.confirm_movie_change(g)? {
            return Ok(());
        }
        let movie = Self::read_and_decode_movie(&path)?;
        self.library.preload_directory_of(&path);
        self.install_opened_movie(g, movie, Some(path), None, false)
    }

    fn install_opened_movie(
        &mut self,
        g: &mut Gui,
        movie: Recording,
        path: Option<PathBuf>,
        level: Option<u8>,
        dirty: bool,
    ) -> Result<()> {
        let frames = movie.frames().to_vec();
        g.open_recording(movie, level)?;
        self.current_movie_canonical = path.as_deref().and_then(|p| std::fs::canonicalize(p).ok());
        g.movie_path = path;
        let key_capture = self.editor.key_capture;
        self.editor = editor::Editor::default();
        self.editor.key_capture = key_capture;
        self.editor.set_dirty(dirty);
        self.timeline = Default::default();
        self.timeline.sync_frames(&frames);
        g.home();
        self.start_marker_scan(g);
        Ok(())
    }
}

#[cfg(test)]
fn test_gui() -> Gui {
    let pack = ResourcePack::empty_native(["test", "Level_01"]);
    let mut g = Gui::empty(DesktopOptions::default());
    let config = ballance_core::SimulationConfig {
        entry_resource: "test".into(),
        ..Default::default()
    };
    g.player = Some(DesktopPlayer::new(pack.clone(), config.clone()));
    g.start_replay_worker(Box::new(move |channel| {
        let mut player = Player::new(pack, config).with_gameplay_runtime(GameplayRuntime::Rules);
        // The small editor fixture has no authored level startup or anchor.
        player.skip_test_startup = true;
        replay::run(player, channel);
    }))
    .unwrap();
    g
}

#[cfg(test)]
fn wait_for_replay(g: &mut Gui) {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        g.poll_replay(|_, _| {});
        let player = g.player.as_ref().unwrap();
        assert!(player.error.is_none(), "{:?}", player.error);
        if !player.transport_pending && !player.starting && player.seek_target.is_none() {
            return;
        }
        assert!(Instant::now() < deadline, "replay command timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opening_or_dropping_directory_preloads_siblings_without_manifest_or_sha() {
        let mut g = test_gui();
        let mut workspace = Workspace::default();
        let directory = tempfile::tempdir().unwrap();
        let movie = Recording::new(vec![ballance_tas::tas::TasFrame {
            delta: ballance_core::physics::DeltaTime::from_hz(120.).unwrap(),
            keys: Default::default(),
        }])
        .unwrap()
        .encode()
        .unwrap();

        let first = directory.path().join("alpha.tas");
        let second = directory.path().join("beta.tas");
        let third = directory.path().join("gamma.tas");
        std::fs::write(&first, &movie).unwrap();
        std::fs::write(&second, &movie).unwrap();
        std::fs::write(&third, &movie).unwrap();

        // Opening any .tas keeps the currently selected level (no manifest/SHA override)
        // and automatically preloads all sibling .tas recordings from its directory.
        g.player.as_mut().unwrap().level = 7;
        workspace.open_movie(&mut g, first.clone()).unwrap();
        assert_eq!(g.player.as_ref().unwrap().level, 7);
        let names: Vec<&str> = workspace
            .library
            .entries()
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, ["alpha.tas", "beta.tas", "gamma.tas"]);

        // Dropping a directory imports all its .tas files into Library and opens the first
        // without arbitrarily assigning the second file as Reference.
        workspace.library.clear();
        workspace
            .files_dropped(&mut g, vec![directory.path().to_path_buf()], false)
            .unwrap();
        wait_for_replay(&mut g);
        assert_eq!(workspace.library.entries().len(), 3);
        assert_eq!(g.movie_path.as_ref(), Some(&first));
        assert!(!workspace.reference.is_active());
    }

    #[test]
    fn dragging_and_dropping_files_auto_recognizes_primary_ref_and_hover_overlay() {
        let mut g = test_gui();
        let mut workspace = Workspace::default();
        let directory = std::env::temp_dir().join(format!(
            "ballance-drop-studio-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();

        let movie_a = Recording::new(vec![ballance_tas::tas::TasFrame {
            delta: ballance_core::physics::DeltaTime::from_hz(120.).unwrap(),
            keys: Default::default(),
        }])
        .unwrap();
        let movie_b = Recording::new(vec![
            ballance_tas::tas::TasFrame {
                delta: ballance_core::physics::DeltaTime::from_hz(120.).unwrap(),
                keys: Default::default(),
            },
            ballance_tas::tas::TasFrame {
                delta: ballance_core::physics::DeltaTime::from_hz(120.).unwrap(),
                keys: Default::default(),
            },
        ])
        .unwrap();

        // Renamed .tas (no .tas extension) must be recognized from its header.
        let renamed_tas = directory.join("mystery_run.dat");
        std::fs::write(&renamed_tas, movie_a.encode().unwrap()).unwrap();
        let ref_tas = directory.join("ref_run.tas");
        std::fs::write(&ref_tas, movie_b.encode().unwrap()).unwrap();
        let notes = directory.join("notes.txt");
        std::fs::write(&notes, b"not a recording").unwrap();

        // Hover overlay previews the auto-detected role (and switches to REF TAS when Shift is held).
        let ctx = egui::Context::default();
        g.set_hovered_files(vec![renamed_tas.clone()]);
        let draw_with_modifiers =
            |modifiers: egui::Modifiers, workspace: &mut Workspace, g: &mut Gui| {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1440., 900.),
                        )),
                        events: vec![egui::Event::ModifiersChanged(modifiers)],
                        ..Default::default()
                    },
                    |ui| workspace.draw(ui, g, None),
                );
                output.textures_delta.clear();
                output
            };
        let has_label = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::Text(text) => text.galley.job.text == label,
                _ => false,
            })
        };
        let output = draw_with_modifiers(egui::Modifiers::NONE, &mut workspace, &mut g);
        assert!(has_label(&output, "Drop to open TAS recording"));
        assert!(has_label(&output, "TAS"));
        assert!(has_label(&output, "mystery_run.dat"));

        let output_shift = draw_with_modifiers(egui::Modifiers::SHIFT, &mut workspace, &mut g);
        assert!(has_label(&output_shift, "Drop to load as Reference ghost"));
        assert!(has_label(&output_shift, "REF TAS"));

        // Dropping the extension-renamed .tas opens it as the primary recording.
        g.set_hovered_files(Vec::new());
        workspace
            .files_dropped(&mut g, vec![renamed_tas.clone()], false)
            .unwrap();
        wait_for_replay(&mut g);
        assert_eq!(g.movie_path.as_ref(), Some(&renamed_tas));
        assert!(!workspace.reference.is_active());

        // Dropping a .tas with Shift held loads it as Reference without replacing the primary movie.
        workspace
            .files_dropped(&mut g, vec![ref_tas.clone()], true)
            .unwrap();
        assert_eq!(g.movie_path.as_ref(), Some(&renamed_tas));
        assert!(workspace.reference.is_active());
        assert_eq!(workspace.reference.name, "ref_run.tas");

        // Dropping two .tas files together opens the first as primary and second as Reference.
        workspace.reference.clear();
        workspace
            .files_dropped(&mut g, vec![ref_tas.clone(), renamed_tas.clone()], false)
            .unwrap();
        wait_for_replay(&mut g);
        assert_eq!(g.movie_path.as_ref(), Some(&ref_tas));
        assert!(workspace.reference.is_active());
        assert_eq!(workspace.reference.name, "mystery_run.dat");

        // Unsupported files return a clear error.
        assert!(workspace.files_dropped(&mut g, vec![notes], false).is_err());

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn ergonomic_shortcuts_control_playback_stepping_speed_camera_and_respect_key_capture() {
        use ballance_core::observation::GameEvent;

        let mut g = test_gui();
        let mut workspace = Workspace::default();
        let frames = vec![
            ballance_tas::tas::TasFrame {
                delta: ballance_core::physics::DeltaTime::from_hz(120.).unwrap(),
                keys: Default::default(),
            };
            100
        ];
        g.open_recording(Recording::new(frames).unwrap(), None)
            .unwrap();
        wait_for_replay(&mut g);

        // Register a checkpoint at frame 40 for `[` / `]` tests.
        workspace.timeline.observe(
            40,
            &[GameEvent {
                name: "OnPostCheckpointReached".into(),
                data: String::new(),
            }],
        );

        let tap = |ws: &mut Workspace, g: &mut Gui, codes: &[KeyCode]| {
            let mut keys = ButtonInput::default();
            for &code in codes {
                keys.press(code);
            }
            ws.shortcut(g, &keys).unwrap();
        };

        // ArrowRight steps +1f, Shift+ArrowRight +10f, Alt+ArrowRight +60f, ArrowLeft -1f.
        tap(&mut workspace, &mut g, &[KeyCode::ArrowRight]);
        wait_for_replay(&mut g);
        assert_eq!(g.player.as_ref().unwrap().cursor, 1);

        tap(&mut workspace, &mut g, &[KeyCode::ShiftLeft, KeyCode::ArrowRight]);
        wait_for_replay(&mut g);
        assert_eq!(g.player.as_ref().unwrap().cursor, 11);

        tap(&mut workspace, &mut g, &[KeyCode::AltLeft, KeyCode::ArrowRight]);
        wait_for_replay(&mut g);
        assert_eq!(g.player.as_ref().unwrap().cursor, 71);

        tap(&mut workspace, &mut g, &[KeyCode::ArrowLeft]);
        wait_for_replay(&mut g);
        assert_eq!(g.player.as_ref().unwrap().cursor, 70);

        // `[` jumps to previous checkpoint (40), `R` jumps to 0, `]` jumps to next checkpoint (40).
        tap(&mut workspace, &mut g, &[KeyCode::BracketLeft]);
        wait_for_replay(&mut g);
        assert_eq!(g.player.as_ref().unwrap().cursor, 40);

        tap(&mut workspace, &mut g, &[KeyCode::KeyR]);
        wait_for_replay(&mut g);
        assert_eq!(g.player.as_ref().unwrap().cursor, 0);

        tap(&mut workspace, &mut g, &[KeyCode::BracketRight]);
        wait_for_replay(&mut g);
        assert_eq!(g.player.as_ref().unwrap().cursor, 40);

        // K toggles Play / Pause even when Key Capture is enabled.
        workspace.apply(&mut g, Action::SetKeyCapture(true)).unwrap();
        // With Key Capture enabled, ArrowRight must NOT step — it edits the frame draft instead.
        tap(&mut workspace, &mut g, &[KeyCode::ArrowRight]);
        assert!(workspace.editor.has_draft());
        assert_eq!(g.player.as_ref().unwrap().cursor, 40);
        workspace.editor.discard_draft();

        // Period still steps forward 1 frame while Key Capture is enabled.
        tap(&mut workspace, &mut g, &[KeyCode::Period]);
        wait_for_replay(&mut g);
        assert_eq!(g.player.as_ref().unwrap().cursor, 41);

        tap(&mut workspace, &mut g, &[KeyCode::KeyK]);
        assert!(g.player.as_ref().unwrap().playing);
        tap(&mut workspace, &mut g, &[KeyCode::KeyK]);
        assert!(!g.player.as_ref().unwrap().playing);

        // Speed ladder: `=` -> 2.0, `-` -> 1.0, `-` -> 0.5, `0` -> 1.0.
        tap(&mut workspace, &mut g, &[KeyCode::Equal]);
        assert!((g.player.as_ref().unwrap().speed - 2.0).abs() < 1e-6);
        tap(&mut workspace, &mut g, &[KeyCode::Minus]);
        assert!((g.player.as_ref().unwrap().speed - 1.0).abs() < 1e-6);
        tap(&mut workspace, &mut g, &[KeyCode::Minus]);
        assert!((g.player.as_ref().unwrap().speed - 0.5).abs() < 1e-6);
        tap(&mut workspace, &mut g, &[KeyCode::Digit0]);
        assert!((g.player.as_ref().unwrap().speed - 1.0).abs() < 1e-6);

        // Mute (`M`) and Camera (`1` / `2` / `3`).
        g.volume = 0.7;
        tap(&mut workspace, &mut g, &[KeyCode::KeyM]);
        assert_eq!(g.volume, 0.0);
        tap(&mut workspace, &mut g, &[KeyCode::KeyM]);
        assert!((g.volume - 0.7).abs() < 1e-6);

        tap(&mut workspace, &mut g, &[KeyCode::Digit3]);
        assert!(!g.game_camera && !g.follow);
        tap(&mut workspace, &mut g, &[KeyCode::Digit2]);
        assert!(!g.game_camera && g.follow);
        tap(&mut workspace, &mut g, &[KeyCode::Digit1]);
        assert!(g.game_camera);
    }

    #[test]
    fn stepping_clamps_at_end_and_level_reload_preserves_dirty_state_and_custom_indices() {
        let mut g = test_gui();
        let mut workspace = Workspace::default();
        workspace.loaded_level = Some(1);
        workspace.gameplay_runtime = GameplayRuntime::Rules;

        workspace.apply(&mut g, Action::NewMovie).unwrap();
        wait_for_replay(&mut g);
        assert!(workspace.editor.has_changes());

        // Step to frame 1 (end of 1-frame movie) and ensure additional Step/ArrowRight does not overshoot.
        workspace
            .apply(&mut g, Action::Playback(PlaybackAction::Step))
            .unwrap();
        wait_for_replay(&mut g);
        assert_eq!(g.player.as_ref().unwrap().cursor, 1);
        workspace
            .apply(&mut g, Action::Playback(PlaybackAction::Step))
            .unwrap();
        assert_eq!(g.player.as_ref().unwrap().seek_target, None);

        // Pressing Play at end rewinds instantaneously to 0 via keyframe cache and starts playing.
        workspace
            .apply(&mut g, Action::Playback(PlaybackAction::Start))
            .unwrap();
        wait_for_replay(&mut g);
        assert_eq!(g.player.as_ref().unwrap().cursor, 0);
        assert!(g.player.as_ref().unwrap().playing);
        workspace
            .apply(&mut g, Action::Playback(PlaybackAction::Pause))
            .unwrap();
        wait_for_replay(&mut g);

        // Switching levels stashes the movie with dirty = true preserved.
        workspace
            .apply(&mut g, Action::Playback(PlaybackAction::Level(2)))
            .unwrap();
        let stashed = workspace
            .pending_reload_movie
            .as_ref()
            .expect("expected stashed reload movie");
        assert!(stashed.dirty, "unsaved dirty state must survive level reload");

        // Removing custom level 0 while custom level 1 is pending shifts pending_custom_level to 0.
        workspace.custom_levels = vec![
            CustomLevel {
                name: "a".into(),
                path: PathBuf::from("a.pack"),
                canonical_dir: None,
                slot: 1,
            },
            CustomLevel {
                name: "b".into(),
                path: PathBuf::from("b.pack"),
                canonical_dir: None,
                slot: 1,
            },
        ];
        workspace.pending_custom_level = Some(1);
        workspace.apply(&mut g, Action::RemoveCustomLevel(0)).unwrap();
        assert_eq!(workspace.pending_custom_level, Some(0));
    }
}
