//! Menu settings are read on demand from the live scene.
use ballance_host::{
    assets::parameter::Value,
    scene::{SceneContext, parameters::ParameterGraph},
};

/// A point-in-time view of display, sound, language and input preferences.
#[derive(Clone, Debug, PartialEq)]
pub struct GameSettings {
    pub ready: bool,
    pub driver: i32,
    pub resolution_mode: i32,
    pub fullscreen: bool,
    pub sync: bool,
    pub clouds: bool,
    pub language_column: i32,
    pub low_memory: bool,
    pub unlocked_level_limit: i32,
    pub sound_volume: f32,
    pub invert_camera: bool,
    pub key_codes: [u8; 6],
    pub key_names: [Vec<u8>; 6],
}

impl Default for GameSettings {
    fn default() -> Self {
        Self {
            ready: false,
            driver: 0,
            resolution_mode: 0,
            fullscreen: true,
            sync: false,
            clouds: true,
            language_column: 1,
            low_memory: false,
            unlocked_level_limit: 0,
            sound_volume: 1.0,
            invert_camera: false,
            key_codes: [0; 6],
            key_names: std::array::from_fn(|_| Vec::new()),
        }
    }
}

impl GameSettings {
    pub(crate) fn read(scene: &SceneContext, parameters: &ParameterGraph) -> Self {
        let settings = scene.find_global(b"GameSettings", 52);
        let options = scene.find_global(b"DB_Options", 52);
        let keys = scene.find("Menu", b"Keyboard", 52).ok();
        let names = scene.find("Menu", b"Keyboard_Strings", 52).ok();
        let cell = |id: Option<u32>, column| -> Option<Value> {
            scene
                .tables
                .get(&id?)?
                .cell_value(0, column, parameters)
                .ok()?
        };
        let number = |column| cell(settings, column)?.as_int().ok();
        let word = |id, column| cell(id, column)?.as_word().ok();
        let flag = |id, column| word(id, column).map(|w| w != 0);
        let defaults = Self::default();
        Self {
            ready: settings.is_some(),
            driver: number(0).unwrap_or(defaults.driver),
            resolution_mode: number(1).unwrap_or(defaults.resolution_mode),
            fullscreen: flag(settings, 5).unwrap_or(defaults.fullscreen),
            unlocked_level_limit: number(8).unwrap_or(defaults.unlocked_level_limit),
            language_column: number(9).unwrap_or(defaults.language_column),
            low_memory: flag(settings, 13).unwrap_or(defaults.low_memory),
            sound_volume: cell(options, 0)
                .and_then(|v| v.float().ok())
                .unwrap_or(defaults.sound_volume),
            sync: flag(options, 1).unwrap_or(defaults.sync),
            invert_camera: flag(options, 8).unwrap_or(defaults.invert_camera),
            clouds: flag(options, 10).unwrap_or(defaults.clouds),
            key_codes: std::array::from_fn(|i| word(keys, i as i32).unwrap_or_default() as u8),
            key_names: std::array::from_fn(|i| {
                cell(names, i as i32)
                    .and_then(|v| v.string().ok().map(<[u8]>::to_vec))
                    .unwrap_or_default()
            }),
        }
    }
}
