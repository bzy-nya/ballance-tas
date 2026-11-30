//! Score clock, life icons and score text for a running level.
use super::energy::Countdown;
use crate::runtime::ActionHost;
use crate::{
    Error, FrameInput, Result,
    host::{Host, LevelEvent},
};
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
    pub timer: Countdown,
    pub initial_values: [u32; 6],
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
        s.tables.contains_key(&self.timer.table)
            && s.tables.contains_key(&self.life_icons)
            && self
                .initial_values
                .into_iter()
                .chain(self.display.style)
                .chain(self.display.extents)
                .chain([
                    self.life_group,
                    self.icon_sprite,
                    self.end_sprite,
                    self.point_sprite,
                    self.point_material,
                    self.timer.elapsed,
                    self.timer.deadline,
                    self.timer.interval,
                    self.timer.points,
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
pub(super) struct ScoreState {
    pub active: bool,
    starting: bool,
    listening: bool,
    table: Option<u32>,
    clock_running: Option<bool>,
    counter_event: Option<LevelEvent>,
    extra: bool,
    subtract: bool,
    ball_off: bool,
    points_flash: bool,
    lose_after: Option<f32>,
    flash: Option<f32>,
    icons: Vec<u32>,
    deadline_ms: f32,
    interval_ms: Option<f32>,
    text_target: Option<u32>,
    displayed_points: Option<i32>,
}
impl ScoreState {
    pub fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self {
                starting: true,
                ..Self::default()
            };
        }
        self.active = active;
    }
    pub fn receive(&mut self, signal: crate::Signal) -> bool {
        if !self.listening {
            return false;
        }
        use crate::Signal;
        match signal {
            Signal::LifeUp => self.extra = true,
            Signal::SubLife => self.subtract = true,
            Signal::BallOff => self.ball_off = true,
            Signal::Extrapoint => self.points_flash = true,
            Signal::PauseLevel => self.clock_running = Some(false),
            Signal::UnpauseLevel => self.clock_running = Some(true),
            Signal::CounterInactive => {
                self.clock_running = Some(false);
                self.counter_event = Some(LevelEvent::CounterInactive);
            }
            Signal::CounterActive => {
                self.clock_running = Some(true);
                self.counter_event = Some(LevelEvent::CounterActive);
            }
            _ => return false,
        }
        true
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
        if let Some(id) = p.read_with(d.end_sprite, Value::object_id)? {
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
    pub fn advance(
        &mut self,
        d: &Scoreboard,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let table = match self.table {
            Some(id) => id,
            None => {
                let id = game.context().global(d.timer.table)?;
                self.table = Some(id);
                id
            }
        };
        let value = |game: &ActionHost<'_, _>, col| {
            game.scene.borrow().tables[&table]
                .cell_value(0, col, game.parameters)?
                .ok_or_else(|| Error("missing energy settings".into()))
        };
        let started = std::mem::take(&mut self.starting);
        if started {
            for (col, slot) in d.initial_values.into_iter().enumerate() {
                p.write(slot, value(game, col as i32)?)?;
            }
            self.deadline_ms = 0.0;
            self.interval_ms = Some(super::energy::read_interval(p, &d.timer)?);
            d.display.show(p, game)?;
            let rows = game.context().global(d.life_icons)?;
            let mut scene = game.scene.borrow_mut();
            scene.restore_initial(rows)?;
            let group = scene.create(23, b"LifeBalls".to_vec(), game.key, true)?;
            drop(scene);
            let kind = p.read(d.life_group)?.guid;
            p.write(d.life_group, Value::object(kind, Some(group)))?;
            let lives = value(game, 1)?.as_int()?;
            for _ in 0..lives {
                self.add_icon(d, p, game)?;
            }
            self.edge(d, p, game)?;
            self.listening = true;
        }
        if std::mem::take(&mut self.extra) {
            let new = value(game, 1)?.as_int()?.wrapping_add(1);
            game.set_table_cell(table, 0, 1, &Value::integer(new))?;
            game.stats.energy_life_grants += 1;
            self.add_icon(d, p, game)?;
            self.edge(d, p, game)?;
        }
        if std::mem::take(&mut self.ball_off) {
            self.lose_after = Some(0.);
        }
        if let Some(elapsed) = &mut self.lose_after {
            *elapsed += input.delta_millis();
            if *elapsed >= 2000. {
                self.subtract = true;
                self.lose_after = None;
            }
        }
        if std::mem::take(&mut self.subtract) && value(game, 1)?.as_int()? >= 0 {
            game.stats.energy_life_losses += 1;
            self.remove_icon(d, game)?;
            self.edge(d, p, game)?;
        }
        if std::mem::take(&mut self.points_flash) {
            self.flash = Some(0.);
        }
        if let Some(t) = &mut self.flash {
            *t += input.delta_millis();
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
        if let Some(event) = self.counter_event.take() {
            game.host.level_event(event, &game.context())?;
        }
        let interval = match self.interval_ms {
            Some(v) => v,
            None => {
                let v = super::energy::read_interval(p, &d.timer)?;
                self.interval_ms = Some(v);
                v
            }
        };
        let hud_sample = {
            let mut scene = game.scene.borrow_mut();
            let pre_sample = (!started && scene.hud_render_bindings())
                .then(|| {
                    scene.tables[&table]
                        .cell_value(0, 0, game.parameters)?
                        .ok_or_else(|| Error("missing energy settings".into()))?
                        .as_word()
                })
                .transpose()?;
            // The clock publishes this frame before pause/resume messages take effect.
            let clock = &mut scene.toolbox_timer;
            if started {
                *clock = Default::default();
            }
            let elapsed = clock.sample(input.delta_millis());
            if let Some(running) = self.clock_running.take().or(started.then_some(false)) {
                clock.running = running;
            }
            game.stats.energy_frames += 1;
            game.stats.energy_polls += 1;
            game.stats.delay_polls += 1;
            if super::energy::deadline_reached(elapsed, self.deadline_ms) {
                self.deadline_ms += interval;
                let id = game.progress.energy_table().unwrap_or(table);
                if let Some(tbl) = scene.tables.get_mut(&id)
                    && let Some(&ballance_host::assets::table::Cell::Integer(mut points)) =
                        tbl.rows.first().and_then(|row| row.first())
                    && points != 0
                {
                    points = points.wrapping_sub(1);
                    let value = Value::integer(points);
                    tbl.set_cell(0, 0, &value, game.parameters)?;
                    game.progress.on_table_write(id, 0, 0, &value);
                    game.stats.energy_deductions += 1;
                }
            }
            if started && scene.hud_render_bindings() {
                Some(
                    scene.tables[&table]
                        .cell_value(0, 0, game.parameters)?
                        .ok_or_else(|| Error("missing energy settings".into()))?
                        .as_word()?,
                )
            } else {
                pre_sample
            }
        };
        if let Some(word) = hud_sample {
            p.write_word(d.display.sample, INT, word)?;
            let points = word as i32;
            if self.displayed_points != Some(points) {
                let target = match self.text_target {
                    Some(id) => Some(id),
                    None => {
                        let resolved = p.resolve_data_target(d.display.style[1])?;
                        self.text_target = resolved;
                        resolved
                    }
                };
                if let Some(target) = target {
                    p.write_context(target, Value::text(points.to_string()))?;
                }
                self.displayed_points = Some(points);
            }
        }
        Ok(true)
    }
}
