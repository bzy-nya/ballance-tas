//! Display mode, vertical sync and clouds share one draft until Graphics is accepted.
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
        timing::{BehaviorRate, FrameRate},
    },
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphicsSettings {
    pub controller: u32,
    pub group: u32,
    pub labels: Vec<Label>,
    pub fields: [u32; 4],
    /// In reading order: resolution arrows, sync choices, cloud choices.
    pub choices: [[u32; 2]; 3],
    pub button_styles: [u32; 3],
    pub cloud_field_styles: [u32; 2],
    pub modes: u32,
    pub settings: u32,
    pub options: u32,
    pub mode_text: u32,
    pub title_offset: u32,
    pub indent: [f32; 2],
}
impl GraphicsSettings {
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        s.groups.contains_key(&self.group)
            && !self.labels.is_empty()
            && self.labels.iter().all(|l| l.valid(s))
            && self
                .fields
                .iter()
                .chain(self.choices.iter().flatten())
                .all(|&id| s.objects.get(id as usize).is_some_and(|o| o.class == 27))
            && self
                .button_styles
                .iter()
                .chain(&self.cloud_field_styles)
                .chain([
                    &self.modes,
                    &self.settings,
                    &self.options,
                    &self.mode_text,
                    &self.title_offset,
                ])
                .all(|id| s.parameters.entries.contains_key(id))
    }
}
#[derive(Clone, Copy, Default)]
struct DisplayOptions {
    mode: i32,
    sync: bool,
    clouds: bool,
}
#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Open,
    Choose,
    Save,
    Hide,
}
#[derive(Clone, Default)]
pub(super) struct GraphicsPage {
    pub active: bool,
    phase: Phase,
    focus: usize,
    row: usize,
    hover: Option<u32>,
    mouse: bool,
    held: [bool; 6],
    original: DisplayOptions,
    draft: DisplayOptions,
}
impl GraphicsPage {
    pub(super) fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self::default();
        }
        self.active = active;
    }
    fn mode(
        &mut self,
        d: &GraphicsSettings,
        scene: &SceneContext,
        modes: u32,
        p: &mut ParameterView<'_>,
        parameters: &ParameterGraph,
    ) -> Result<()> {
        let table = &scene.tables[&modes];
        let number = |column| {
            table
                .cell_value(self.row as i32, column, parameters)?
                .ok_or_else(|| Error("incomplete screen mode".into()))?
                .as_int()
        };
        self.draft.mode = number(0)?;
        p.write(
            d.mode_text,
            Value::text(format!("{} * {}", number(1)?, number(2)?).as_bytes()),
        )
    }
    pub(super) fn advance(
        &mut self,
        menu: &Menu,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let d = &menu.graphics;
        let ctx = game.context();
        let mut s = ctx.scene.borrow_mut();
        let own = s.resolve(game.key, d.controller)?;
        let owner = s.script_owner(own);
        let group = s.resolve(game.key, d.group)?;
        if matches!(self.phase, Phase::Hide) {
            group_visible(&mut s, group, false)?;
            drop(s);
            game.request(own, false, false, false)?;
            return Ok(true);
        }
        let table = |slot| {
            p.read_with(slot, Value::object_id)?
                .ok_or_else(|| Error("missing graphics settings table".into()))
        };
        let modes = table(d.modes)?;
        let options = table(d.options)?;
        let settings = table(d.settings)?;
        let cell = |s: &SceneContext, id, col| {
            s.tables
                .get(&id)
                .ok_or_else(|| Error("missing display settings".into()))?
                .cell_value(0, col, ctx.parameters)?
                .ok_or_else(|| Error("missing display setting".into()))?
                .as_int()
        };
        if matches!(self.phase, Phase::Save) {
            drop(s);
            return self.finish(menu, p, game, true);
        }
        let fields: [u32; 4] = resolve(&s, game.key, d.fields)?;
        let choices = [
            resolve(&s, game.key, d.choices[0])?,
            resolve(&s, game.key, d.choices[1])?,
            resolve(&s, game.key, d.choices[2])?,
        ];
        let styles = [
            p.read(d.button_styles[0])?,
            p.read(d.button_styles[1])?,
            p.read(d.button_styles[2])?,
        ];
        let clouds = [
            p.read(d.cloud_field_styles[0])?,
            p.read(d.cloud_field_styles[1])?,
        ];
        let open = matches!(self.phase, Phase::Open);
        if open {
            group_visible(&mut s, group, true)?;
            let configured = cell(&s, settings, 1)?;
            let table = &s.tables[&modes];
            let row = table.rows.iter().position(|row| {
                row.first() == Some(&ballance_host::assets::table::Cell::Integer(configured))
            });
            let Some(row) = row else {
                return Ok(false);
            };
            self.row = row;
            self.mode(d, &s, modes, p, ctx.parameters)?;
            self.draft.sync = cell(&s, options, 1)? != 0;
            self.draft.clouds = cell(&s, options, 10)? != 0;
            self.original = self.draft;
            for (row, enabled) in [(1, self.draft.sync), (2, self.draft.clouds)] {
                for (i, id) in choices[row].into_iter().enumerate() {
                    set_material(&mut s, id, &styles[if (i == 0) == enabled { 0 } else { 2 }])?;
                }
            }
            let size = s
                .display_size()
                .ok_or_else(|| Error("missing display size".into()))?;
            p.write(
                d.title_offset,
                Value::floats(VECTOR2, [size[0] * d.indent[0], size[1] * d.indent[1]]),
            )?;
            for label in &d.labels {
                label.show(&mut s, game.key, p)?;
            }
            self.phase = Phase::Choose;
        }
        let held = [208, 200, 203, 205, 28, 1].map(|k| input.key_held(k));
        let pressed: [bool; 6] = std::array::from_fn(|i| held[i] && !self.held[i]);
        let hover = s.pick_2d(s.mouse_position)?;
        let mouse = input.mouse_button(0);
        let click = mouse && !self.mouse;
        let mut focus = self.focus;
        if !open {
            let row_hit = |hit| {
                fields.iter().position(|&id| Some(id) == hit).or_else(|| {
                    choices
                        .iter()
                        .position(|pair| pair.iter().any(|&id| Some(id) == hit))
                })
            };
            let new = row_hit(hover);
            if new != row_hit(self.hover)
                && let Some(row) = new
            {
                focus = row;
            }
            focus = (focus + usize::from(pressed[0]) + 4 - usize::from(pressed[1])) % 4;
        }
        let change = focus != self.focus;
        if change || open {
            for i in 0..fields.len() {
                let palette = if i == 2 { &clouds[..] } else { &styles[..] };
                set_material(&mut s, fields[i], &palette[usize::from(focus == i)])?;
            }
            for (i, enabled) in [(1, self.draft.sync), (2, self.draft.clouds)] {
                set_material(
                    &mut s,
                    choices[i][usize::from(!enabled)],
                    &styles[usize::from(focus == i)],
                )?;
            }
        }
        let sound = menu.navigation.sounds;
        let mut clicks = 0;
        if focus == 0 {
            for (i, id) in choices[0].into_iter().enumerate() {
                let over = hover == Some(id);
                let key = held[2 + i];
                if key != self.held[2 + i]
                    || over != (self.hover == Some(id))
                    || ((change || open) && (over || key))
                {
                    let on = if key != self.held[2 + i] { key } else { over };
                    set_material(&mut s, id, &styles[usize::from(on)])?;
                }
                if (key && (change || pressed[2 + i])) || (!change && !open && click && over) {
                    let count = s.tables[&modes].rows.len();
                    self.row = (self.row + if i == 0 { count - 1 } else { 1 }) % count;
                    self.mode(d, &s, modes, p, ctx.parameters)?;
                    clicks += 1;
                }
            }
        } else if focus < 3 {
            let enabled = if focus == 1 {
                &mut self.draft.sync
            } else {
                &mut self.draft.clouds
            };
            let key_select = if *enabled { 3 } else { 2 };
            let target = if held[key_select] && (change || pressed[key_select]) {
                Some(key_select == 2)
            } else if click && !change && !open {
                choices[focus]
                    .iter()
                    .position(|&id| Some(id) == hover)
                    .map(|i| i == 0)
            } else {
                None
            };
            if let Some(yes) = target {
                *enabled = yes;
                set_material(&mut s, choices[focus][usize::from(!yes)], &styles[1])?;
                set_material(&mut s, choices[focus][usize::from(yes)], &styles[2])?;
                clicks += 1;
            }
        }
        let accept = focus == 3
            && ((held[4] && (change || pressed[4]))
                || (!change && click && hover == Some(fields[3])));
        let sound_id = p.read_with(sound, Value::object_id)?;
        for _ in 0..clicks + usize::from(accept || pressed[5]) {
            menu_message(game, owner, sound_id, b"Menu_Click");
        }
        if accept || pressed[5] {
            if accept && self.original.sync != self.draft.sync {
                let timing = &mut s.timing;
                timing.frame_rate = if self.draft.sync {
                    FrameRate::Synchronized
                } else {
                    FrameRate::Limited
                };
                if !self.draft.sync {
                    timing.frame_limit = 60.;
                }
                timing.scale = 1.;
                timing.behavior_rate = BehaviorRate::Synchronized;
                timing.minimum_ms = 1.;
                timing.maximum_ms = 1000.;
                if p.read_with(menu.setup.settings_outputs[1], Value::as_word)? != 0 {
                    let driver = p.read_with(menu.setup.settings_outputs[0], Value::as_int)?;
                    let first = cell(&s, modes, 0)?;
                    if !change_mode(&mut s, driver, first) {
                        return Ok(false);
                    }
                    self.phase = Phase::Save;
                    return Ok(true);
                }
            }
            drop(s);
            return self.finish(menu, p, game, accept);
        }
        self.held = held;
        self.mouse = mouse;
        self.hover = hover;
        self.focus = focus;
        Ok(true)
    }
    fn finish(
        &mut self,
        menu: &Menu,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
        save: bool,
    ) -> Result<bool> {
        let d = &menu.graphics;
        let ctx = game.context();
        let mut s = ctx.scene.borrow_mut();
        if save {
            let Some(options) = p.read_with(d.options, Value::object_id)? else {
                return Ok(false);
            };
            let Some(settings) = p.read_with(d.settings, Value::object_id)? else {
                return Ok(false);
            };
            if !self.save(
                &mut s,
                options,
                settings,
                ctx.parameters,
                game.key,
                d.controller,
                game.settings,
            )? {
                return Ok(false);
            }
            if self.screen_changed()
                && p.read_with(menu.setup.settings_outputs[1], Value::as_word)? != 0
            {
                let driver = p.read_with(menu.setup.settings_outputs[0], Value::as_int)?;
                if !change_mode(&mut s, driver, self.draft.mode) {
                    return Ok(false);
                }
                s.environment
                    .insert("cursor_visible".into(), Value::truth(false));
                let sender = s.script_owner(s.resolve(game.key, d.controller)?);
                menu_message(
                    game,
                    sender,
                    p.read_with(menu.navigation.level, Value::object_id)?,
                    b"Mouse On",
                );
            }
        }
        let next = s.resolve(game.key, menu.navigation.options.controller)?;
        drop(s);
        game.request(next, true, true, true)?;
        self.phase = Phase::Hide;
        Ok(true)
    }
    fn screen_changed(&self) -> bool {
        self.draft.sync != self.original.sync || self.draft.mode != self.original.mode
    }
    fn save(
        &self,
        s: &mut SceneContext,
        options: u32,
        settings: u32,
        parameters: &ParameterGraph,
        key: &str,
        controller: u32,
        game_settings: &mut crate::game::GameSettings,
    ) -> Result<bool> {
        let mut changed = false;
        for (different, tab, col, num) in [
            (
                self.original.sync != self.draft.sync,
                options,
                1,
                i32::from(self.draft.sync),
            ),
            (
                self.original.mode != self.draft.mode,
                settings,
                1,
                self.draft.mode,
            ),
            (
                self.original.clouds != self.draft.clouds,
                options,
                10,
                i32::from(self.draft.clouds),
            ),
        ] {
            if different {
                if col == 10
                    && let Some(sky) = s.find_global(b"SkyLayer", 41)
                {
                    s.set_visibility(sky, self.draft.clouds, false)?;
                }
                let table = s.tables.get_mut(&tab).unwrap();
                let kind = table
                    .cell_value(0, col, parameters)?
                    .ok_or_else(|| Error("missing display option".into()))?
                    .guid;
                let value = Value::word(kind, num as u32);
                table.set_cell(0, col, &value, parameters)?;
                game_settings.on_table_write(tab, 0, col, &value);
                changed = true;
            }
        }
        Ok(!changed || s.save_database(key, controller))
    }
}
fn resolve<const N: usize>(s: &SceneContext, key: &str, ids: [u32; N]) -> Result<[u32; N]> {
    let mut result = [0; N];
    for (v, id) in result.iter_mut().zip(ids) {
        *v = s.resolve(key, id)?;
    }
    Ok(result)
}
fn change_mode(s: &mut SceneContext, driver: i32, mode: i32) -> bool {
    let valid = usize::try_from(driver)
        .ok()
        .and_then(|d| s.system.drivers.get(d))
        .and_then(|d| usize::try_from(mode).ok().and_then(|i| d.modes.get(i)))
        .is_some_and(|m| m.bpp >= 16);
    if valid {
        s.system.current_driver = driver;
        s.system.current_mode = mode;
    }
    valid
}
