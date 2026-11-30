//! High-score name entry and the single-line editor shared by the credits cheat.
use super::{Label, Menu};
use crate::{FrameInput, Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    scene::{parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NameEntry {
    pub controller: u32,
    pub title: Label,
    pub score: Label,
    pub field: Label,
    pub accept: Label,
    pub settings: u32,
    pub results: u32,
    pub points_unit: u32,
    pub score_text: u32,
    pub field_text: u32,
    pub limit: usize,
}
impl NameEntry {
    pub(super) fn labels(&self) -> [&Label; 4] {
        [&self.title, &self.score, &self.field, &self.accept]
    }
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        s.owners
            .values()
            .any(|o| o.scripts.contains(&self.controller))
            && self.labels().into_iter().all(|l| l.valid(s))
            && self.limit > 0
            && [
                self.settings,
                self.results,
                self.points_unit,
                self.score_text,
                self.field_text,
            ]
            .iter()
            .all(|id| s.parameters.entries.contains_key(id))
    }
}

#[derive(Clone, Default)]
pub(super) struct Editor {
    pub text: Vec<u8>,
}
impl Editor {
    pub(super) fn initialize(&mut self, initial: &[u8], limit: usize) {
        self.text.clear();
        self.text
            .extend(initial.iter().copied().filter(|&c| c != 8).take(limit));
    }
    pub(super) fn update(
        &mut self,
        input: &dyn FrameInput,
        pressed: [u64; 4],
        limit: usize,
    ) -> bool {
        let shift = input.key_held(0x2a) || input.key_held(0x36);
        let mut changed = false;
        for (index, mut word) in pressed.into_iter().enumerate() {
            while word != 0 {
                let key = (index * 64 + word.trailing_zeros() as usize) as u8;
                word &= word - 1;
                if key == 0x0e {
                    changed |= self.text.pop().is_some();
                } else if let Some(c) = scan_character(key, shift, false)
                    && self.text.len() < limit
                {
                    self.text.push(c);
                    changed = true;
                }
            }
        }
        changed
    }
    fn with_caret(&self) -> Value {
        let mut bytes = self.text.clone();
        bytes.push(8);
        Value::text(bytes)
    }
}
#[derive(Clone, Default)]
pub(super) struct EntryState {
    pub active: bool,
    opening: bool,
    done: bool,
    held: bool,
    down: bool,
    editor: Editor,
}
impl EntryState {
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
        let d = &menu.name_entry;
        let ctx = game.context();
        let mut s = ctx.scene.borrow_mut();
        let live = s.resolve(game.key, d.controller)?;
        let _ = s.script_owner(live);
        let sound = |kind: crate::Signal| -> Result<Option<crate::DispatchedSignal>> {
            Ok(p.read_with(menu.navigation.sounds, Value::object_id)?
                .map(|id| crate::DispatchedSignal::single(kind, id)))
        };
        let settings = p.read_with(d.settings, Value::object_id)?;
        let pressed = input.key_held(28);
        let down = input.mouse_button(0);
        if std::mem::take(&mut self.opening) {
            if let Some(m) = sound(crate::Signal::MenuHighscore)? {
                game.send_signal(m);
            }
            let bg = s.resolve(game.key, menu.navigation.home.background)?;
            s.set_visibility(bg, true, false)?;
            for label in d.labels() {
                let id = s.resolve(game.key, label.sprite)?;
                s.set_visibility(id, true, false)?;
            }
            if let Some(results) = p.read_with(d.results, Value::object_id)?
                && let Some(score) = s.tables[&results].cell_value(0, 5, ctx.parameters)?
            {
                let mut line = score.as_int()?.to_string().into_bytes();
                line.push(b' ');
                line.extend(p.read(d.points_unit)?.string()?);
                p.write(d.score_text, Value::text(line))?;
                for label in d.labels() {
                    label.show(&mut s, game.key, p)?;
                }
                if let Some(settings) = settings
                    && let Some(name) = s.tables[&settings].cell_value(0, 9, ctx.parameters)?
                {
                    self.editor.initialize(name.string()?, d.limit);
                    p.write(d.field_text, self.editor.with_caret())?;
                }
            }
        } else if !self.done {
            let button = s.resolve(game.key, d.accept.sprite)?;
            let click = down && !self.down && s.pick_2d(s.mouse_position)? == Some(button);
            if pressed && !self.held || click {
                if let Some(m) = sound(crate::Signal::MenuClick)? {
                    game.send_signal(m);
                }
                if let Some(settings) = settings {
                    s.tables.get_mut(&settings).unwrap().set_cell(
                        0,
                        9,
                        &Value::text(&self.editor.text),
                        ctx.parameters,
                    )?;
                }
                for l in [&d.title, &d.field, &d.accept] {
                    let id = s.resolve(game.key, l.sprite)?;
                    s.set_visibility(id, false, false)?;
                }
                for l in d.labels() {
                    s.render_bindings.remove(&(game.key.to_owned(), l.text));
                }
                p.write(d.field_text, Value::text(&self.editor.text))?;
                self.done = true;
            } else if self.editor.update(input, s.pressed_keys(), d.limit) {
                p.write(d.field_text, self.editor.with_caret())?;
            }
        }
        self.down = down;
        self.held = pressed;
        self.active = !self.done;
        Ok(self.active)
    }
}

pub(crate) fn scan_character(key: u8, shift: bool, numpad: bool) -> Option<u8> {
    for (start, lower, upper) in [
        (0x02, b"1234567890-=".as_slice(), b"!@#$%^&*()_+".as_slice()),
        (0x10, b"qwertyuiop[]", b"QWERTYUIOP{}"),
        (0x1e, b"asdfghjkl;'\x60", b"ASDFGHJKL:\"~"),
        (0x2b, b"\\zxcvbnm,./", b"|ZXCVBNM<>?"),
    ] {
        if let Some(index) = key.checked_sub(start)
            && let Some(&value) = (if shift { upper } else { lower }).get(usize::from(index))
        {
            return Some(value);
        }
    }
    match key {
        0x39 => Some(b' '),
        0x37 if numpad => Some(b'*'),
        0x47..=0x53 if numpad => Some(b"789-456+1230."[(key - 0x47) as usize]),
        0xb5 if numpad => Some(b'/'),
        _ => None,
    }
}
