//! The settlement screen counts the level bonus, remaining time points and extra lives.
use super::{CreditFont, Label, Menu, group_visible, menu_message};
use crate::{Error, FrameInput, Result, host::Host, music, runtime::ActionHost};
use ballance_host::{
    assets::{
        parameter::{COLOR, VECTOR2, Value},
        scene::SceneResource,
    },
    scene::{
        SceneContext,
        parameters::{ParameterGraph, ParameterView},
    },
};
use serde::{Deserialize, Serialize};

type Colors = [[f32; 4]; 2];
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScoreFade {
    pub font: CreditFont,
    /// Start and shadow font colors, then the highlight and background materials.
    pub colors: [Colors; 4],
    pub duration: f32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settlement {
    pub controller: u32,
    pub group: u32,
    pub labels: Vec<Label>,
    pub numbers: [u32; 4],
    pub cursor: u32,
    pub positions: [[f32; 2]; 5],
    pub materials: [u32; 3],
    pub fades: [ScoreFade; 2],
    pub energy: u32,
    pub levels: u32,
    pub current_level: u32,
    pub tiers: u32,
    pub tones: [u32; 2],
    pub stage_delay: [f32; 4],
    pub life_delay: f32,
    pub skip_life_delay: f32,
    pub dismiss_ms: f32,
    pub pitch_ms: [f32; 2],
    pub pitch_range: [[f32; 2]; 2],
}
impl Settlement {
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        s.groups.contains_key(&self.group)
            && s.tables.contains_key(&self.tiers)
            && s.objects
                .get(self.cursor as usize)
                .is_some_and(|o| o.class == 27)
            && self
                .materials
                .iter()
                .all(|&id| s.objects.get(id as usize).is_some_and(|o| o.class == 30))
            && self.labels.iter().all(|l| l.valid(s))
            && self
                .numbers
                .iter()
                .chain(&self.tones)
                .chain([&self.energy, &self.levels, &self.current_level])
                .chain(self.fades.iter().map(|f| &f.font.font))
                .all(|id| s.parameters.entries.contains_key(id))
            && self
                .stage_delay
                .iter()
                .chain(&self.pitch_ms)
                .chain([&self.life_delay, &self.skip_life_delay, &self.dismiss_ms])
                .all(|v| v.is_finite() && *v > 0.)
            && self
                .fades
                .iter()
                .all(|f| f.duration.is_finite() && f.duration > 0.)
    }
    fn cursor(&self, row: usize, s: &mut SceneContext, key: &str) -> Result<()> {
        let id = s.resolve(key, self.cursor)?;
        let props = &mut s.object_mut(id)?.properties;
        props.insert(
            "position_2d".into(),
            Value::floats(VECTOR2, self.positions[row]),
        );
        props.insert("homogeneous_coordinates".into(), Value::truth(true));
        Ok(())
    }
    fn fade(
        &self,
        closing: bool,
        elapsed: f32,
        s: &mut SceneContext,
        key: &str,
        p: &ParameterView<'_>,
    ) -> Result<bool> {
        let f = &self.fades[usize::from(closing)];
        let t = (elapsed / f.duration).min(1.);
        let t = if closing { 1. - t } else { t };
        let [text, shadow, highlight, back] = f
            .colors
            .map(|[a, b]| Value::floats(COLOR, (0..4).map(|i| a[i] + (b[i] - a[i]) * t)));
        if let Some(font) = s
            .fonts
            .get_mut(p.read_with(f.font.font, Value::as_word)? as usize)
        {
            font.properties.extend(f.font.properties.clone());
            font.properties.insert("start_color".into(), text.clone());
            font.properties.insert("shadow_color".into(), shadow);
        }
        for (id, color) in self.materials.into_iter().zip([highlight, back, text]) {
            let material = s.resolve(key, id)?;
            s.object_mut(material)?
                .properties
                .insert("diffuse".into(), color);
        }
        Ok(elapsed > f.duration)
    }
}
#[derive(Clone, Copy, Default)]
enum Stage {
    #[default]
    Opening,
    FadeIn(f32),
    ReadBonus,
    StartCounting,
    Delay {
        next: usize,
        elapsed: f32,
    },
    TimePoints {
        tier: usize,
    },
    Life,
    PlayLifeTone,
    LifeDelay(f32),

    Wait(f32),
    FadeOut(f32),
    Close,
    Idle,
}
#[derive(Clone, Copy, Default)]
enum LifeCleanup {
    #[default]
    None,
    Start,
    Waiting {
        remaining: i32,
        elapsed: f32,
    },
}
#[derive(Clone, Default)]
pub(super) struct ScorePage {
    pub active: bool,
    stage: Stage,
    /// The score display and sound pitches each update once per frame, including during fades.
    shown: [i32; 4],
    final_parts: [i32; 3],
    life_bonus: i32,
    remaining_time: i32,
    lives: i32,
    pitch: [Option<f32>; 2],
    beat: u8,
    cleanup: LifeCleanup,
    reveal_next: bool,
    last_time_step: Option<usize>,
    held: [bool; 3],
}
impl ScorePage {
    pub(super) fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self::default();
        }
        self.active = active;
    }
    fn number(
        &mut self,
        d: &Settlement,
        slot: usize,
        value: i32,
        p: &mut ParameterView<'_>,
    ) -> Result<()> {
        self.shown[slot] = value;
        p.write(d.numbers[slot], Value::text(value.to_string().as_bytes()))
    }
    pub(super) fn advance(
        &mut self,
        menu: &Menu,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let d = &menu.score;
        let ctx = game.context();
        let mut s = ctx.scene.borrow_mut();
        let own = s.resolve(game.key, d.controller)?;
        let sender = s.script_owner(own);
        let group = s.resolve(game.key, d.group)?;
        let id = |param| p.read_with(param, Value::object_id);
        let sound = id(menu.navigation.sounds)?;
        let actors = id(menu.navigation.gameplay)?;
        let tone = [id(d.tones[0])?, id(d.tones[1])?];
        let energy = id(d.energy)?;
        let level = id(d.current_level)?;
        let levels = id(d.levels)?;
        let tiers = s.resolve(game.key, d.tiers)?;
        let dt = input.delta_millis();
        let held = [1, 28, 57].map(|k| input.key_held(k));
        let pressed = held.iter().zip(self.held).any(|(on, was)| *on && !was);
        self.held = held;
        let dong = |g: &mut ActionHost<'_, _>| menu_message(g, sender, sound, b"Menu_Dong");
        let sub_life = |g: &mut ActionHost<'_, _>| menu_message(g, sender, actors, b"Sub Life");
        let integer = |s: &SceneContext, id: Option<u32>, row, col| -> Result<Option<i32>> {
            let Some(table) = id.and_then(|n| s.tables.get(&n)) else {
                return Ok(None);
            };
            table
                .cell_value(row, col, ctx.parameters)?
                .map(|v| v.as_int())
                .transpose()
        };
        let set = |s: &mut SceneContext,
                   progress: &mut crate::LevelProgress,
                   id: Option<u32>,
                   col,
                   value: i32|
         -> Result<()> {
            if let Some(n) = id
                && let Some(table) = s.tables.get_mut(&n)
            {
                let v = Value::integer(value);
                table.set_cell(0, col, &v, ctx.parameters)?;
                progress.on_table_write(n, 0, col, &v);
            }
            Ok(())
        };
        if matches!(self.stage, Stage::Opening) {
            group_visible(&mut s, group, true)?;
            d.cursor(0, &mut s, game.key)?;
            for i in 0..4 {
                self.number(d, i, 0, p)?;
            }
            for l in &d.labels {
                l.show(&mut s, game.key, p)?;
            }
            self.stage = Stage::FadeIn(0.);
        }
        // Level bonus and successive life payouts run before the total is displayed.
        // Time-point increments and the first life payout appear in the total on the next frame.
        let before = self.stage;
        self.total(d, p)?;
        let revealing = std::mem::take(&mut self.reveal_next);
        let skip = !revealing
            && pressed
            && matches!(
                before,
                Stage::StartCounting
                    | Stage::Delay { .. }
                    | Stage::TimePoints { .. }
                    | Stage::Life
                    | Stage::PlayLifeTone
                    | Stage::LifeDelay(_)
            );
        if skip {
            dong(game);
            self.reveal_next = true;
        }
        match self.stage {
            Stage::FadeIn(t) => {
                self.stage = if d.fade(false, t + dt, &mut s, game.key, p)? {
                    Stage::ReadBonus
                } else {
                    Stage::FadeIn(t + dt)
                };
            }
            Stage::ReadBonus => {
                let Some(n) = integer(&s, level, 0, 0)? else {
                    return Ok(false);
                };
                let (Some(bonus), Some(time), Some(lives), Some(unit)) = (
                    integer(&s, levels, n - 1, 6)?,
                    integer(&s, energy, 0, 0)?,
                    integer(&s, energy, 0, 1)?,
                    integer(&s, energy, 0, 5)?,
                ) else {
                    return Ok(false);
                };
                self.final_parts = [bonus, time, lives.wrapping_mul(unit)];
                self.stage = Stage::StartCounting;
            }
            _ => {}
        }
        self.tick_pitches(d, tone, &mut s, dt);
        if !matches!(before, Stage::ReadBonus)
            && (!skip && !revealing
                || matches!(before, Stage::TimePoints { .. } | Stage::PlayLifeTone))
        {
            self.advance_count(
                d, &mut s, p, game, dt, energy, tiers, tone, sender, sound, actors,
            )?;
        }
        if matches!(before, Stage::Delay { next: 0, .. } | Stage::Life) && !revealing {
            self.total(d, p)?;
        }
        if let Some(tier) = self.last_time_step.take() {
            let wait = self.stage;
            self.stage = Stage::TimePoints { tier };
            self.advance_count(
                d, &mut s, p, game, dt, energy, tiers, tone, sender, sound, actors,
            )?;
            self.stage = wait;
        }
        if revealing {
            if let Stage::TimePoints { tier } = self.stage {
                self.last_time_step = Some(tier);
            }
            d.cursor(4, &mut s, game.key)?;
            for (i, v) in self.final_parts.into_iter().enumerate() {
                self.number(d, i, v, p)?;
            }
            set(&mut s, game.progress, energy, 0, 0)?;
            self.remaining_time = 0;
            self.cleanup = LifeCleanup::Start;
            self.stage = Stage::Wait(0.);
        }
        if let LifeCleanup::Start = self.cleanup {
            let remaining = integer(&s, energy, 0, 1)?.unwrap_or_default();
            self.cleanup = if remaining > 0 {
                sub_life(game);
                LifeCleanup::Waiting {
                    remaining: remaining - 1,
                    elapsed: 0.,
                }
            } else {
                LifeCleanup::None
            };
        }
        if let LifeCleanup::Waiting { remaining, elapsed } = self.cleanup {
            self.cleanup = if elapsed >= d.skip_life_delay {
                if remaining > 0 {
                    sub_life(game);
                    LifeCleanup::Waiting {
                        remaining: remaining - 1,
                        elapsed: dt,
                    }
                } else {
                    LifeCleanup::None
                }
            } else {
                LifeCleanup::Waiting {
                    remaining,
                    elapsed: elapsed + dt,
                }
            };
        }
        if let Stage::Wait(t) = self.stage {
            if pressed || t + dt >= d.dismiss_ms {
                if pressed {
                    menu_message(game, sender, sound, b"Menu_Click");
                }
                self.stage = Stage::FadeOut(0.);
            } else {
                self.stage = Stage::Wait(t + dt);
            }
        }
        if let Stage::FadeOut(t) = self.stage {
            self.stage = if d.fade(true, t + dt, &mut s, game.key, p)? {
                set(&mut s, game.progress, level, 5, self.shown[3])?;
                Stage::Close
            } else {
                Stage::FadeOut(t + dt)
            };
        }
        if matches!(self.stage, Stage::Close) && matches!(self.cleanup, LifeCleanup::None) {
            group_visible(&mut s, group, false)?;
            drop(s);
            game.request(own, false, false, false)?;
            self.stage = Stage::Idle;
        }
        Ok(true)
    }
    fn total(&mut self, d: &Settlement, p: &mut ParameterView<'_>) -> Result<()> {
        let [bonus, time, lives, old] = self.shown;
        let total = bonus.wrapping_add(time).wrapping_add(lives);
        if total != old {
            self.number(d, 3, total, p)?;
        }
        Ok(())
    }
    fn tick_pitches(
        &mut self,
        d: &Settlement,
        tones: [Option<u32>; 2],
        s: &mut SceneContext,
        dt: f32,
    ) {
        for i in 0..2 {
            if let Some(t) = self.pitch[i] {
                let elapsed = t + dt;
                let [a, b] = d.pitch_range[i];
                set_pitch(s, &tones, a + (b - a) * (elapsed / d.pitch_ms[i]).min(1.));
                self.pitch[i] = (elapsed <= d.pitch_ms[i]).then_some(elapsed);
            }
        }
    }
    fn advance_count(
        &mut self,
        d: &Settlement,
        s: &mut SceneContext,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
        dt: f32,
        energy: Option<u32>,
        tiers: u32,
        tones: [Option<u32>; 2],
        sender: Option<u32>,
        sound: Option<u32>,
        actors: Option<u32>,
    ) -> Result<()> {
        let params = game.parameters;
        let read = |s: &SceneContext, col| -> Result<i32> {
            energy
                .and_then(|id| s.tables.get(&id))
                .ok_or_else(|| Error("missing score energy table".into()))?
                .cell_value(0, col, params)?
                .ok_or_else(|| Error("missing score value".into()))?
                .as_int()
        };
        let set =
            |s: &mut SceneContext, progress: &mut crate::LevelProgress, col, v| -> Result<()> {
                if let Some(id) = energy
                    && let Some(tab) = s.tables.get_mut(&id)
                {
                    let value = Value::integer(v);
                    tab.set_cell(0, col, &value, params)?;
                    progress.on_table_write(id, 0, col, &value);
                }
                Ok(())
            };
        let dong = |game: &mut ActionHost<'_, _>| menu_message(game, sender, sound, b"Menu_Dong");
        if matches!(self.stage, Stage::StartCounting) {
            self.stage = Stage::Delay {
                next: 0,
                elapsed: 0.,
            };
        }
        if let Stage::Delay { next, elapsed } = self.stage {
            if elapsed + dt < d.stage_delay[next] {
                self.stage = Stage::Delay {
                    next,
                    elapsed: elapsed + dt,
                };
                return Ok(());
            }
            d.cursor(next, s, game.key)?;
            match next {
                0 => {
                    dong(game);
                    self.number(d, 0, self.final_parts[0], p)?;
                    self.stage = Stage::Delay {
                        next: 1,
                        elapsed: dt,
                    };
                    return Ok(());
                }
                1 => {
                    self.remaining_time = read(s, 0)?;
                    self.stage = Stage::TimePoints { tier: 0 };
                    set_pitch(s, &tones, 1.);
                    self.start_tier(d, s, game, 0, tiers, tones, dt)?;
                    if let Some((_, step)) = tier_values(s, tiers, 0, params)?
                        && self.remaining_time < step
                    {
                        self.finish_time(d, s, p, game, energy, dt, sender, sound)?;
                    }
                    return Ok(());
                }
                2 => {
                    set_pitch(s, &tones[..1], 1.);
                    self.lives = read(s, 1)?;
                    self.life_bonus = read(s, 5)?;
                    self.stage = Stage::Life;
                }
                _ => {
                    dong(game);
                    self.stage = Stage::Wait(0.);
                    return Ok(());
                }
            }
        }
        match self.stage {
            Stage::TimePoints { tier } => {
                let Some((limit, step)) = tier_values(s, tiers, tier, params)? else {
                    self.stage = Stage::Idle;
                    return Ok(());
                };
                self.remaining_time = self.remaining_time.wrapping_sub(step);
                set(s, game.progress, 0, self.remaining_time)?;
                let score = self.shown[1].wrapping_add(step);
                self.number(d, 1, score, p)?;
                if score < limit {
                    match self.beat {
                        0 => music::stop(s, tones[0], 0.),
                        1 => {
                            music::play(s, tones[0], false);
                        }
                        2 => music::stop(s, tones[1], 0.),
                        _ => {
                            music::play(s, tones[1], false);
                        }
                    }
                    self.beat = (self.beat + 1) % 4;
                    if self.remaining_time < step {
                        self.finish_time(d, s, p, game, energy, dt, sender, sound)?;
                    }
                } else {
                    self.start_tier(d, s, game, tier + 1, tiers, tones, dt)?;
                    if let Some((_, new_step)) = tier_values(s, tiers, tier + 1, params)?
                        && self.remaining_time < new_step
                    {
                        self.finish_time(d, s, p, game, energy, dt, sender, sound)?;
                    }
                }
            }
            Stage::Life => {
                if self.lives <= 0 {
                    self.number(d, 2, self.final_parts[2], p)?;
                    self.stage = Stage::Delay {
                        next: 3,
                        elapsed: dt,
                    };
                } else {
                    self.lives -= 1;
                    set(s, game.progress, 1, self.lives)?;
                    self.number(d, 2, self.shown[2].wrapping_add(self.life_bonus), p)?;
                    if self.lives > 0 {
                        music::stop(s, tones[0], 0.);
                        self.stage = Stage::PlayLifeTone;
                    } else {
                        dong(game);
                        menu_message(game, sender, actors, b"Sub Life");
                        self.stage = Stage::LifeDelay(dt);
                    }
                }
            }
            Stage::PlayLifeTone => {
                music::play(s, tones[0], false);
                menu_message(game, sender, actors, b"Sub Life");
                self.stage = Stage::LifeDelay(dt);
            }
            Stage::LifeDelay(elapsed) => {
                self.stage = if elapsed + dt >= d.life_delay {
                    Stage::Life
                } else {
                    Stage::LifeDelay(elapsed + dt)
                };
            }
            _ => {}
        }
        Ok(())
    }
    fn start_tier(
        &mut self,
        d: &Settlement,
        s: &mut SceneContext,
        game: &mut ActionHost<'_, impl Host>,
        tier: usize,
        table: u32,
        tones: [Option<u32>; 2],
        dt: f32,
    ) -> Result<()> {
        if tier_values(s, table, tier, game.parameters)?.is_none() {
            self.stage = Stage::Idle;
            return Ok(());
        }
        self.stage = Stage::TimePoints { tier };
        if (1..=2).contains(&tier) {
            let i = tier - 1;
            self.pitch[i] = Some(dt);
            let [a, b] = d.pitch_range[i];
            set_pitch(s, &tones, a + (b - a) * (dt / d.pitch_ms[i]).min(1.));
        }
        Ok(())
    }
    fn finish_time(
        &mut self,
        d: &Settlement,
        s: &mut SceneContext,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
        energy: Option<u32>,
        dt: f32,
        sender: Option<u32>,
        sound: Option<u32>,
    ) -> Result<()> {
        self.number(d, 1, self.final_parts[1], p)?;
        if let Some(id) = energy
            && let Some(tab) = s.tables.get_mut(&id)
        {
            let value = Value::integer(0);
            tab.set_cell(0, 0, &value, game.parameters)?;
            game.progress.on_table_write(id, 0, 0, &value);
        }
        menu_message(game, sender, sound, b"Menu_Dong");
        self.stage = Stage::Delay {
            next: 2,
            elapsed: dt,
        };
        Ok(())
    }
}
fn tier_values(
    s: &SceneContext,
    table: u32,
    tier: usize,
    params: &ParameterGraph,
) -> Result<Option<(i32, i32)>> {
    let tab = &s.tables[&table];
    let (Some(l), Some(n)) = (
        tab.cell_value(tier as i32, 0, params)?,
        tab.cell_value(tier as i32, 1, params)?,
    ) else {
        return Ok(None);
    };
    Ok(Some((l.as_int()?, n.as_int()?)))
}
fn set_pitch(s: &mut SceneContext, tones: &[Option<u32>], value: f32) {
    for id in tones.iter().flatten() {
        if let Some(sound) = s.sounds.get_mut(id) {
            sound.pitch = value;
        }
    }
}
