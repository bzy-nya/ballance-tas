//! TAS Studio panels and recording document lifecycle.
mod editor;
mod replay;
mod timeline;
mod ui;
mod widgets;

use crate::{player::Player, tas::Recording};
use ballance_client::gui::{
    self as desktop, DeviceInput, Frontend, LoadedAssets, PlaybackAction, WindowOptions, egui,
};
pub use ballance_client::gui::{Options as DesktopOptions, Renderer};
use ballance_core::{Error, Result, runtime::GameplayRuntime};
use desktop::{ButtonInput, KeyCode, RenderAdapterInfo};
use std::path::{Path, PathBuf};

type Gui = desktop::Gui<Recording>;
type DesktopPlayer = ballance_client::player::Player<Recording>;

impl ballance_client::player::ReplaySource for Recording {
    fn frame_count(&self) -> usize {
        self.frames().len()
    }
}

#[derive(Default)]
pub struct Options {
    pub desktop: DesktopOptions,
    pub level: Option<u8>,
    pub autoplay: bool,
    pub gameplay_runtime: GameplayRuntime,
    pub tas: Option<PathBuf>,
    /// Rebuild and pause at this input frame before taking the screenshot.
    pub screenshot_frame: Option<usize>,
}

pub fn run(options: Options) {
    let mut workspace = Workspace {
        startup_movie: options.tas,
        initial_level: options.level,
        autoplay: options.autoplay,
        gameplay_runtime: options.gameplay_runtime,
        screenshot_frame: options.screenshot_frame,
        ..Default::default()
    };
    workspace.scan_library();
    desktop::run_app(
        options.desktop,
        WindowOptions {
            title: "Ballance TAS",
            icon_png: include_bytes!("../../../assets/icons/ballance-tas-gui.png"),
            fit_guest_viewport: false,
            confirm_close: true,
        },
        workspace,
    );
}

#[derive(Default)]
struct Workspace {
    startup_movie: Option<PathBuf>,
    initial_level: Option<u8>,
    loaded_level: Option<u8>,
    pending_reload_movie: Option<(Recording, Option<PathBuf>)>,
    autoplay: bool,
    gameplay_runtime: GameplayRuntime,
    screenshot_frame: Option<usize>,
    library: Vec<PathBuf>,
    catalog: std::collections::HashMap<String, u8>,
    editor: editor::Editor,
    timeline: timeline::Timeline,
}

enum Action {
    Assets,
    Movie,
    NewMovie,
    SaveMovie { save_as: bool },
    SetEditing(bool),
    Speed(f64),
    Edit(editor::Edit),
    Open(PathBuf),
    Playback(PlaybackAction),
}

impl Frontend<Recording> for Workspace {
    fn start(&mut self, g: &mut Gui) {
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
        g.start_replay_worker(Box::new(move |channel| {
            let player = Player::new(pack, config).with_gameplay_runtime(runtime);
            replay::run(player, channel);
        }))?;
        let level = self.loaded_level.or(self.initial_level).unwrap_or(1);
        g.install_assets(assets, level);
        if let Some((movie, path)) = self.pending_reload_movie.take() {
            self.install_opened_movie(g, movie, path, Some(level))?;
            return Ok(());
        }
        if let Some(path) = self.startup_movie.take() {
            self.open_movie(g, path)?;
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
    }

    fn tick(&mut self, g: &mut Gui, input: DeviceInput<'_>) -> Result<()> {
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
    fn load_assets_for_level(&mut self, g: &mut Gui, level: u8) {
        self.loaded_level = Some(level);
        let root = g.options.assets.clone();
        let runtime = self.gameplay_runtime;
        g.load_assets_with(false, move || {
            crate::environment::load_for_runtime(&root, b"..", level, runtime)
        });
    }

    fn needs_level_pack_reload(&self, target_level: u8) -> bool {
        self.gameplay_runtime == GameplayRuntime::Rules
            && self
                .loaded_level
                .is_some_and(|loaded| loaded != target_level)
    }

    fn catalog_level_for_path(&self, path: &Path) -> Option<u8> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let limit = crate::tas::MAX_RECORD_BYTES + 65_536;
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
        let action = if keys.just_pressed(KeyCode::F5) {
            Some(PlaybackAction::Start)
        } else if keys.just_pressed(KeyCode::F6) {
            Some(PlaybackAction::Pause)
        } else if keys.just_pressed(KeyCode::F7) {
            Some(PlaybackAction::Step)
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
            self.timeline = Default::default();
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
        g.playback(action)
    }

    fn apply(&mut self, g: &mut Gui, action: Action) -> Result<()> {
        match action {
            Action::Assets => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_directory(&g.options.assets)
                    .pick_folder()
                    && self.confirm_movie_change(g)?
                {
                    let level = g
                        .player
                        .as_ref()
                        .map(|p| p.level)
                        .or(self.loaded_level)
                        .or(self.initial_level)
                        .unwrap_or(1);
                    g.options.assets = path;
                    g.movie_path = None;
                    self.pending_reload_movie = None;
                    self.startup_movie = None;
                    self.editor = editor::Editor::default();
                    self.timeline = Default::default();
                    self.load_assets_for_level(g, level);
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
            Action::SetEditing(editing) => {
                if editing {
                    if g.player.as_ref().is_some_and(|p| p.playing) {
                        g.playback(PlaybackAction::Pause)?;
                    }
                } else {
                    self.apply_frame_draft(g)?;
                }
                self.editor.open = editing;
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
        self.library = std::fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("tas")))
            .collect();
        self.library.sort();
        if let Ok(bytes) = std::fs::read(root.join("manifest.json"))
            && let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(records) = manifest["records"].as_array()
        {
            for record in records {
                if let Some(sha256) = record["sha256"].as_str()
                    && let Some(level) = record["level"]
                        .as_str()
                        .and_then(|s| s.strip_prefix("Level_"))
                        .and_then(|s| s.parse::<u8>().ok())
                    && (1..=13).contains(&level)
                {
                    self.catalog.insert(sha256.to_owned(), level);
                }
            }
        }
    }

    fn open_movie(&mut self, g: &mut Gui, path: PathBuf) -> Result<()> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        if !self.confirm_movie_change(g)? {
            return Ok(());
        }
        let limit = crate::tas::MAX_RECORD_BYTES + 65_536;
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
        g.open_recording(movie, level)?;
        g.movie_path = path;
        let opened = self.editor.open;
        self.editor = editor::Editor::default();
        self.editor.open = opened;
        self.timeline = Default::default();
        g.home();
        Ok(())
    }
}

#[cfg(all(test, feature = "virtools"))]
fn test_gui() -> Gui {
    let pack = ballance_core::resources::ResourcePack::decode([(
        "test.nmo".into(),
        include_bytes!("../../../fixtures/assets/two-nodes.nmo").to_vec(),
    )])
    .unwrap();
    let mut g = Gui::empty(DesktopOptions::default());
    let config = ballance_core::SimulationConfig {
        entry_resource: "test".into(),
        ..Default::default()
    };
    g.player = Some(DesktopPlayer::new(pack.clone(), config.clone()));
    g.start_replay_worker(Box::new(move |channel| {
        let mut player = Player::new(pack, config);
        // The small editor fixture has no authored level startup or anchor.
        player.skip_test_startup = true;
        replay::run(player, channel);
    }))
    .unwrap();
    g
}

#[cfg(all(test, feature = "virtools"))]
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

#[cfg(all(test, feature = "virtools"))]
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
            include_bytes!("../../../fixtures/tas/SR04_315944aed766.tas"),
        )
        .unwrap();
        workspace.open_movie(&mut g, path.clone()).unwrap();
        assert_eq!(g.player.as_ref().unwrap().level, 4);

        // Unknown recordings keep the chosen level; their filenames carry no
        // trusted metadata and must not be treated as a level declaration.
        let movie = Recording::new(vec![crate::tas::TasFrame {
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
