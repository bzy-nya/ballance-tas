//! The sound options page previews a new volume and saves it when the player accepts.
use super::{Label, Menu};
use crate::{Error, FrameInput, Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{
        parameter::{PERCENTAGE, STRING, VECTOR2, Value},
        scene::SceneResource,
    },
    scene::{SceneContext, parameters::ParameterView, value::convert},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioSettings {
    pub controller: u32,
    pub group: u32,
    pub labels: [Label; 4],
    pub arrows: [u32; 2],
    pub styles: [u32; 2],
    pub settings: u32,
    pub cue: u32,
    pub volume_text: u32,
    pub title_offset: u32,
    pub indent: [f32; 2],
}
impl AudioSettings {
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        s.owners
            .values()
            .any(|o| o.scripts.contains(&self.controller))
            && s.groups.contains_key(&self.group)
            && self.labels.iter().all(|l| l.valid(s))
            && self
                .arrows
                .iter()
                .all(|&i| s.objects.get(i as usize).is_some_and(|o| o.class == 27))
            && self
                .styles
                .into_iter()
                .chain([self.settings, self.cue, self.volume_text, self.title_offset])
                .all(|i| s.parameters.entries.contains_key(&i))
    }
    fn text(&self, vol: f32, p: &mut ParameterView<'_>) -> Result<()> {
        p.write(
            self.volume_text,
            convert(&Value::real(PERCENTAGE, vol), STRING)?,
        )
    }
}
#[derive(Clone, Default)]
pub(super) struct AudioPage {
    pub active: bool,
    opening: bool,
    closing: bool,
    confirm: bool,
    hover: Option<u32>,
    held: [bool; 6],
    mouse: bool,
    volume: i32,
    initial: i32,
    preview: bool,
}
impl AudioPage {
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
        let d = &menu.audio;
        let ctx = game.context();
        let key = game.key;
        let mut s = ctx.scene.borrow_mut();
        let own = s.resolve(key, d.controller)?;
        let group = s.resolve(key, d.group)?;
        let settings = p.read_with(d.settings, Value::object_id)?;
        let sample = p.read_with(d.cue, Value::object_id)?;
        if self.closing {
            for sprite in s.object(group)?.group.clone() {
                s.set_visibility(sprite, false, false)?;
            }
            drop(s);
            game.request(own, false, false, false)?;
            return Ok(true);
        }
        let open = std::mem::take(&mut self.opening);
        if open {
            for sprite in s.object(group)?.group.clone() {
                s.set_visibility(sprite, true, false)?;
            }
            let Some(value) = settings
                .and_then(|id| s.tables.get(&id))
                .map(|t| t.cell_value(0, 0, ctx.parameters))
                .transpose()?
                .flatten()
            else {
                return Ok(false);
            };
            let amplitude = value.float()?;
            self.volume = (amplitude * 100.) as i32;
            self.initial = self.volume;
            d.text(amplitude, p)?;
            let size = s
                .display_size()
                .ok_or_else(|| Error("missing screen size for sound menu".into()))?;
            p.write(
                d.title_offset,
                Value::floats(VECTOR2, [size[0] * d.indent[0], size[1] * d.indent[1]]),
            )?;
            for l in &d.labels {
                l.show(&mut s, key, p)?;
            }
        }
        let held = [208, 200, 205, 203, 28, 1].map(|k| input.key_held(k));
        let pressed: [bool; 6] = std::array::from_fn(|i| held[i] && !self.held[i]);
        let hover = s.pick_2d(s.mouse_position)?;
        let back = s.resolve(key, d.labels[1].sprite)?;
        let field = s.resolve(key, d.labels[3].sprite)?;
        let arrows = [s.resolve(key, d.arrows[0])?, s.resolve(key, d.arrows[1])?];
        let down = input.mouse_button(0);
        let click = down && !self.mouse;
        let mut confirm = self.confirm;
        if !open {
            if pressed[0] ^ pressed[1] {
                confirm = !confirm;
            }
            if hover != self.hover {
                if hover == Some(field) {
                    confirm = false;
                }
                if hover == Some(back) {
                    confirm = true;
                }
            }
        }
        let changed_row = self.confirm != confirm;
        let style = |s: &mut SceneContext, id, selected: bool| -> Result<()> {
            s.object_mut(id)?
                .properties
                .insert("material".into(), p.read(d.styles[usize::from(selected)])?);
            Ok(())
        };
        if changed_row || open {
            style(&mut s, back, confirm)?;
            style(&mut s, field, !confirm)?;
            if confirm {
                crate::music::stop(&mut s, sample, 0.);
            }
        }
        if std::mem::take(&mut self.preview) {
            crate::music::play(&mut s, sample, false);
        }
        if !confirm {
            for (i, id) in arrows.into_iter().enumerate() {
                let was = self.hover == Some(id);
                let now = hover == Some(id);
                if was != now
                    || held[i + 2] != self.held[i + 2]
                    || (changed_row && (now || held[i + 2]))
                {
                    let focus = if held[i + 2] != self.held[i + 2] {
                        held[i + 2]
                    } else {
                        now
                    };
                    style(&mut s, id, focus)?;
                }
            }
            for (i, id) in arrows.into_iter().enumerate() {
                if pressed[i + 2] || (!open && !changed_row && click && hover == Some(id)) {
                    if self.volume % 10 != 0 {
                        self.volume += 1;
                    }
                    self.volume = (self.volume + if i == 0 { 10 } else { -10 }).clamp(0, 100);
                    let volume = self.volume as f32 * 0.01;
                    d.text(volume, p)?;
                    let ambient = s.find_global(b"Menu_atmo", 24);
                    for id in [ambient, sample].into_iter().flatten() {
                        if let Some(src) = s.sounds.get_mut(&id) {
                            src.gain = crate::music::linear_volume(volume);
                        }
                    }
                    crate::music::stop(&mut s, sample, 0.);
                    self.preview = true;
                }
            }
        }
        let accept = confirm && (pressed[4] || (!changed_row && click && hover == Some(back)));
        if pressed[5] || accept {
            if accept
                && self.volume != self.initial
                && let Some(id) = settings
            {
                let t = s.tables.get_mut(&id).unwrap();
                let kind = t.cell_value(0, 0, ctx.parameters)?.unwrap().guid;
                let value = Value::real(kind, self.volume as f32 * 0.01);
                t.set_cell(0, 0, &value, ctx.parameters)?;
                game.settings.on_table_write(id, 0, 0, &value);
                if !s.save_database(key, d.controller) {
                    return Ok(false);
                }
            }
            if let Some(sound) = p.read_with(menu.navigation.sounds, Value::object_id)? {
                game.send_to(crate::Signal::MenuClick, sound);
            }
            let next = s.resolve(key, menu.navigation.options.controller)?;
            drop(s);
            game.request(next, true, true, true)?;
            self.closing = true;
        }
        self.confirm = confirm;
        self.mouse = down;
        self.hover = hover;
        self.held = held;
        Ok(true)
    }
}
