//! Editing the six keyboard bindings and the camera inversion preference.
use super::{Label, Menu, group_visible, menu_message, set_material};
use crate::{Error, FrameInput, Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{
        parameter::{VECTOR2, Value},
        scene::SceneResource,
    },
    scene::{
        SceneContext,
        parameters::{ParameterGraph, ParameterView},
    },
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeySettings {
    pub controller: u32,
    pub group: u32,
    pub rows: u32,
    pub backups: [u32; 2],
    pub key_catalog: u32,
    pub options: u32,
    pub labels: Vec<Label>,
    pub key_text: [u32; 6],
    pub text_offsets: [(u32, [f32; 2]); 3],
    pub invert_buttons: [u32; 2],
    /// Idle, highlighted, unavailable, capturing a key, and released.
    pub styles: [u32; 5],
}
impl KeySettings {
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        s.groups.contains_key(&self.group)
            && s.tables
                .get(&self.rows)
                .is_some_and(|t| t.rows.len() == 8 && t.columns.len() == 3)
            && self
                .backups
                .iter()
                .all(|id| s.tables.get(id).is_some_and(|t| t.columns.len() == 6))
            && self
                .invert_buttons
                .iter()
                .all(|&id| s.objects.get(id as usize).is_some_and(|o| o.class == 27))
            && self.labels.iter().all(|l| l.valid(s))
            && self
                .key_text
                .iter()
                .chain(&self.styles)
                .chain([&self.key_catalog, &self.options])
                .chain(self.text_offsets.iter().map(|(id, _)| id))
                .all(|id| s.parameters.entries.contains_key(id))
    }
}
#[derive(Clone)]
struct Controls {
    fields: [u32; 8],
    names: [Option<u32>; 6],
    buttons: [u32; 2],
    rows: u32,
    keys: u32,
    strings: u32,
    backups: [u32; 2],
    catalog: u32,
    options: u32,
}
impl Controls {
    fn read(
        menu: &Menu,
        scene: &SceneContext,
        key: &str,
        p: &ParameterView<'_>,
        params: &ParameterGraph,
    ) -> Result<Self> {
        let d = &menu.keys;
        let local = |id| scene.resolve(key, id);
        let bound = |id| {
            p.read_with(id, Value::object_id)?
                .ok_or_else(|| Error("missing keyboard options table".into()))
        };
        let rows = local(d.rows)?;
        let row_object = |r: i32, col: i32| {
            scene.tables[&rows]
                .cell_value(r, col, params)?
                .map(|v| v.object_id())
                .transpose()
                .map(Option::flatten)
        };
        let mut fields = [0; 8];
        let mut names = [None; 6];
        for (row, field) in fields.iter_mut().enumerate() {
            *field = row_object(row as i32, 0)?
                .ok_or_else(|| Error("missing keyboard option sprite".into()))?;
            if let Some(name) = names.get_mut(row) {
                *name = row_object(row as i32, 1)?;
            }
        }
        Ok(Self {
            fields,
            names,
            buttons: [local(d.invert_buttons[0])?, local(d.invert_buttons[1])?],
            rows,
            keys: local(menu.setup.keys)?,
            strings: local(menu.setup.key_names)?,
            backups: [local(d.backups[0])?, local(d.backups[1])?],
            catalog: bound(d.key_catalog)?,
            options: bound(d.options)?,
        })
    }
    fn text(
        &self,
        d: &KeySettings,
        scene: &SceneContext,
        p: &mut ParameterView<'_>,
        params: &ParameterGraph,
    ) -> Result<()> {
        for (col, &id) in d.key_text.iter().enumerate() {
            if let Some(value) = scene.tables[&self.strings].cell_value(0, col as i32, params)? {
                p.write(id, value)?;
            }
        }
        Ok(())
    }
    fn backup(
        &self,
        scene: &mut SceneContext,
        params: &ParameterGraph,
        restore: bool,
        settings: &mut crate::game::GameSettings,
    ) -> Result<()> {
        for (live, backup) in [self.keys, self.strings].into_iter().zip(self.backups) {
            let (src, dst) = if restore {
                (backup, live)
            } else {
                (live, backup)
            };
            for col in 0..6 {
                if let Some(v) = scene.tables[&src].cell_value(0, col, params)? {
                    scene
                        .tables
                        .get_mut(&dst)
                        .unwrap()
                        .set_cell(0, col, &v, params)?;
                    settings.on_table_write(dst, 0, col, &v);
                }
            }
        }
        Ok(())
    }
    fn save(
        &self,
        scene: &mut SceneContext,
        params: &ParameterGraph,
        invert: bool,
        original: bool,
        key: &str,
        controller: u32,
        settings: &mut crate::game::GameSettings,
    ) -> Result<bool> {
        let mut changed = invert != original;
        if changed {
            let value = Value::integer(i32::from(invert));
            scene
                .tables
                .get_mut(&self.options)
                .unwrap()
                .set_cell(0, 8, &value, params)?;
            settings.on_table_write(self.options, 0, 8, &value);
        }
        for col in 0..6 {
            let Some(value) = scene.tables[&self.keys].cell_value(0, col, params)? else {
                return Ok(false);
            };
            if !scene.tables[&self.backups[0]].matches(0, col, 2, &value, params)? {
                continue;
            }
            let Some(row) = scene.tables[&self.catalog].find_row(0, 1, &value, 0, params)? else {
                return Ok(false);
            };
            scene.tables.get_mut(&self.options).unwrap().set_cell(
                0,
                2 + col,
                &Value::integer(row as i32),
                params,
            )?;
            changed = true;
        }
        Ok(!changed || scene.save_database(key, controller))
    }
    fn rebind(
        &self,
        col: usize,
        scan: u8,
        lang: i32,
        s: &mut SceneContext,
        params: &ParameterGraph,
        settings: &mut crate::game::GameSettings,
    ) -> Result<bool> {
        let Some(previous) = s.tables[&self.keys].cell_value(0, col as i32, params)? else {
            return Ok(false);
        };
        let value = Value::word(previous.guid, scan.into());
        let catalog = &s.tables[&self.catalog];
        let Some(row) = catalog.find_row(0, 1, &value, 0, params)? else {
            return Ok(false);
        };
        let Some(name) = catalog.cell_value(row as i32, lang, params)? else {
            return Ok(false);
        };
        s.tables
            .get_mut(&self.keys)
            .unwrap()
            .set_cell(0, col as i32, &value, params)?;
        settings.on_table_write(self.keys, 0, col as i32, &value);
        s.tables
            .get_mut(&self.strings)
            .unwrap()
            .set_cell(0, col as i32, &name, params)?;
        settings.on_table_write(self.strings, 0, col as i32, &name);
        Ok(true)
    }
}
#[derive(Clone, Copy, Default)]
enum InputMode {
    #[default]
    Choose,
    Capture,
    Hide,
}
#[derive(Clone, Default)]
pub(super) struct KeysPage {
    pub active: bool,
    controls: Option<Controls>,
    mode: InputMode,
    row: usize,
    invert: bool,
    original: bool,
    invert_active: bool,
    update_focus: bool,
    choose_next: bool,
    just_bound: bool,
    hover: Option<u32>,
    held: [bool; 6],
    mouse: bool,
}
impl KeysPage {
    pub(super) fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self::default();
        }
        self.active = active;
    }
    pub(super) fn advance(
        &mut self,
        menu: &Menu,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let ctx = game.context();
        let d = &menu.keys;
        let mut s = ctx.scene.borrow_mut();
        let own = s.resolve(game.key, d.controller)?;
        let owner = s.script_owner(own);
        let group = s.resolve(game.key, d.group)?;
        if matches!(self.mode, InputMode::Hide) {
            group_visible(&mut s, group, false)?;
            drop(s);
            game.request(own, false, false, false)?;
            return Ok(true);
        }
        let open = self.controls.is_none();
        if open {
            self.controls = Some(Controls::read(menu, &s, game.key, p, ctx.parameters)?);
        }
        let ui = self.controls.as_ref().unwrap();
        let material = |s: &mut SceneContext, sprite, index: usize| {
            set_material(s, sprite, &p.read(d.styles[index])?)
        };
        let options = ui.options;
        if open {
            group_visible(&mut s, group, true)?;
            self.invert = s.tables[&options]
                .cell_value(0, 8, ctx.parameters)?
                .is_some_and(|v| v.as_word().is_ok_and(|i| i != 0));
            self.original = self.invert;
            material(&mut s, ui.buttons[usize::from(!self.invert)], 0)?;
            material(&mut s, ui.buttons[usize::from(self.invert)], 2)?;
            ui.backup(&mut s, ctx.parameters, false, game.settings)?;
            let [width, height] = s
                .display_size()
                .ok_or_else(|| Error("missing keyboard option display mode".into()))?;
            for (id, [x, y]) in d.text_offsets {
                p.write(id, Value::floats(VECTOR2, [x * width, y * height]))?;
            }
            ui.text(d, &s, p, ctx.parameters)?;
            for label in &d.labels {
                label.show(&mut s, game.key, p)?;
            }
        }
        let hover = s.pick_2d(s.mouse_position)?;
        let mouse = input.mouse_button(0);
        let click = mouse && !self.mouse;
        let held = [208, 200, 28, 1, 203, 205].map(|k| input.key_held(k));
        let pressed: [bool; 6] = std::array::from_fn(|i| held[i] && !self.held[i]);
        let sound = p.read_with(menu.navigation.sounds, Value::object_id)?;
        let ping = |game: &mut ActionHost<'_, _>| menu_message(game, owner, sound, b"Menu_Click");
        let style =
            |s: &mut SceneContext, id, index: usize| set_material(s, id, &p.read(d.styles[index])?);
        let entering_capture = std::mem::take(&mut self.choose_next);
        let mut selected = entering_capture;
        let mut rearmed = std::mem::take(&mut self.just_bound);
        let mut exit = false;
        let mut navigate = matches!(self.mode, InputMode::Choose);
        if navigate {
            // Focus changes immediately. Clicking a field selects it one frame later.
            let previous = self.row;
            let mut update = open;
            if !open && !rearmed {
                if hover != self.hover
                    && let Some(row) = ui.fields.iter().position(|&id| Some(id) == hover)
                {
                    self.row = row;
                    update = true;
                }
                if pressed[0] || pressed[1] {
                    self.row =
                        (self.row + usize::from(pressed[0]) + 8 - usize::from(pressed[1])) % 8;
                    update = true;
                }
                if click
                    && let Some(row) = ui.fields.iter().position(|&id| Some(id) == hover)
                    && row != 6
                {
                    self.row = row;
                    self.choose_next = true;
                    update = true;
                }
                selected |= pressed[2];
                if pressed[3] {
                    ui.backup(&mut s, ctx.parameters, true, game.settings)?;
                    exit = true;
                }
            }
            let focus_notification = std::mem::replace(&mut self.update_focus, update);
            if update {
                let old = if open {
                    s.tables[&ui.rows]
                        .rows
                        .iter()
                        .position(|r| {
                            matches!(
                                r.get(2),
                                Some(ballance_host::assets::table::Cell::Integer(1))
                            )
                        })
                        .unwrap_or(previous)
                } else {
                    previous
                };
                style(&mut s, ui.fields[old], 0)?;
                let table = s.tables.get_mut(&ui.rows).unwrap();
                table.set_cell(old as i32, 2, &Value::integer(0), ctx.parameters)?;
                table.set_cell(self.row as i32, 2, &Value::integer(1), ctx.parameters)?;
                style(&mut s, ui.fields[self.row], 1)?;
            }
            if selected {
                ping(game);
                if self.row < 6 {
                    self.mode = InputMode::Capture;
                    if let Some(sprite) = ui.names[self.row] {
                        style(&mut s, sprite, 3)?;
                    }
                    navigate = false;
                    rearmed = true;
                } else if self.row == 7 {
                    exit = ui.save(
                        &mut s,
                        ctx.parameters,
                        self.invert,
                        self.original,
                        game.key,
                        d.controller,
                        game.settings,
                    )?;
                }
            }
            if self.invert_active && self.row != 6 {
                style(&mut s, ui.buttons[usize::from(!self.invert)], 0)?;
                self.invert_active = false;
            }
            if self.row == 6 && focus_notification {
                style(&mut s, ui.buttons[usize::from(!self.invert)], 1)?;
                self.invert_active = true;
            }
            if self.invert_active {
                let change = if self.invert && pressed[5] {
                    Some(false)
                } else if !self.invert && pressed[4] {
                    Some(true)
                } else if click {
                    ui.buttons
                        .iter()
                        .position(|&id| Some(id) == hover)
                        .map(|i| i == 0)
                } else {
                    None
                };
                if let Some(on) = change {
                    self.invert = on;
                    style(&mut s, ui.buttons[usize::from(on)], 2)?;
                    style(&mut s, ui.buttons[usize::from(!on)], 1)?;
                    ping(game);
                }
            }
        }
        if !navigate && matches!(self.mode, InputMode::Capture) {
            let scan = s.first_buffered_key_press();
            let cancel = pressed[3] || (!rearmed && click);
            let done = if let Some(scan) = scan {
                ui.rebind(
                    self.row,
                    scan,
                    p.read_with(menu.setup.labels.language, Value::as_int)?,
                    &mut s,
                    ctx.parameters,
                    game.settings,
                )?
            } else {
                false
            };
            if cancel || done {
                if let Some(sprite) = ui.names[self.row] {
                    style(&mut s, sprite, 4)?;
                }
                if done {
                    ui.text(d, &s, p, ctx.parameters)?;
                }
                ping(game);
                self.mode = InputMode::Choose;
                self.just_bound = true;
            }
        }
        self.held = held;
        self.hover = if open || rearmed { None } else { hover };
        self.mouse = mouse;
        if exit {
            ping(game);
            let next = s.resolve(game.key, menu.navigation.options.controller)?;
            drop(s);
            game.request(next, true, true, true)?;
            self.mode = InputMode::Hide;
        }
        Ok(true)
    }
}
