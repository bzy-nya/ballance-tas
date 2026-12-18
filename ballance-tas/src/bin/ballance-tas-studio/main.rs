//! TAS Studio panels and recording document lifecycle.
mod cli;
mod editor;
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
    workspace.scan_library();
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
struct LibraryEntry {
    path: PathBuf,
    canonical: Option<PathBuf>,
    name: String,
    level: Option<u8>,
    frames: Option<u64>,
    frame_rate: Option<u64>,
    authors: Vec<String>,
}

#[derive(Clone)]
struct CustomLevel {
    name: String,
    path: PathBuf,
    slot: u8,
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
    pending_reload_movie: Option<(Recording, Option<PathBuf>)>,
    autoplay: bool,
    gameplay_runtime: GameplayRuntime,
    screenshot_frame: Option<usize>,
    library: Vec<LibraryEntry>,
    library_filter: String,
    filter_current_level: bool,
    catalog: std::collections::HashMap<String, u8>,
    current_movie_canonical: Option<PathBuf>,
    saved_volume: f32,
    show_contacts_3d: bool,
    scan_pack: Option<ResourcePack>,
    scan_config: Option<SimulationConfig>,
    scanner: timeline::MarkerScanner,
    reference: reference::ReferenceTrack,
    editor: editor::Editor,
    timeline: timeline::Timeline,
}

enum Action {
    AddCustomLevel,
    SelectCustomLevel(usize),
    RemoveCustomLevel(usize),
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
        if self.initial_level.is_none()
            && let Some(path) = self.startup_movie.as_deref()
            && let Some(level) = self.catalog_level_for_path(path)
        {
            self.initial_level = Some(level);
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
        g.install_assets(assets, level);
        if let Some((movie, path)) = self.pending_reload_movie.take() {
            self.install_opened_movie(g, movie, path, Some(level))?;
            self.rescan_reference(g);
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
        let mut updated = self.scanner.poll(&mut self.timeline);
        updated |= self.reference.poll();
        if updated {
            root.ctx().request_repaint();
        }
        if self.scanner.is_active() || self.reference.is_scanning() {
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
        }
        Ok(())
    }

    fn replay_events(&mut self, cursor: usize, events: &[ballance_core::observation::GameEvent]) {
        self.timeline.observe(cursor, events);
    }

    fn confirm_close(&mut self, g: &mut Gui) -> Result<bool> {
        self.confirm_movie_change(g)
    }
}

impl Workspace {
    fn active_level_label(&self, level: u8) -> String {
        if let Some(idx) = self.active_custom_level
            && let Some(custom) = self.custom_levels.get(idx)
        {
            return custom.name.clone();
        }
        format!("Level {level:02}")
    }

    fn load_assets_for_level(&mut self, g: &mut Gui, level: u8) {
        self.scanner.cancel();
        self.reference.cancel_scan();
        g.ghost_ball = None;
        self.scan_pack = None;
        self.scan_config = None;
        self.active_custom_level = None;
        self.pending_custom_level = None;
        self.loaded_level = Some(level);
        let root = g.options.assets.clone();
        let runtime = self.gameplay_runtime;
        g.load_assets_with(false, move || {
            ballance_tas::environment::load_for_runtime(&root, b"..", level, runtime)
        });
    }

    fn load_custom_level(&mut self, g: &mut Gui, index: usize) {
        let Some(entry) = self.custom_levels.get(index).cloned() else {
            return;
        };
        self.scanner.cancel();
        self.reference.cancel_scan();
        g.ghost_ball = None;
        self.scan_pack = None;
        self.scan_config = None;
        self.pending_custom_level = Some(index);
        self.pending_reload_movie = g
            .player
            .as_ref()
            .and_then(|p| p.movie.clone())
            .map(|movie| (movie, g.movie_path.clone()));
        self.timeline.reset_markers();
        let root = g.options.assets.clone();
        let runtime = self.gameplay_runtime;
        let path = entry.path;
        g.load_assets_with(false, move || {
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
        use std::io::Read;
        let limit = ballance_tas::tas::MAX_RECORD_BYTES + 65_536;
        let file = std::fs::File::open(&path).map_err(|e| Error(e.to_string()))?;
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Error(e.to_string()))?;
        if bytes.len() > limit {
            return Err(Error(
                "Reference file exceeds the supported TAS recording size".into(),
            ));
        }
        let movie = Recording::decode(&bytes)?;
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
        let cursor = p.seek_target.unwrap_or(p.cursor);
        let displayed = self.timeline.displayed_frame(cursor);
        let time_ms = self.timeline.active_ms_at(displayed)?;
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

    fn is_active_library_entry(&self, g: &Gui, entry: &LibraryEntry) -> bool {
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

    fn catalog_level_for_path(&self, path: &Path) -> Option<u8> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let limit = ballance_tas::tas::MAX_RECORD_BYTES + 65_536;
        let file = std::fs::File::open(path).ok()?;
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() > limit {
            return None;
        }
        self.catalog
            .get(&format!("{:x}", Sha256::digest(&bytes)))
            .copied()
    }

    fn shortcut(&mut self, g: &mut Gui, keys: &ButtonInput<KeyCode>) -> Result<()> {
        let cmd_or_ctrl = keys.pressed(KeyCode::SuperLeft)
            || keys.pressed(KeyCode::SuperRight)
            || keys.pressed(KeyCode::ControlLeft)
            || keys.pressed(KeyCode::ControlRight);
        if cmd_or_ctrl && keys.just_pressed(KeyCode::KeyS) {
            if g.player.as_ref().is_some_and(|p| p.movie.is_some()) {
                let save_as = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
                self.save_movie(g, save_as)?;
            }
            return Ok(());
        }

        let is_playing = g.player.as_ref().is_some_and(|p| p.playing);
        let has_movie = g.player.as_ref().is_some_and(|p| p.movie.is_some());
        let cursor = g
            .player
            .as_ref()
            .map_or(0, |p| p.seek_target.unwrap_or(p.cursor));

        let action = if keys.just_pressed(KeyCode::F5) {
            Some(if is_playing {
                PlaybackAction::Pause
            } else {
                PlaybackAction::Start
            })
        } else if keys.just_pressed(KeyCode::F6) {
            Some(PlaybackAction::Pause)
        } else if keys.just_pressed(KeyCode::F7) || keys.just_pressed(KeyCode::Period) {
            Some(PlaybackAction::Step)
        } else if keys.just_pressed(KeyCode::Comma) && has_movie && cursor > 0 {
            Some(PlaybackAction::Seek(cursor - 1))
        } else if keys.just_pressed(KeyCode::Home) {
            Some(PlaybackAction::Home)
        } else if !self.editor.key_capture && has_movie && keys.just_pressed(KeyCode::Space) {
            Some(if is_playing {
                PlaybackAction::Pause
            } else {
                PlaybackAction::Start
            })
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
                self.pending_reload_movie = g
                    .player
                    .as_ref()
                    .and_then(|p| p.movie.clone())
                    .map(|movie| (movie, g.movie_path.clone()));
                self.load_assets_for_level(g, level);
                return Ok(());
            }
        }
        if matches!(action, PlaybackAction::Step)
            && let Some(target) = g.player.as_ref().and_then(|p| p.seek_target)
        {
            return g.playback(PlaybackAction::Seek(target + 1));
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
                    let existing = self.custom_levels.iter().position(|c| c.path == path);
                    let index = if let Some(idx) = existing {
                        idx
                    } else {
                        let name = path
                            .file_stem()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        self.custom_levels.push(CustomLevel {
                            name,
                            path,
                            slot: 1,
                        });
                        self.custom_levels.len() - 1
                    };
                    self.load_custom_level(g, index);
                }
            }
            Action::SelectCustomLevel(index) => {
                self.load_custom_level(g, index);
            }
            Action::RemoveCustomLevel(index) => {
                if index < self.custom_levels.len() {
                    let was_active = self.active_custom_level == Some(index);
                    self.custom_levels.remove(index);
                    self.active_custom_level = match self.active_custom_level {
                        Some(active) if active == index => None,
                        Some(active) if active > index => Some(active - 1),
                        other => other,
                    };
                    if was_active {
                        let fallback = self.loaded_level.unwrap_or(1);
                        self.pending_reload_movie = g
                            .player
                            .as_ref()
                            .and_then(|p| p.movie.clone())
                            .map(|movie| (movie, g.movie_path.clone()));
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
                    let cursor = p.seek_target.unwrap_or(p.cursor);
                    let displayed = self.timeline.displayed_frame(cursor);
                    if let Some(active_ms) = self.timeline.active_ms_at(displayed)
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
            Action::Speed(speed) => g.replay_speed(speed)?,
            Action::Edit(edit) => self.edit_movie(g, edit)?,
            Action::Open(path) => self.open_movie(g, path)?,
            Action::Playback(action) => self.playback(g, action)?,
        }
        g.error = None;
        Ok(())
    }

    fn scan_library(&mut self) {
        self.catalog.clear();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/tas");
        struct ManifestMeta {
            level: Option<u8>,
            frames: Option<u64>,
            frame_rate: Option<u64>,
            authors: Vec<String>,
        }
        let mut by_file = std::collections::HashMap::<String, ManifestMeta>::new();
        if let Ok(bytes) = std::fs::read(root.join("manifest.json"))
            && let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(records) = manifest["records"].as_array()
        {
            for record in records {
                let level = record["level"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("Level_"))
                    .and_then(|s| s.parse::<u8>().ok())
                    .filter(|level| (1..=13).contains(level));
                if let (Some(sha256), Some(level)) = (record["sha256"].as_str(), level) {
                    self.catalog.insert(sha256.to_owned(), level);
                }
                if let Some(file) = record["file"].as_str() {
                    let authors = record["authors"]
                        .as_array()
                        .map(|list| {
                            list.iter()
                                .filter_map(|v| v.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    by_file.insert(
                        file.to_owned(),
                        ManifestMeta {
                            level,
                            frames: record["frames"].as_u64(),
                            frame_rate: record["frame_rate"].as_u64(),
                            authors,
                        },
                    );
                }
            }
        }
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("tas")))
            .collect();
        paths.sort();
        self.library = paths
            .into_iter()
            .map(|path| {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let meta = by_file.get(&name);
                LibraryEntry {
                    canonical: std::fs::canonicalize(&path).ok(),
                    path,
                    name,
                    level: meta.and_then(|m| m.level),
                    frames: meta.and_then(|m| m.frames),
                    frame_rate: meta.and_then(|m| m.frame_rate),
                    authors: meta.map(|m| m.authors.clone()).unwrap_or_default(),
                }
            })
            .collect();
    }

    fn open_movie(&mut self, g: &mut Gui, path: PathBuf) -> Result<()> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        if !self.confirm_movie_change(g)? {
            return Ok(());
        }
        let limit = ballance_tas::tas::MAX_RECORD_BYTES + 65_536;
        let file = std::fs::File::open(&path).map_err(|e| Error(e.to_string()))?;
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Error(e.to_string()))?;
        if bytes.len() > limit {
            return Err(Error(
                "File exceeds the supported TAS recording size".into(),
            ));
        }
        let movie = Recording::decode(&bytes)?;
        // A .tas has no embedded level, so use the catalog when its contents match.
        let level = self
            .catalog
            .get(&format!("{:x}", Sha256::digest(&bytes)))
            .copied();
        if let Some(target_level) = level
            && self.needs_level_pack_reload(target_level)
        {
            self.pending_reload_movie = Some((movie, Some(path)));
            self.load_assets_for_level(g, target_level);
            return Ok(());
        }
        self.install_opened_movie(g, movie, Some(path), level)
    }

    fn install_opened_movie(
        &mut self,
        g: &mut Gui,
        movie: Recording,
        path: Option<PathBuf>,
        level: Option<u8>,
    ) -> Result<()> {
        let frames = movie.frames().to_vec();
        g.open_recording(movie, level)?;
        self.current_movie_canonical = path.as_deref().and_then(|p| std::fs::canonicalize(p).ok());
        g.movie_path = path;
        let key_capture = self.editor.key_capture;
        self.editor = editor::Editor::default();
        self.editor.key_capture = key_capture;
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
    fn opening_a_known_recording_uses_its_level_even_after_renaming() {
        let mut g = test_gui();
        let mut workspace = Workspace::default();
        workspace.scan_library();
        let directory = std::env::temp_dir().join(format!(
            "ballance-recording-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("renamed.tas");
        std::fs::write(
            &path,
            include_bytes!("../../../../fixtures/tas/SR04_315944aed766.tas"),
        )
        .unwrap();
        workspace.open_movie(&mut g, path.clone()).unwrap();
        assert_eq!(g.player.as_ref().unwrap().level, 4);

        // Unknown recordings keep the chosen level; their filenames carry no
        // trusted metadata and must not be treated as a level declaration.
        let movie = Recording::new(vec![ballance_tas::tas::TasFrame {
            delta: ballance_core::physics::DeltaTime::from_hz(120.).unwrap(),
            keys: Default::default(),
        }])
        .unwrap();
        let unknown = directory.join("SR04.tas");
        std::fs::write(&unknown, movie.encode().unwrap()).unwrap();
        g.player.as_mut().unwrap().level = 7;
        workspace.open_movie(&mut g, unknown).unwrap();
        assert_eq!(g.player.as_ref().unwrap().level, 7);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
