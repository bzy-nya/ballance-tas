//! The credits roll alternates translated text cards and two studio logos.
use super::{Label, Menu, name_entry::Editor};
use crate::{FrameInput, Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{
        parameter::{COLOR, Value},
        scene::SceneResource,
    },
    scene::{SceneContext, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Logo {
    pub sprite: u32,
    pub material: u32,
    pub initial: [f32; 4],
    pub colors: [[f32; 4]; 2],
    pub fade_ms: [f32; 2],
    pub hold_ms: f32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreditFont {
    pub font: u32,
    pub properties: BTreeMap<String, Value>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credits {
    pub controller: u32,
    pub back: Label,
    pub title: Label,
    pub body: Label,
    pub cards: u32,
    pub lines: [u32; 2],
    pub fonts: [CreditFont; 2],
    pub colors: [[f32; 4]; 2],
    pub fade_ms: [f32; 2],
    pub logos: [Logo; 2],
    pub repeat_ms: f32,
    pub password: Vec<u8>,
    pub max_password: usize,
    pub unlocks: u32,
}
impl Credits {
    pub(super) fn labels(&self) -> [&Label; 3] {
        [&self.back, &self.title, &self.body]
    }
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        s.owners
            .values()
            .any(|o| o.scripts.contains(&self.controller))
            && self.labels().into_iter().all(|l| l.valid(s))
            && s.tables.contains_key(&self.cards)
            && s.parameters.entries.contains_key(&self.unlocks)
            && self
                .lines
                .iter()
                .chain(self.fonts.iter().map(|f| &f.font))
                .all(|id| s.parameters.entries.contains_key(id))
            && self.logos.iter().all(|l| {
                s.objects
                    .get(l.sprite as usize)
                    .is_some_and(|o| o.class == 27)
                    && s.objects
                        .get(l.material as usize)
                        .is_some_and(|o| o.class == 30)
            })
            && self
                .fade_ms
                .into_iter()
                .chain(self.logos.iter().flat_map(|l| l.fade_ms))
                .all(|ms| ms.is_finite() && ms > 0.)
            && !self.password.is_empty()
            && self.max_password >= self.password.len()
    }
    fn fade(
        &self,
        card: Card,
        t: f32,
        s: &mut SceneContext,
        key: &str,
        p: &ParameterView<'_>,
    ) -> Result<()> {
        let colors = match card {
            Card::Text(_) => self.colors,
            Card::Logo(i) => self.logos[i].colors,
        };
        let color = Value::floats(
            COLOR,
            (0..4).map(|i| colors[0][i] + (colors[1][i] - colors[0][i]) * t),
        );
        match card {
            Card::Text(_) => {
                for style in &self.fonts {
                    let index = p.read_with(style.font, Value::as_int)?;
                    if let Some(font) = usize::try_from(index).ok().and_then(|i| s.fonts.get_mut(i))
                    {
                        font.properties.extend(style.properties.clone());
                        font.properties.insert("start_color".into(), color.clone());
                    }
                }
            }
            Card::Logo(i) => {
                let id = s.resolve(key, self.logos[i].material)?;
                s.object_mut(id)?.properties.insert("diffuse".into(), color);
            }
        }
        Ok(())
    }
}
#[derive(Clone, Copy)]
enum Card {
    Text(usize),
    Logo(usize),
}
#[derive(Clone, Copy, Default)]
enum Animation {
    #[default]
    Start,
    In(Card, f32),
    Hold(Card, f32),
    Out(Card, f32),
    Next(usize),
    Repeat(f32),
}
#[derive(Clone, Default)]
pub(super) struct CreditsState {
    pub active: bool,
    animation: Animation,
    opening: bool,
    closing: bool,
    editor: Editor,
    editing: bool,
    held: [bool; 2],
    down: bool,
    hold_ms: f32,
}
impl CreditsState {
    pub fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self {
                opening: true,
                editing: true,
                ..Default::default()
            };
        }
        self.active = active;
    }
    fn card(
        &mut self,
        d: &Credits,
        index: usize,
        s: &mut SceneContext,
        key: &str,
        p: &mut ParameterView<'_>,
        ctx: &ballance_host::scene::parameters::ParameterGraph,
    ) -> Result<()> {
        let table = s.resolve(key, d.cards)?;
        let n = s.tables[&table].rows.len();
        let card = if index < n {
            let title = s.tables[&table]
                .cell_value(index as i32, 0, ctx)?
                .unwrap_or_else(|| Value::text([]));
            let text = s.tables[&table]
                .cell_value(index as i32, 1, ctx)?
                .unwrap_or_else(|| Value::text([]));
            self.hold_ms =
                text.string()?.len() as f32 * 50. + 1500. - if index == 0 { 2000. } else { 0. };
            p.write(d.lines[0], title)?;
            p.write(d.lines[1], text)?;
            Card::Text(index)
        } else {
            let logo = index - n;
            let sprite = s.resolve(key, d.logos[logo].sprite)?;
            s.set_visibility(sprite, true, false)?;
            self.hold_ms = d.logos[logo].hold_ms;
            Card::Logo(logo)
        };
        self.animation = Animation::In(card, 0.);
        Ok(())
    }
    fn animate(
        &mut self,
        d: &Credits,
        dt: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let ctx = game.context();
        let mut s = ctx.scene.borrow_mut();
        // Transitions that take effect in one process tick start their new clock at that tick's dt.
        let mut began_cycle = false;
        loop {
            match self.animation {
                Animation::Start => {
                    // An empty deck and a very large timestep can finish both logos in one tick.
                    if began_cycle {
                        break;
                    }
                    began_cycle = true;
                    self.card(d, 0, &mut s, game.key, p, ctx.parameters)?;
                }
                Animation::Next(i) => self.card(d, i, &mut s, game.key, p, ctx.parameters)?,
                Animation::Repeat(t) => {
                    if t + dt < d.repeat_ms {
                        self.animation = Animation::Repeat(t + dt);
                        break;
                    }
                    self.animation = Animation::Start;
                }
                Animation::In(c, t) => {
                    let duration = match c {
                        Card::Text(_) => d.fade_ms[0],
                        Card::Logo(i) => d.logos[i].fade_ms[0],
                    };
                    if t + dt <= duration {
                        d.fade(c, (t + dt) / duration, &mut s, game.key, p)?;
                        self.animation = Animation::In(c, t + dt);
                        break;
                    }
                    self.animation = Animation::Hold(c, 0.);
                }
                Animation::Hold(c, t) => {
                    if t + dt < self.hold_ms {
                        self.animation = Animation::Hold(c, t + dt);
                        break;
                    }
                    self.animation = Animation::Out(c, 0.);
                }
                Animation::Out(c, t) => {
                    let duration = match c {
                        Card::Text(_) => d.fade_ms[1],
                        Card::Logo(i) => d.logos[i].fade_ms[1],
                    };
                    if t + dt <= duration {
                        d.fade(c, 1. - (t + dt) / duration, &mut s, game.key, p)?;
                        self.animation = Animation::Out(c, t + dt);
                        break;
                    }
                    d.fade(c, 0., &mut s, game.key, p)?;
                    match c {
                        Card::Text(i) => {
                            self.animation = Animation::Next(i + 1);
                            break;
                        }
                        Card::Logo(i) => {
                            let sprite = s.resolve(game.key, d.logos[i].sprite)?;
                            s.set_visibility(sprite, false, false)?;
                            if i == 0 {
                                let table = s.resolve(game.key, d.cards)?;
                                let n = s.tables[&table].rows.len();
                                self.card(d, n + 1, &mut s, game.key, p, ctx.parameters)?;
                            } else {
                                self.animation = Animation::Repeat(0.);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
    pub fn advance(
        &mut self,
        menu: &Menu,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let d = &menu.credits;
        let ctx = game.context();
        let mut s = ctx.scene.borrow_mut();
        let live = s.resolve(game.key, d.controller)?;
        let opening = std::mem::take(&mut self.opening);
        if self.closing {
            for id in [
                d.back.sprite,
                d.body.sprite,
                d.logos[0].sprite,
                d.logos[1].sprite,
            ] {
                let id = s.resolve(game.key, id)?;
                s.set_visibility(id, false, false)?;
            }
            drop(s);
            self.animate(d, input.delta_millis(), p, game)?;
            game.request(live, false, false, false)?;
            return Ok(true);
        }
        if opening {
            for l in d.labels() {
                let sprite = s.resolve(game.key, l.sprite)?;
                s.set_visibility(sprite, true, false)?;
                l.show(&mut s, game.key, p)?;
            }
            for logo in &d.logos {
                let id = s.resolve(game.key, logo.material)?;
                s.object_mut(id)?
                    .properties
                    .insert("diffuse".into(), Value::floats(COLOR, logo.initial));
            }
        }
        let held = [28, 1].map(|c| input.key_held(c));
        let down = input.mouse_button(0);
        let click = down
            && !self.down
            && s.pick_2d(s.mouse_position)? == Some(s.resolve(game.key, d.back.sprite)?);
        let leave = !opening && (click || (0..2).any(|k| held[k] && !self.held[k]));
        self.down = down;
        self.held = held;
        if !opening && self.editing {
            if held[0] {
                self.editing = false;
            } else if self.editor.update(input, s.pressed_keys(), d.max_password)
                && self.editor.text == d.password
            {
                if let Some(id) = p.read_with(d.unlocks, Value::object_id)?
                    && let Some(t) = s.tables.get_mut(&id)
                {
                    for row in 0..t.rows.len() {
                        t.set_cell(row as i32, 0, &Value::integer(1), ctx.parameters)?;
                    }
                }
                self.editing = false;
            }
        }
        drop(s);
        self.animate(d, input.delta_millis(), p, game)?;
        if leave {
            let (page, owner) = {
                let s = ctx.scene.borrow();
                (
                    s.resolve(game.key, menu.navigation.home.controller)?,
                    s.script_owner(live),
                )
            };
            game.request(page, true, true, true)?;
            let _ = owner;
            if let Some(sound) = p.read_with(menu.navigation.sounds, Value::object_id)? {
                game.send_to(crate::Signal::MenuClick, sound);
            }
            self.closing = true;
        }
        Ok(true)
    }
}
