//! Initialize the menu's fonts, bindings, level selector and high-score database.
mod audio_settings;
mod credits;
pub use audio_settings::AudioSettings;
mod dialogs;
mod graphics;
mod score;
pub use score::{ScoreFade, Settlement};
mod keys;
pub use graphics::GraphicsSettings;
pub use keys::KeySettings;
mod high_scores;
mod level_select;
pub use credits::{CreditFont, Credits, Logo};
mod name_entry;
mod navigation;
mod zone;
use crate::{Result, host::Host, runtime::ActionHost, scene::object_refs::NamedObject};
use ballance_host::{
    assets::{
        lifecycle::Dependencies,
        parameter::{OBJECT, StoredValue, Value},
        scene::SceneResource,
    },
    binding::MenuText,
    scene::{Font, SceneContext, parameters::ParameterView},
};
pub use dialogs::{Buttons, Dialogs};
pub use high_scores::{HighScores, ScoreRow};
pub use level_select::LevelSelect;
pub use name_entry::NameEntry;
pub use navigation::{ButtonList, Label, Navigation};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
pub use zone::{Portal, PortalFade};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Menu {
    pub setup: MenuSetup,
    pub navigation: Navigation,
    pub dialogs: Dialogs,
    pub name_entry: NameEntry,
    pub credits: Credits,
    pub high_scores: HighScores,
    pub zone: Portal,
    pub level_select: LevelSelect,
    pub audio: AudioSettings,
    pub graphics: GraphicsSettings,
    pub keys: KeySettings,
    pub score: Settlement,
}
impl Menu {
    pub fn controllers(&self) -> [u32; 16] {
        [
            self.setup.controller,
            self.navigation.home.controller,
            self.navigation.options.controller,
            self.navigation.pause.controller,
            self.navigation.end.controller,
            self.dialogs.confirm,
            self.dialogs.game_over,
            self.name_entry.controller,
            self.credits.controller,
            self.high_scores.controller,
            self.zone.controller,
            self.level_select.controller,
            self.audio.controller,
            self.graphics.controller,
            self.keys.controller,
            self.score.controller,
        ]
    }
    fn select_level(
        &self,
        level: i32,
        sender: Option<u32>,
        scene: &mut SceneContext,
        params: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let Some(table) = params.read_with(self.navigation.current_level, Value::object_id)? else {
            return Ok(());
        };
        let value = Value::integer(level);
        if !scene
            .tables
            .get_mut(&table)
            .unwrap()
            .set_cell(0, 0, &value, game.parameters)?
        {
            return Ok(());
        }
        game.progress.on_table_write(table, 0, 0, &value);
        let _ = sender;
        if !game.host.select_menu_level(level)
            && let Some(target) = params.read_with(self.navigation.level, Value::object_id)?
        {
            game.send_to(crate::Signal::LoadLevel, target);
        }
        if let Some(target) = params.read_with(self.navigation.sounds, Value::object_id)? {
            game.send_to(crate::Signal::MenuLoad, target);
        }
        Ok(())
    }
    pub(crate) fn valid(&self, s: &SceneResource) -> bool {
        self.controllers()
            .iter()
            .enumerate()
            .all(|(i, id)| !self.controllers()[..i].contains(id))
            && self.dialogs.confirm == self.navigation.confirm
            && self.setup.valid(s)
            && self.navigation.valid(s)
            && self.credits.controller == self.navigation.credits
            && self.credits.valid(s)
            && self.high_scores.controller == self.navigation.high_scores
            && self.high_scores.valid(s)
            && self.zone.valid(s)
            && self.level_select.controller == self.navigation.start
            && self.level_select.valid(s)
            && self.audio.controller == self.navigation.audio
            && self.audio.valid(s)
            && self.graphics.controller == self.navigation.graphics
            && self.graphics.valid(s)
            && self.keys.controller == self.navigation.keyboard
            && self.keys.valid(s)
            && self.score.valid(s)
            && self.name_entry.valid(s)
            && self.dialogs.valid(s)
    }
}

fn menu_message(
    game: &mut ActionHost<'_, impl Host>,
    _sender: Option<u32>,
    dest: Option<u32>,
    kind: &[u8],
) {
    if let (Some(target), Some(signal)) = (dest, crate::Signal::from_bytes(kind)) {
        game.send_to(signal, target);
    }
}

fn group_visible(scene: &mut SceneContext, group: u32, visible: bool) -> Result<()> {
    for id in scene.object(group)?.group.clone() {
        scene.set_visibility(id, visible, false)?;
    }
    Ok(())
}

fn set_material(scene: &mut SceneContext, sprite: u32, material: &Value) -> Result<()> {
    scene
        .object_mut(sprite)?
        .properties
        .insert("material".into(), material.clone());
    Ok(())
}

/// Scalar font properties and the texture and glyph-table references used by the renderer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextureFont {
    pub name: Vec<u8>,
    pub texture: u32,
    pub properties: BTreeMap<String, Value>,
    pub handle: u32,
}
impl TextureFont {
    fn install(
        &self,
        key: &str,
        scene: &mut SceneContext,
        p: &mut ParameterView<'_>,
    ) -> Result<()> {
        let texture = scene.resolve(key, self.texture)?;
        let mut properties = self.properties.clone();
        for value in properties.values_mut() {
            if let StoredValue::Object(Some(local)) = &mut value.stored {
                *local = scene.resolve(key, *local)?;
            }
        }
        let font = Font {
            name: self.name.clone(),
            texture,
            properties,
        };
        let index = if let Some(i) = scene.fonts.iter().position(|f| f.name == self.name) {
            scene.fonts[i] = font;
            i
        } else {
            scene.fonts.push(font);
            scene.fonts.len() - 1
        };
        let kind = p.read_with(self.handle, |v| Ok(v.guid))?;
        p.write(self.handle, Value::word(kind, index as u32))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuSetup {
    pub controller: u32,
    pub labels: MenuText,
    pub objects: Vec<NamedObject>,
    pub settings_outputs: [u32; 2],
    pub surplus: [u32; 3],
    pub delete_policy: Dependencies,
    pub high_scores: u32,
    pub level_count: i32,
    pub keys: u32,
    pub key_names: u32,
    pub levels: u32,
    pub last_level_row: u32,
    pub fonts: Vec<TextureFont>,
    pub extra_scores: Vec<u32>,
}
impl MenuSetup {
    pub(crate) fn valid(&self, s: &SceneResource) -> bool {
        s.owners.values().any(|o| o.scripts.contains(&self.controller)) && s.parameters.entries.contains_key(&self.labels.language)
            && !self.labels.labels.is_empty() && self.labels.labels.iter().all(|(row,id)| *row >= 0 && s.parameters.entries.contains_key(id))
            && self.level_count > 0
            && self.objects.iter().all(|r| !r.name.is_empty() && s.parameters.entries.contains_key(&r.output))
            && self.settings_outputs.iter().chain([&self.last_level_row]).all(|id| s.parameters.entries.contains_key(id))
            && self.surplus.iter().all(|&id| (id as usize) < s.objects.len())
            && [self.high_scores, self.keys, self.key_names, self.levels].iter().chain(&self.extra_scores).all(|id| s.tables.contains_key(id))
            && !self.extra_scores.is_empty()
            && self.fonts.iter().all(|f| !f.name.is_empty() && s.parameters.entries.contains_key(&f.handle)
                && s.objects.get(f.texture as usize).is_some_and(|o| o.class == 31)
                && f.properties.values().all(|v| !matches!(&v.stored, StoredValue::Object(Some(id)) if *id as usize >= s.objects.len())))
    }
    fn initialize(
        &self,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<Scores> {
        let r = game.context();
        let s = r.scene.borrow();
        for r in &self.objects {
            r.bind(p, &s)?;
        }
        let Some(settings) = s.find_global(b"GameSettings", 52) else {
            return Ok(Scores::Idle);
        };
        let Some(row) = s.tables[&settings].rows.first() else {
            return Ok(Scores::Idle);
        };
        if row.len() <= 9 {
            return Ok(Scores::Idle);
        }
        for (col, dest) in [0, 5].into_iter().zip(self.settings_outputs) {
            if let Some(v) = s.tables[&settings].cell_value(0, col, r.parameters)? {
                p.write(dest, v)?;
            }
        }
        drop(s);
        for &template in &self.surplus {
            game.retire_object(r.global(template)?, &self.delete_policy)?;
        }
        let mut s = r.scene.borrow_mut();
        let scores = s.resolve(game.key, self.high_scores)?;
        for level in 1..=self.level_count {
            let table = s.find_global(format!("DB_Highscore_Lv{level:02}").as_bytes(), 52);
            let row = s.insert_table_row(scores, None, r.parameters)? as i32;
            s.tables.get_mut(&scores).unwrap().set_cell(
                row,
                0,
                &Value::object(OBJECT, table),
                r.parameters,
            )?;
        }
        let Some(language) = s.tables[&settings].cell_value(0, 9, r.parameters)? else {
            return Ok(Scores::Idle);
        };
        let column = language.as_int()?;
        p.write(self.labels.language, language)?;
        for f in &self.fonts {
            f.install(game.key, &mut s, p)?;
        }
        let (Some(options), Some(key_catalog), Some(translations)) = (
            s.find_global(b"DB_Options", 52),
            s.find_global(b"all_keys", 52),
            s.find_global(b"language", 52),
        ) else {
            return Ok(Scores::Idle);
        };
        let keys = s.resolve(game.key, self.keys)?;
        let key_names = s.resolve(game.key, self.key_names)?;
        for slot in 0..6 {
            let Some(index) = s.tables[&options].cell_value(0, slot + 2, r.parameters)? else {
                return Ok(Scores::Idle);
            };
            let index = index.as_int()?;
            for (dest, col) in [(keys, 0), (key_names, column)] {
                let Some(v) = s.tables[&key_catalog].cell_value(index, col, r.parameters)? else {
                    return Ok(Scores::Idle);
                };
                if !s
                    .tables
                    .get_mut(&dest)
                    .unwrap()
                    .set_cell(0, slot, &v, r.parameters)?
                {
                    return Ok(Scores::Idle);
                }
                game.settings.on_table_write(dest, 0, slot, &v);
            }
        }
        for &(row, label) in &self.labels.labels {
            let Some(text) = s.tables[&translations].cell_value(row, column, r.parameters)? else {
                return Ok(Scores::Idle);
            };
            p.write(label, text)?;
        }
        let list = s.resolve(game.key, self.levels)?;
        let last = s.tables[&list].rows.len() as i32 - 1;
        p.write(self.last_level_row, Value::integer(last))?;
        let Some(limit) = s.tables[&settings].cell_value(0, 8, r.parameters)? else {
            return Ok(Scores::Idle);
        };
        let limit = limit.as_int()?;
        if limit != 0 {
            let t = s.tables.get_mut(&list).unwrap();
            for i in limit..last {
                t.set_cell(i, 3, &Value::truth(false), r.parameters)?;
            }
            return Ok(Scores::Idle);
        }
        let first = s.resolve(game.key, self.extra_scores[0])?;
        let name = s.object(first)?.name.clone();
        Ok(
            if s.load_database_array(game.key, self.controller, &name, true)? {
                Scores::Load(1)
            } else {
                Scores::Register(0)
            },
        )
    }
}

#[derive(Default, Clone)]
enum Scores {
    #[default]
    Idle,
    Initialize,
    Load(usize),
    Register(usize),
    Save,
}
#[derive(Clone, Default)]
pub(crate) struct MenuState {
    pages: [navigation::PageState; 4],
    name_entry: name_entry::EntryState,
    high_scores: high_scores::ScoresPage,
    zone: zone::PortalState,
    level_select: level_select::Selector,
    audio: audio_settings::AudioPage,
    graphics: graphics::GraphicsPage,
    keys: keys::KeysPage,
    score: score::ScorePage,
    credits: credits::CreditsState,
    confirm: dialogs::DialogState,
    game_over: dialogs::DialogState,
    pub active: bool,
    scores: Scores,
}
impl MenuState {
    pub fn active(&self, d: &Menu, id: u32) -> Option<bool> {
        if id == d.score.controller {
            Some(self.score.active)
        } else if id == d.keys.controller {
            Some(self.keys.active)
        } else if id == d.graphics.controller {
            Some(self.graphics.active)
        } else if id == d.audio.controller {
            Some(self.audio.active)
        } else if id == d.level_select.controller {
            Some(self.level_select.active)
        } else if id == d.zone.controller {
            Some(self.zone.active)
        } else if id == d.high_scores.controller {
            Some(self.high_scores.active)
        } else if id == d.credits.controller {
            Some(self.credits.active)
        } else if id == d.name_entry.controller {
            Some(self.name_entry.active)
        } else if id == d.dialogs.confirm {
            Some(self.confirm.active)
        } else if id == d.dialogs.game_over {
            Some(self.game_over.active)
        } else if let Some(screen) = d.navigation.screen(id) {
            Some(self.pages[screen as usize].active)
        } else if id == d.setup.controller {
            Some(self.active)
        } else {
            None
        }
    }
    pub fn close_main(&mut self) {
        self.pages[navigation::Screen::Home as usize].close();
    }
    pub fn activate(
        &mut self,
        d: &Menu,
        id: u32,
        active: bool,
        reset: bool,
        key: &str,
        s: &mut SceneContext,
    ) {
        if id == d.score.controller {
            if reset || !active {
                for label in &d.score.labels {
                    s.render_bindings.remove(&(key.to_owned(), label.text));
                }
            }
            self.score.activate(active, reset);
            return;
        }
        if id == d.keys.controller {
            if reset || !active {
                for label in &d.keys.labels {
                    s.render_bindings.remove(&(key.to_owned(), label.text));
                }
            }
            self.keys.activate(active, reset);
            return;
        }
        if id == d.graphics.controller {
            if reset || !active {
                for label in &d.graphics.labels {
                    s.render_bindings.remove(&(key.to_owned(), label.text));
                }
            }
            self.graphics.activate(active, reset);
            return;
        }
        if id == d.audio.controller {
            if reset || !active {
                for l in &d.audio.labels {
                    s.render_bindings.remove(&(key.to_owned(), l.text));
                }
            }
            self.audio.activate(active, reset);
            return;
        }
        if id == d.level_select.controller {
            if reset || !active {
                for l in &d.level_select.buttons {
                    s.render_bindings.remove(&(key.to_owned(), l.text));
                }
            }
            self.level_select.activate(active, reset);
            return;
        }
        if id == d.zone.controller {
            self.zone.activate(active, reset);
            return;
        }
        if id == d.high_scores.controller {
            if reset || !active {
                for l in d.high_scores.labels() {
                    s.render_bindings.remove(&(key.to_owned(), l.text));
                }
            }
            self.high_scores.activate(active, reset);
            return;
        }
        if id == d.credits.controller {
            if reset || !active {
                for l in d.credits.labels() {
                    s.render_bindings.remove(&(key.to_owned(), l.text));
                }
            }
            self.credits.activate(active, reset);
            return;
        }
        if id == d.name_entry.controller {
            if reset || !active {
                for l in d.name_entry.labels() {
                    s.render_bindings.remove(&(key.to_owned(), l.text));
                }
            }
            self.name_entry.activate(active, reset);
            return;
        }
        if id == d.dialogs.confirm || id == d.dialogs.game_over {
            let confirm = id == d.dialogs.confirm;
            if reset || !active {
                for label in d.dialogs.labels(confirm) {
                    s.render_bindings.remove(&(key.to_owned(), label.text));
                }
            }
            let state = if confirm {
                &mut self.confirm
            } else {
                &mut self.game_over
            };
            state.activate(active, reset);
            return;
        }
        if let Some(screen) = d.navigation.screen(id) {
            if reset || !active {
                for label in d.navigation.layout(screen).text() {
                    s.render_bindings.remove(&(key.to_owned(), label.text));
                }
            }
            self.pages[screen as usize].activate(active, reset);
            return;
        }
        self.active = active;
        if reset {
            self.scores = Scores::Initialize;
        }
    }
    pub fn advance(
        &mut self,
        menu: &Menu,
        id: u32,
        input: &dyn crate::FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if id == menu.score.controller {
            return self.score.advance(menu, input, p, game);
        }
        if id == menu.keys.controller {
            return self.keys.advance(menu, input, p, game);
        }
        if id == menu.graphics.controller {
            return self.graphics.advance(menu, input, p, game);
        }
        if id == menu.audio.controller {
            return self.audio.advance(menu, input, p, game);
        }
        if id == menu.level_select.controller {
            return self.level_select.advance(menu, input, p, game);
        }
        if id == menu.zone.controller {
            return self.zone.advance(menu, input, p, game);
        }
        if id == menu.high_scores.controller {
            return self.high_scores.advance(menu, input, p, game);
        }
        if id == menu.credits.controller {
            return self.credits.advance(menu, input, p, game);
        }
        if id == menu.name_entry.controller {
            return self.name_entry.advance(menu, input, p, game);
        }
        if id == menu.dialogs.confirm {
            return self.confirm.advance(menu, id, input, p, game);
        }
        if id == menu.dialogs.game_over {
            return self.game_over.advance(menu, id, input, p, game);
        }
        if let Some(screen) = menu.navigation.screen(id) {
            return self.pages[screen as usize].advance(&menu.navigation, screen, input, p, game);
        }
        let d = &menu.setup;
        if matches!(self.scores, Scores::Initialize) {
            self.scores = d.initialize(p, game)?;
        }
        let mut s = game.scene.borrow_mut();
        match self.scores {
            Scores::Load(i) if i < d.extra_scores.len() => {
                let id = s.resolve(game.key, d.extra_scores[i])?;
                let name = s.object(id)?.name.clone();
                self.scores = if s.load_database_array(game.key, d.controller, &name, true)? {
                    Scores::Load(i + 1)
                } else {
                    Scores::Idle
                };
            }
            Scores::Register(i) if i < d.extra_scores.len() => {
                let id = s.resolve(game.key, d.extra_scores[i])?;
                let name = s.object(id)?.name.clone();
                self.scores = if s.database.register(&name) {
                    Scores::Register(i + 1)
                } else {
                    Scores::Idle
                };
            }
            Scores::Register(_) => self.scores = Scores::Save,
            Scores::Save => {
                s.save_database(game.key, d.controller);
                self.scores = Scores::Idle;
            }
            _ => self.scores = Scores::Idle,
        }
        self.active = !matches!(self.scores, Scores::Idle);
        Ok(self.active)
    }
}
