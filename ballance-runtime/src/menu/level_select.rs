//! The level picker combines availability from the saved game and the installed levels.
use super::{Label, Menu};
use crate::{FrameInput, Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    scene::{
        SceneContext,
        parameters::{ParameterGraph, ParameterView},
    },
};
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LevelSelect {
    pub controller: u32,
    pub unlocks: u32,
    pub buttons: Vec<Label>,
    pub fonts: [u32; 2],
    pub font_handles: Vec<u32>,
    pub normal: u32,
    pub focused: u32,
    pub locked: u32,
}
impl LevelSelect {
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        s.owners
            .values()
            .any(|o| o.scripts.contains(&self.controller))
            && self.buttons.len() >= 2
            && self.buttons.len() == self.font_handles.len() + 1
            && self.buttons.iter().all(|l| l.valid(s))
            && [self.unlocks, self.normal, self.focused, self.locked]
                .into_iter()
                .chain(self.fonts)
                .chain(self.font_handles.iter().copied())
                .all(|id| s.parameters.entries.contains_key(&id))
    }
}
#[derive(Clone, Default)]
pub(super) struct Selector {
    pub active: bool,
    opening: bool,
    closing: bool,
    keyboard_ready: bool,
    focused: usize,
    hovered: Option<usize>,
    enabled: Vec<bool>,
    held: [bool; 4],
    down: bool,
}
impl Selector {
    pub(super) fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self {
                opening: true,
                ..Default::default()
            };
        }
        self.active = active;
    }
    fn open(
        &mut self,
        menu: &Menu,
        s: &mut SceneContext,
        key: &str,
        p: &mut ParameterView<'_>,
        ctx: &ParameterGraph,
    ) -> Result<()> {
        let d = &menu.level_select;
        let table = s.resolve(key, menu.setup.levels)?;
        if let Some(id) = p.read_with(d.unlocks, Value::object_id)? {
            for i in 0..s.tables[&id].rows.len() as i32 {
                if let Some(v) = s.tables[&id].cell_value(i, 0, ctx)? {
                    s.tables.get_mut(&table).unwrap().set_cell(i, 2, &v, ctx)?;
                }
            }
        }
        let mut highest = None;
        self.enabled.clear();
        for (i, button) in d
            .buttons
            .iter()
            .take(s.tables[&table].rows.len())
            .enumerate()
        {
            let field = |c| -> Result<i32> {
                Ok(s.tables[&table]
                    .cell_value(i as i32, c, ctx)?
                    .map(|v| v.as_int())
                    .transpose()?
                    .unwrap_or(0))
            };
            let visible = field(1)? != 0;
            let enabled = field(2)? != 0 && field(3)? != 0;
            let focus = field(4)?;
            if highest.is_none_or(|(_, v)| v < focus) {
                highest = Some((i, focus));
            }
            self.enabled.push(enabled && visible);
            if !visible {
                continue;
            }
            let sprite = s.resolve(key, button.sprite)?;
            s.set_visibility(sprite, true, false)?;
            let material = if !enabled {
                d.locked
            } else if focus != 0 {
                d.focused
            } else {
                d.normal
            };
            s.object_mut(sprite)?
                .properties
                .insert("material".into(), p.read(material)?);
            if let Some(&handle) = d.font_handles.get(i) {
                p.write(handle, p.read(d.fonts[usize::from(enabled)])?)?;
            }
            button.show(s, key, p)?;
        }
        self.focused = highest.map_or(0, |(n, _)| n);
        Ok(())
    }
    fn keyboard_move(&self, forward: bool) -> usize {
        let len = self.enabled.len();
        if len == 0 {
            return 0;
        }
        let mut next = self.focused;
        for _ in 0..len {
            if forward {
                if next + 1 == len {
                    return 0;
                }
                next += 1;
            } else {
                if next == 0 {
                    return len - 1;
                }
                next -= 1;
            }
            if self.enabled[next] {
                break;
            }
        }
        next
    }
    pub(super) fn advance(
        &mut self,
        menu: &Menu,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let d = &menu.level_select;
        let key = game.key;
        let ctx = game.context();
        let mut s = ctx.scene.borrow_mut();
        let table = s.resolve(key, menu.setup.levels)?;
        let own = s.resolve(key, d.controller)?;
        if self.closing {
            for i in 0..s.tables[&table].rows.len() as i32 {
                if let Some(id) = s.tables[&table]
                    .cell_value(i, 0, ctx.parameters)?
                    .and_then(|v| v.object_id().ok().flatten())
                {
                    s.set_visibility(id, false, false)?;
                }
                s.tables.get_mut(&table).unwrap().set_cell(
                    i,
                    4,
                    &Value::integer(0),
                    ctx.parameters,
                )?;
            }
            s.tables
                .get_mut(&table)
                .unwrap()
                .set_cell(0, 4, &Value::integer(1), ctx.parameters)?;
            drop(s);
            game.request(own, false, false, false)?;
            return Ok(true);
        }
        let first = std::mem::take(&mut self.opening);
        if first {
            self.open(menu, &mut s, key, p, ctx.parameters)?;
        }
        if self.enabled.is_empty() {
            return Ok(false);
        }
        let hover = s.pick_2d(s.mouse_position)?.and_then(|id| {
            d.buttons
                .iter()
                .zip(&self.enabled)
                .position(|(l, &enabled)| enabled && s.resolve(key, l.sprite) == Ok(id))
        });
        let mut next = self.focused;
        if let Some(i) = hover.filter(|_| hover != self.hovered) {
            next = i;
        }
        let down = input.mouse_button(0);
        let mut selected = hover.filter(|_| !first && down && !self.down);
        self.hovered = hover;
        self.down = down;
        if !first {
            let held = [200, 208, 28, 1].map(|k| input.key_held(k));
            let [up, down, enter, esc] = std::array::from_fn(|i| held[i] && !self.held[i]);
            if up || down {
                next = self.keyboard_move(down);
            }
            if self.keyboard_ready && enter {
                selected = Some(next);
            }
            if self.keyboard_ready && esc {
                selected = Some(self.enabled.len() - 1);
            }
            self.keyboard_ready = true;
            self.held = held;
        }
        if self.focused != next {
            for (i, mat, focused) in [(self.focused, d.normal, 0), (next, d.focused, 1)] {
                let id = s.resolve(key, d.buttons[i].sprite)?;
                s.object_mut(id)?
                    .properties
                    .insert("material".into(), p.read(mat)?);
                s.tables.get_mut(&table).unwrap().set_cell(
                    i as i32,
                    4,
                    &Value::integer(focused),
                    ctx.parameters,
                )?;
            }
            self.focused = next;
        }
        let Some(index) = selected else {
            return Ok(true);
        };
        let sender = s.script_owner(own);
        if let Some(sound) = p.read_with(menu.navigation.sounds, Value::object_id)? {
            game.send_to(crate::Signal::MenuClick, sound);
        }
        let back = self.enabled.len() - 1;
        if index == back || index + 1 == d.buttons.len() - 1 {
            let page = if index == back {
                menu.navigation.home.controller
            } else {
                menu.zone.controller
            };
            let id = s.resolve(key, page)?;
            drop(s);
            game.request(id, true, true, true)?;
        } else {
            let bg = s.resolve(key, menu.navigation.home.background)?;
            menu.select_level((index + 1) as i32, sender, &mut s, p, game)?;
            s.set_visibility(bg, false, false)?;
        }
        self.closing = true;
        Ok(true)
    }
}
