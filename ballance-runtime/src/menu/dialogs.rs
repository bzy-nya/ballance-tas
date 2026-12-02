//! Confirmation and game-over pages. Both use two buttons. Only confirmation
//! suspends the calling page and later resumes or reopens it.
use super::Label;
use crate::{FrameInput, Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    scene::{SceneContext, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Buttons {
    pub labels: [Label; 2],
    pub highlight: u32,
    pub normal: u32,
}
impl Buttons {
    fn focus(
        &self,
        yes: bool,
        s: &mut SceneContext,
        key: &str,
        p: &ParameterView<'_>,
    ) -> Result<()> {
        for (index, label) in self.labels.iter().enumerate() {
            let id = s.resolve(key, label.sprite)?;
            let material = if (index == 0) == yes {
                self.highlight
            } else {
                self.normal
            };
            s.object_mut(id)?
                .properties
                .insert("material".into(), p.read(material)?);
        }
        Ok(())
    }
    fn valid(&self, s: &SceneResource) -> bool {
        self.labels.iter().all(|l| l.valid(s))
            && [self.highlight, self.normal]
                .iter()
                .all(|id| s.parameters.entries.contains_key(id))
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dialogs {
    pub confirm: u32,
    pub game_over: u32,
    pub question: Label,
    pub question_text: u32,
    pub choices: Buttons,
    pub game_over_choices: Buttons,
}
impl Dialogs {
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        [self.confirm, self.game_over]
            .iter()
            .all(|id| s.owners.values().any(|o| o.scripts.contains(id)))
            && self.question.valid(s)
            && s.parameters.entries.contains_key(&self.question_text)
            && self.choices.valid(s)
            && self.game_over_choices.valid(s)
    }
    fn buttons(&self, confirm: bool) -> &Buttons {
        if confirm {
            &self.choices
        } else {
            &self.game_over_choices
        }
    }
    pub(super) fn labels(&self, confirm: bool) -> impl Iterator<Item = &Label> {
        self.buttons(confirm)
            .labels
            .iter()
            .chain(confirm.then_some(&self.question))
    }
}
#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Closed,
    Opening,
    Entering,
    Choosing,
    Closing,
}
#[derive(Clone, Default)]
pub(super) struct DialogState {
    pub active: bool,
    phase: Phase,
    previous_page: Option<u32>,
    yes: bool,
    hover: Option<usize>,
    held: [bool; 4],
    down: bool,
}
impl DialogState {
    pub fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self {
                phase: Phase::Opening,
                ..Default::default()
            };
        }
        self.active = active;
    }
    pub fn advance(
        &mut self,
        menu: &super::Menu,
        id: u32,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let d = &menu.dialogs;
        let confirm = id == d.confirm;
        let buttons = d.buttons(confirm);
        let r = game.context();
        let mut s = r.scene.borrow_mut();
        let live = s.resolve(game.key, id)?;
        let _ = s.script_owner(live);
        let send = |target, kind: crate::Signal| crate::DispatchedSignal::single(kind, target);
        match self.phase {
            Phase::Closed => {
                self.active = false;
                return Ok(false);
            }
            Phase::Opening => {
                if confirm {
                    let table = s.resolve(game.key, menu.navigation.dialog)?;
                    if let Some(question) = s.tables[&table].cell_value(0, 0, r.parameters)? {
                        p.write(d.question_text, question)?;
                    }
                    self.previous_page = s.tables[&table]
                        .cell_value(0, 1, r.parameters)?
                        .map(|v| v.object_id())
                        .transpose()?
                        .flatten();
                } else {
                    let background = s.resolve(game.key, menu.navigation.home.background)?;
                    s.set_visibility(background, true, false)?;
                }
                for label in d.labels(confirm) {
                    let sprite = s.resolve(game.key, label.sprite)?;
                    s.set_visibility(sprite, true, false)?;
                    label.show(&mut s, game.key, p)?;
                }
                self.yes = !confirm;
                buttons.focus(self.yes, &mut s, game.key, p)?;
                self.phase = Phase::Entering;
                return Ok(true);
            }
            Phase::Closing => {
                for label in d.labels(confirm) {
                    let sprite = s.resolve(game.key, label.sprite)?;
                    s.set_visibility(sprite, false, false)?;
                }
                drop(s);
                game.request(live, false, false, false)?;
                self.phase = Phase::Closed;
                return Ok(true);
            }
            Phase::Entering | Phase::Choosing => {}
        }
        let first = matches!(self.phase, Phase::Entering);
        self.phase = Phase::Choosing;
        let down = input.mouse_button(0);
        let picked = s.pick_2d(s.mouse_position)?;
        let hover = picked.and_then(|id| {
            buttons
                .labels
                .iter()
                .position(|l| s.resolve(game.key, l.sprite) == Ok(id))
        });
        let codes = if confirm {
            [203, 205, 28, 1]
        } else {
            [200, 208, 28, 1]
        };
        let held = codes.map(|key| input.key_held(key));
        let [prev, next, enter, escape] = std::array::from_fn(|i| held[i] && !self.held[i]);
        let focus = if let Some(index) = hover.filter(|_| hover != self.hover) {
            Some(index == 0)
        } else if prev || next {
            Some(if confirm { prev } else { !self.yes })
        } else {
            None
        };
        if let Some(yes) = focus {
            self.yes = yes;
            buttons.focus(yes, &mut s, game.key, p)?;
            if confirm && let Some(sound) = p.read_with(menu.navigation.sounds, Value::object_id)? {
                game.send_signal(send(sound, crate::Signal::MenuClick));
            }
        }
        let choice = if !first && down && !self.down && hover.is_some() {
            hover.map(|i| i == 0)
        } else if !first && enter {
            Some(self.yes)
        } else if !first && confirm && escape {
            Some(false)
        } else {
            None
        };
        self.down = down;
        self.hover = hover;
        self.held = held;
        let Some(yes) = choice else { return Ok(true) };
        let target = self.previous_page;
        if !confirm {
            if let Some(level) = p.read_with(menu.navigation.level, Value::object_id)? {
                game.send_signal(send(
                    level,
                    if yes {
                        crate::Signal::ResetLevel
                    } else {
                        crate::Signal::ExitLevel
                    },
                ));
            }
            if yes {
                let background = s.resolve(game.key, menu.navigation.home.background)?;
                s.set_visibility(background, false, false)?;
            }
            for label in &buttons.labels {
                let sprite = s.resolve(game.key, label.sprite)?;
                s.set_visibility(sprite, false, false)?;
            }
        }
        if let Some(sound) = p.read_with(menu.navigation.sounds, Value::object_id)? {
            game.send_signal(send(sound, crate::Signal::MenuClick));
        }
        drop(s);
        if confirm {
            if let Some(page) = target {
                game.request(page, true, !yes, true)?;
            }
            self.phase = Phase::Closing;
        } else {
            self.phase = Phase::Closed;
            game.request(live, false, false, false)?;
        }
        Ok(true)
    }
}
