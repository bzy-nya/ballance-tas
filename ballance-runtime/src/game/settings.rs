//! Strongly-typed settings, display/audio/input preferences, and menu language state
//! owned directly by `Runtime`.
use ballance_host::{
    assets::parameter::Value,
    scene::{SceneContext, parameters::ParameterGraph},
};
use std::collections::BTreeSet;

/// Typed mirror of `GameSettings`, `DB_Options`, `Keyboard`, and `Keyboard_Strings`
/// so native callers (such as `ballance-player`) and menu controllers do not need to
/// probe raw Virtools `scene.tables` directly.
#[derive(Clone, Debug, PartialEq)]
pub struct GameSettings {
    revision: Option<u64>,
    settings_table: Option<u32>,
    options_table: Option<u32>,
    keyboard_table: Option<u32>,
    keyboard_strings_table: Option<u32>,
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
            revision: None,
            settings_table: None,
            options_table: None,
            keyboard_table: None,
            keyboard_strings_table: None,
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
    pub(crate) fn sync_bindings(&mut self, scene: &SceneContext, parameters: &ParameterGraph) {
        let rev = scene.data_array_binding_revision();
        if self.revision == Some(rev) {
            return;
        }
        self.revision = Some(rev);
        self.settings_table = scene.find_global(b"GameSettings", 52);
        self.options_table = scene.find_global(b"DB_Options", 52);
        self.keyboard_table = scene.find("Menu", b"Keyboard", 52).ok();
        self.keyboard_strings_table = scene.find("Menu", b"Keyboard_Strings", 52).ok();

        if let Some(id) = self.settings_table
            && let Some(table) = scene.tables.get(&id)
        {
            for col in [0, 1, 5, 8, 9, 13] {
                if let Ok(Some(v)) = table.cell_value(0, col, parameters) {
                    self.apply_settings_cell(col, &v);
                }
            }
        }
        if let Some(id) = self.options_table
            && let Some(table) = scene.tables.get(&id)
        {
            for col in [0, 1, 8, 10] {
                if let Ok(Some(v)) = table.cell_value(0, col, parameters) {
                    self.apply_options_cell(col, &v);
                }
            }
        }
        if let Some(id) = self.keyboard_table
            && let Some(table) = scene.tables.get(&id)
        {
            for col in 0..6 {
                if let Ok(Some(v)) = table.cell_value(0, col, parameters) {
                    self.apply_keyboard_cell(col, &v);
                }
            }
        }
        if let Some(id) = self.keyboard_strings_table
            && let Some(table) = scene.tables.get(&id)
        {
            for col in 0..6 {
                if let Ok(Some(v)) = table.cell_value(0, col, parameters) {
                    self.apply_keyboard_name_cell(col, &v);
                }
            }
        }
        self.ready = self.settings_table.is_some();
    }

    pub(crate) fn on_table_write(&mut self, table: u32, row: i32, col: i32, value: &Value) {
        if row != 0 {
            return;
        }
        if Some(table) == self.settings_table {
            self.apply_settings_cell(col, value);
        } else if Some(table) == self.options_table {
            self.apply_options_cell(col, value);
        } else if Some(table) == self.keyboard_table {
            self.apply_keyboard_cell(col, value);
        } else if Some(table) == self.keyboard_strings_table {
            self.apply_keyboard_name_cell(col, value);
        }
    }

    pub(crate) fn on_removed(&mut self, removed: &BTreeSet<u32>) {
        if self
            .settings_table
            .is_some_and(|id| removed.contains(&id))
            || self.options_table.is_some_and(|id| removed.contains(&id))
            || self.keyboard_table.is_some_and(|id| removed.contains(&id))
            || self
                .keyboard_strings_table
                .is_some_and(|id| removed.contains(&id))
        {
            self.revision = None;
            self.ready = false;
        }
    }

    fn apply_settings_cell(&mut self, col: i32, value: &Value) {
        match col {
            0 => {
                if let Ok(driver) = value.as_int() {
                    self.driver = driver;
                }
            }
            1 => {
                if let Ok(mode) = value.as_int() {
                    self.resolution_mode = mode;
                }
            }
            5 => {
                if let Ok(w) = value.as_word() {
                    self.fullscreen = w != 0;
                }
            }
            8 => {
                if let Ok(limit) = value.as_int() {
                    self.unlocked_level_limit = limit;
                }
            }
            9 => {
                if let Ok(lang) = value.as_int() {
                    self.language_column = lang;
                }
            }
            13 => {
                if let Ok(w) = value.as_word() {
                    self.low_memory = w != 0;
                }
            }
            _ => {}
        }
    }

    fn apply_options_cell(&mut self, col: i32, value: &Value) {
        match col {
            0 => {
                if let Ok(vol) = value.float() {
                    self.sound_volume = vol;
                }
            }
            1 => {
                if let Ok(w) = value.as_word() {
                    self.sync = w != 0;
                }
            }
            8 => {
                if let Ok(w) = value.as_word() {
                    self.invert_camera = w != 0;
                }
            }
            10 => {
                if let Ok(w) = value.as_word() {
                    self.clouds = w != 0;
                }
            }
            _ => {}
        }
    }

    fn apply_keyboard_cell(&mut self, col: i32, value: &Value) {
        if let Ok(index) = usize::try_from(col)
            && index < self.key_codes.len()
            && let Ok(code) = value.as_word()
        {
            self.key_codes[index] = code as u8;
        }
    }

    fn apply_keyboard_name_cell(&mut self, col: i32, value: &Value) {
        if let Ok(index) = usize::try_from(col)
            && index < self.key_names.len()
            && let Ok(name) = value.string()
        {
            self.key_names[index] = name.to_vec();
        }
    }
}
