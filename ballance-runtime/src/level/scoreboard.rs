//! Score presentation. The energy controller owns all game rules.
use crate::runtime::ActionHost;
use crate::{Error, Result, host::Host};
use ballance_host::{
    assets::{
        lifecycle::Dependencies,
        parameter::{COLOR, INT, VECTOR2, Value},
        scene::SceneResource,
    },
    scene::{Font, RenderBinding, SceneContext, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scoreboard {
    pub controller: u32,
    pub display: ScoreText,
    pub life_icons: u32,
    pub life_group: u32,
    pub icon_sprite: u32,
    pub end_sprite: u32,
    pub point_sprite: u32,
    pub point_material: u32,
    pub icon_start: [f32; 2],
    pub edge_start: [f32; 2],
    pub spacing: f32,
    pub copy: Dependencies,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoreText {
    pub sprite: u32,
    pub sample: u32,
    pub font_texture: u32,
    pub glyph_table: u32,
    pub font_name: Vec<u8>,
    pub font_properties: BTreeMap<String, Value>,
    pub font_handle: u32,
    pub style: [u32; 9],
    pub extents: [u32; 2],
    pub flags: u32,
}
impl ScoreText {
    pub(super) fn show(
        &self,
        p: &mut ParameterView<'_>,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let mut scene = game.scene.borrow_mut();
        if let Some(texture) = p.read_with(self.font_texture, Value::object_id)? {
            let mut properties = self.font_properties.clone();
            properties.insert("coordinates".into(), p.read(self.glyph_table)?);
            let font = Font {
                name: self.font_name.clone(),
                texture,
                properties,
            };
            let index = if let Some(i) = scene.fonts.iter().position(|f| f.name == self.font_name) {
                scene.fonts[i] = font;
                i
            } else {
                scene.fonts.push(font);
                scene.fonts.len() - 1
            };
            let kind = p.read(self.font_handle)?.guid;
            p.write(self.font_handle, Value::word(kind, index as u32))?;
        }
        if scene.hud_render_bindings()
            && let Some(target) = p.read_with(self.sprite, Value::object_id)?
        {
            let resolve = |slot| scene.resolve(game.key, slot);
            let binding = RenderBinding {
                target,
                proportional_text: Some(true),
                inputs: self.style.into_iter().map(resolve).collect::<Result<_>>()?,
                outputs: self
                    .extents
                    .into_iter()
                    .map(resolve)
                    .collect::<Result<_>>()?,
                locals: vec![resolve(self.flags)?],
                immediate: p.read_with(self.flags, Value::as_word)? & 256 != 0,
            };
            scene
                .render_bindings
                .insert((game.key.into(), self.sample), binding);
        }
        Ok(())
    }
}
impl Scoreboard {
    pub(crate) fn valid(&self, s: &SceneResource) -> bool {
        s.tables.contains_key(&self.life_icons)
            && self
                .display
                .style
                .into_iter()
                .chain(self.display.extents)
                .chain([
                    self.life_group,
                    self.icon_sprite,
                    self.end_sprite,
                    self.point_sprite,
                    self.point_material,
                    self.display.sample,
                    self.display.flags,
                    self.display.sprite,
                    self.display.glyph_table,
                    self.display.font_handle,
                    self.display.font_texture,
                ])
                .all(|id| s.parameters.entries.contains_key(&id))
    }
}
#[derive(Clone, Default)]
pub(super) struct ScoreHud {
    flash: Option<f32>,
    icons: Vec<u32>,
    hidden: bool,
    text_target: Option<u32>,
    displayed_points: Option<i32>,
}
impl ScoreHud {
    fn start(
        &mut self,
        d: &Scoreboard,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let rows = game.context().global(d.life_icons)?;
        self.hidden = {
            let scene = game.scene.borrow();
            scene.headless_presentation() && !scene.hud_render_bindings()
        };
        if self.hidden {
            game.reserve_life_group(rows)?;
        } else {
            d.display.show(p, game)?;
            let mut scene = game.scene.borrow_mut();
            scene.restore_initial(rows)?;
            let group = scene.create(23, b"LifeBalls".to_vec(), game.key, true)?;
            let kind = p.read(d.life_group)?.guid;
            p.write(d.life_group, Value::object(kind, Some(group)))?;
        }
        Ok(())
    }

    fn advance_flash(
        &mut self,
        d: &Scoreboard,
        p: &ParameterView<'_>,
        game: &ActionHost<'_, impl Host>,
        delta: f32,
        trigger: bool,
    ) -> Result<()> {
        if trigger {
            self.flash = Some(0.);
        }
        if let Some(t) = &mut self.flash {
            *t += delta;
            let f = (*t / 500.).min(1.);
            let mut scene = game.scene.borrow_mut();
            if let Some(id) = p.read_with(d.point_sprite, Value::object_id)? {
                scene.set_visibility(id, f < 1., false)?;
            }
            if let Some(id) = p.read_with(d.point_material, Value::object_id)? {
                scene
                    .object_mut(id)?
                    .properties
                    .insert("diffuse".into(), Value::floats(COLOR, [1., 1., 1., 1. - f]));
            }
            if f >= 1. {
                self.flash = None;
            }
        }
        Ok(())
    }

    fn publish(&mut self, display: &ScoreText, p: &mut ParameterView<'_>, word: u32) -> Result<()> {
        p.write_word(display.sample, INT, word)?;
        let points = word as i32;
        if self.displayed_points != Some(points) {
            let target = match self.text_target {
                Some(id) => Some(id),
                None => {
                    let resolved = p.resolve_data_target(display.style[1])?;
                    self.text_target = resolved;
                    resolved
                }
            };
            if let Some(target) = target {
                p.write_context(target, Value::text(points.to_string()))?;
            }
            self.displayed_points = Some(points);
        }
        Ok(())
    }

    fn position(scene: &mut SceneContext, id: u32, coord: [f32; 2]) -> Result<()> {
        scene
            .object_mut(id)?
            .properties
            .insert("position_2d".into(), Value::floats(VECTOR2, coord));
        Ok(())
    }
    fn add_icon(
        &mut self,
        d: &Scoreboard,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let Some(original) = p.read_with(d.icon_sprite, Value::object_id)? else {
            return Ok(());
        };
        if self.hidden {
            return game.reserve_life_icon(original, &d.copy);
        }
        let id = game.copy_entities(&[original], &d.copy, true, true)?[&original];
        let pos = [
            d.icon_start[0] - (self.icons.len() + 1) as f32 * d.spacing,
            d.icon_start[1],
        ];
        let table = game.context().global(d.life_icons)?;
        let mut scene = game.scene.borrow_mut();
        if let Some(group) = p.read_with(d.life_group, Value::object_id)? {
            scene.insert_group_member(group, id)?;
        }
        scene.set_visibility(id, true, false)?;
        Self::position(&mut scene, id, pos)?;
        let row = scene.insert_table_row(table, None, game.parameters)? as i32;
        let table = scene
            .tables
            .get_mut(&table)
            .ok_or_else(|| Error("missing life icons".into()))?;
        table.set_cell(
            row,
            0,
            &Value::object(ballance_host::assets::parameter::OBJECT, Some(id)),
            game.parameters,
        )?;
        table.set_cell(row, 1, &Value::floats(VECTOR2, pos), game.parameters)?;
        self.icons.push(id);
        Ok(())
    }
    fn remove_icon(&mut self, d: &Scoreboard, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        if self.hidden {
            game.retire_life_icon();
            return Ok(());
        }
        let Some(icon) = self.icons.pop() else {
            return Ok(());
        };
        let table = game.context().global(d.life_icons)?;
        let mut scene = game.scene.borrow_mut();
        scene.set_visibility(icon, false, false)?;
        let removed = scene
            .tables
            .get_mut(&table)
            .ok_or_else(|| Error("missing life icons".into()))?
            .rows
            .pop();
        drop(scene);
        if let Some(row) = removed {
            game.retire_table_cells(table, row);
        }
        Ok(())
    }
    fn edge(
        &self,
        d: &Scoreboard,
        p: &ParameterView<'_>,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if !self.hidden
            && let Some(id) = p.read_with(d.end_sprite, Value::object_id)?
        {
            Self::position(
                &mut game.scene.borrow_mut(),
                id,
                [
                    d.edge_start[0] - self.icons.len() as f32 * d.spacing,
                    d.edge_start[1],
                ],
            )?;
        }
        Ok(())
    }
}

impl ScoreHud {
    pub(super) fn apply(
        &mut self,
        effect: super::energy::ScoreEffect,
        d: &Scoreboard,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        use super::energy::ScoreEffect::*;
        match effect {
            Start => self.start(d, p, game),
            AddIcon => self.add_icon(d, p, game),
            RemoveIcon => self.remove_icon(d, game),
            Edge => self.edge(d, p, game),
            Flash(dt, trigger) if !self.hidden => self.advance_flash(d, p, game, dt, trigger),
            Display(points) if !self.hidden && game.scene.borrow().hud_render_bindings() => {
                self.publish(&d.display, p, points as u32)
            }
            _ => Ok(()),
        }
    }
}
