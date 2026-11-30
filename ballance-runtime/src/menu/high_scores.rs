//! Browse the ten stored scores for each level.
use super::{Label, Menu};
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
pub struct ScoreRow {
    pub name: Label,
    pub points: Label,
    pub name_text: u32,
    pub points_text: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HighScores {
    pub controller: u32,
    pub back: Label,
    pub title: Label,
    pub arrows: [u32; 2],
    pub materials: [u32; 2],
    pub sprites: u32,
    pub rows: Vec<ScoreRow>,
    pub titles: [u32; 2],
    pub back_text: u32,
    pub heading: u32,
    pub title_text: u32,
    pub indent: [f32; 2],
    pub name_offset: u32,
}
impl HighScores {
    pub(super) fn labels(&self) -> impl Iterator<Item = &Label> {
        [&self.back, &self.title]
            .into_iter()
            .chain(self.rows.iter().flat_map(|r| [&r.name, &r.points]))
    }
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        s.owners
            .values()
            .any(|o| o.scripts.contains(&self.controller))
            && s.tables.contains_key(&self.sprites)
            && self
                .arrows
                .iter()
                .all(|&id| s.objects.get(id as usize).is_some_and(|o| o.class == 27))
            && !self.rows.is_empty()
            && self.labels().all(|l| l.valid(s))
            && self
                .titles
                .into_iter()
                .chain(self.materials)
                .chain([
                    self.back_text,
                    self.heading,
                    self.title_text,
                    self.name_offset,
                ])
                .chain(self.rows.iter().flat_map(|r| [r.name_text, r.points_text]))
                .all(|id| s.parameters.entries.contains_key(&id))
    }
    fn visibility(
        &self,
        on: bool,
        s: &mut SceneContext,
        key: &str,
        p: &ParameterGraph,
    ) -> Result<()> {
        for local in [self.back.sprite, self.title.sprite]
            .into_iter()
            .chain(self.arrows)
        {
            let id = s.resolve(key, local)?;
            s.set_visibility(id, on, false)?;
        }
        let id = s.resolve(key, self.sprites)?;
        for row in 0..s.tables[&id].rows.len() as i32 {
            for col in 0..2 {
                if let Some(v) = s.tables[&id].cell_value(row, col, p)?
                    && let Some(sprite) = v.object_id()?
                {
                    s.set_visibility(sprite, on, false)?;
                }
            }
        }
        Ok(())
    }
    fn display(
        &self,
        level: i32,
        menu: &Menu,
        s: &mut SceneContext,
        key: &str,
        p: &mut ParameterView<'_>,
        ctx: &ParameterGraph,
    ) -> Result<()> {
        let mut title = p.read(self.heading)?.string()?.to_vec();
        title.extend(level.to_string().bytes());
        p.write(self.title_text, Value::text(title))?;
        let registry = s.resolve(key, menu.setup.high_scores)?;
        let Some(table) = s.tables[&registry]
            .cell_value(level - 1, 0, ctx)?
            .and_then(|v| v.object_id().ok().flatten())
        else {
            return Ok(());
        };
        for (i, line) in self.rows.iter().enumerate() {
            let t = &s.tables[&table];
            let Some(name) = t.cell_value(i as i32, 0, ctx)? else {
                break;
            };
            let Some(points) = t.cell_value(i as i32, 1, ctx)? else {
                break;
            };
            p.write(line.name_text, name)?;
            p.write(line.points_text, Value::text(points.as_int()?.to_string()))?;
            line.name.show(s, key, p)?;
            line.points.show(s, key, p)?;
        }
        Ok(())
    }
}
#[derive(Clone, Default)]
pub(super) struct ScoresPage {
    pub active: bool,
    opening: bool,
    closing: bool,
    ready: bool,
    level: i32,
    held: [bool; 4],
    hovered: [bool; 2],
    down: bool,
}
impl ScoresPage {
    pub(super) fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self {
                opening: true,
                ..Default::default()
            };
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
        let d = &menu.high_scores;
        let ctx = game.context();
        let mut s = ctx.scene.borrow_mut();
        let own = s.resolve(game.key, d.controller)?;
        let click = p
            .read_with(menu.navigation.sounds, Value::object_id)?
            .map(|target| crate::DispatchedSignal::single(crate::Signal::MenuClick, target));
        if self.closing {
            d.visibility(false, &mut s, game.key, ctx.parameters)?;
            drop(s);
            game.request(own, false, false, false)?;
            return Ok(true);
        }
        let first = std::mem::take(&mut self.opening);
        let dialog = s.resolve(game.key, menu.navigation.dialog)?;
        let arrows = [
            s.resolve(game.key, d.arrows[0])?,
            s.resolve(game.key, d.arrows[1])?,
        ];
        if first {
            d.visibility(true, &mut s, game.key, ctx.parameters)?;
            for id in arrows {
                s.object_mut(id)?
                    .properties
                    .insert("material".into(), p.read(d.materials[0])?);
            }
            let size = s
                .display_size()
                .ok_or_else(|| Error("missing screen size for high scores".into()))?;
            p.write(
                d.name_offset,
                Value::floats(VECTOR2, [d.indent[0] * size[0], d.indent[1] * size[1]]),
            )?;
            let mode = s.tables[&dialog].cell_value(0, 0, ctx.parameters)?;
            let title = match mode.as_ref().map(Value::string).transpose()? {
                Some(b"next") => d.titles[0],
                Some(b"back") => d.titles[1],
                _ => return Ok(false),
            };
            p.write(d.back_text, p.read(title)?)?;
            d.back.show(&mut s, game.key, p)?;
            d.title.show(&mut s, game.key, p)?;
            let current = p.read_with(menu.navigation.current_level, Value::object_id)?;
            self.level = if let Some(id) = current {
                s.tables[&id]
                    .cell_value(0, 0, ctx.parameters)?
                    .map(|v| v.as_int())
                    .transpose()?
                    .unwrap_or(1)
            } else {
                1
            };
            self.ready = true;
        }
        if !self.ready {
            return Ok(false);
        }
        let count = s.tables[&s.resolve(game.key, menu.setup.high_scores)?]
            .rows
            .len() as i32;
        if count < 1 {
            return Ok(false);
        }
        if self.level < 1 || self.level > count {
            self.level = 1;
        }
        let held = [205, 203, 28, 1].map(|k| input.key_held(k));
        let pressed: [bool; 4] = std::array::from_fn(|i| held[i] && !self.held[i]);
        let picked = s.pick_2d(s.mouse_position)?;
        let hovered = arrows.map(|id| Some(id) == picked);
        let down = input.mouse_button(0);
        let press_mouse = down && !self.down && !first;
        let mut changed = false;
        for i in 0..2 {
            let mouse_delta = hovered[i] != self.hovered[i];
            let keyboard_delta = held[i] != self.held[i];
            if mouse_delta || keyboard_delta {
                let focus = if keyboard_delta { held[i] } else { hovered[i] };
                s.object_mut(arrows[i])?
                    .properties
                    .insert("material".into(), p.read(d.materials[usize::from(focus)])?);
            }
            if pressed[i] || (hovered[i] && press_mouse) {
                let step = if i == 0 { 1 } else { -1 };
                self.level = (self.level - 1 + step).rem_euclid(count) + 1;
                changed = true;
            }
        }
        if changed && let Some(sound) = click {
            game.send_signal(sound);
        }
        if changed || first {
            d.display(self.level, menu, &mut s, game.key, p, ctx.parameters)?;
        }
        self.down = down;
        self.hovered = hovered;
        self.held = held;
        let back = s.resolve(game.key, d.back.sprite)?;
        if !first && (pressed[2] || pressed[3] || (press_mouse && picked == Some(back))) {
            let page = s.tables[&dialog]
                .cell_value(0, 1, ctx.parameters)?
                .map(|v| v.object_id())
                .transpose()?
                .flatten();
            drop(s);
            if let Some(page) = page {
                game.request(page, true, true, true)?;
            }
            if let Some(sound) = click {
                game.send_signal(sound);
            }
            self.closing = true;
        }
        Ok(true)
    }
}
