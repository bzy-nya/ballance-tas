//! Keyboard and mouse navigation for the home, options and pause menus.
use crate::{Error, FrameInput, Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    scene::{
        RenderBinding, SceneContext,
        parameters::{ParameterGraph, ParameterView},
    },
};
use serde::{Deserialize, Serialize};

/// Live text channels consumed by the desktop renderer. Local references are
/// resolved once when the label is shown, so a language change is visible immediately.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Label {
    pub sprite: u32,
    pub font: u32,
    pub text: u32,
    pub alignment: u32,
    pub margins: u32,
    pub offset: u32,
    pub indent: u32,
    pub background: u32,
    pub caret_size: u32,
    pub caret_material: u32,
    pub extents: u32,
    pub line_count: u32,
    pub flags: u32,
    pub proportional: bool,
}
impl Label {
    fn styling(&self) -> [u32; 9] {
        [
            self.font,
            self.text,
            self.alignment,
            self.margins,
            self.offset,
            self.indent,
            self.background,
            self.caret_size,
            self.caret_material,
        ]
    }
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        s.objects
            .get(self.sprite as usize)
            .is_some_and(|o| o.class == 27)
            && self
                .styling()
                .into_iter()
                .chain([self.extents, self.line_count, self.flags])
                .all(|id| s.parameters.entries.contains_key(&id))
    }
    pub(super) fn show(
        &self,
        s: &mut SceneContext,
        key: &str,
        p: &ParameterView<'_>,
    ) -> Result<()> {
        if !s.hud_render_bindings() {
            return Ok(());
        }
        let id = |local| s.resolve(key, local);
        let binding = RenderBinding {
            target: id(self.sprite)?,
            proportional_text: Some(self.proportional),
            inputs: self.styling().into_iter().map(id).collect::<Result<_>>()?,
            outputs: vec![id(self.extents)?, id(self.line_count)?],
            locals: vec![id(self.flags)?],
            immediate: p.read_with(self.flags, Value::as_word)? & 256 != 0,
        };
        // The text channel identifies a registration even if two labels share a sprite.
        s.render_bindings
            .insert((key.to_owned(), self.text), binding);
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ButtonList {
    pub controller: u32,
    pub background: u32,
    pub title: Option<Label>,
    pub buttons: u32,
    pub labels: Vec<Label>,
    pub normal_material: u32,
    pub focused_material: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Navigation {
    pub home: ButtonList,
    pub options: ButtonList,
    pub pause: ButtonList,
    pub end: ButtonList,
    pub current_level: u32,
    pub all_levels: u32,
    pub settings: u32,
    pub dialog: u32,
    pub quit_prompt: u32,
    pub restart_prompt: u32,
    pub leave_prompt: u32,
    pub sounds: u32,
    pub level: u32,
    pub gameplay: u32,
    pub balls: u32,
    pub start: u32,
    pub high_scores: u32,
    pub credits: u32,
    pub confirm: u32,
    pub graphics: u32,
    pub keyboard: u32,
    pub audio: u32,
}
#[derive(Copy, Clone, PartialEq)]
pub(super) enum Screen {
    Home,
    Options,
    Pause,
    End,
}
impl Navigation {
    pub(super) fn screen(&self, id: u32) -> Option<Screen> {
        if id == self.home.controller {
            Some(Screen::Home)
        } else if id == self.options.controller {
            Some(Screen::Options)
        } else if id == self.pause.controller {
            Some(Screen::Pause)
        } else if id == self.end.controller {
            Some(Screen::End)
        } else {
            None
        }
    }
    pub(super) fn layout(&self, screen: Screen) -> &ButtonList {
        match screen {
            Screen::Home => &self.home,
            Screen::Options => &self.options,
            Screen::Pause => &self.pause,
            Screen::End => &self.end,
        }
    }
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        self.home.valid(5, s)
            && self.options.valid(4, s)
            && self.pause.valid(5, s)
            && self.end.valid(5, s)
            && s.tables.contains_key(&self.dialog)
            && [
                self.start,
                self.high_scores,
                self.credits,
                self.confirm,
                self.graphics,
                self.keyboard,
                self.audio,
            ]
            .iter()
            .all(|id| s.owners.values().any(|o| o.scripts.contains(id)))
            && [
                self.all_levels,
                self.current_level,
                self.settings,
                self.quit_prompt,
                self.restart_prompt,
                self.leave_prompt,
                self.sounds,
                self.level,
                self.gameplay,
                self.balls,
            ]
            .iter()
            .all(|id| s.parameters.entries.contains_key(id))
    }
    fn set_return(
        &self,
        scene: &mut SceneContext,
        key: &str,
        params: &ParameterGraph,
        page: u32,
        prompt: Option<Value>,
    ) -> Result<()> {
        let table = scene.resolve(key, self.dialog)?;
        let table = scene.tables.get_mut(&table).unwrap();
        if let Some(prompt) = prompt {
            table.set_cell(0, 0, &prompt, params)?;
        }
        let kind = table
            .cell_value(0, 1, params)?
            .ok_or_else(|| Error("missing return menu column".into()))?
            .guid;
        table.set_cell(0, 1, &Value::object(kind, Some(page)), params)?;
        Ok(())
    }
    /// Only a level with an available successor offers Next Level. The end
    /// menu keeps its selection while visiting scores or options.
    fn prepare_end(
        &self,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let r = game.context();
        let mut s = r.scene.borrow_mut();
        let value = |binding, column| -> Result<Option<i32>> {
            let Some(id) = p.read_with(binding, Value::object_id)? else {
                return Ok(None);
            };
            s.tables[&id]
                .cell_value(0, column, r.parameters)?
                .map(|v| v.as_int())
                .transpose()
        };
        let current = value(self.current_level, 0)?;
        let limit = value(self.settings, 8)?;
        let total = p
            .read_with(self.all_levels, Value::object_id)?
            .and_then(|id| s.tables.get(&id))
            .map(|t| t.rows.len() as i32);
        let last = current.zip(total).is_some_and(|(n, total)| n >= total)
            || current
                .zip(limit)
                .is_some_and(|(n, limit)| limit != 0 && n >= limit);
        let table = s.resolve(game.key, self.end.buttons)?;
        if last && s.tables[&table].rows.len() > 4 {
            let t = s.tables.get_mut(&table).unwrap();
            let cells = t.rows.remove(4);
            t.set_cell(3, 2, &Value::integer(1), r.parameters)?;
            drop(s);
            game.retire_table_cells(table, cells);
        }
        Ok(())
    }
    fn end_choice(
        &self,
        kind: &[u8],
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let r = game.context();
        let mut s = r.scene.borrow_mut();
        let live = s.resolve(game.key, self.end.controller)?;
        if let (Some(target), Some(signal)) = (
            p.read_with(self.level, Value::object_id)?,
            crate::Signal::from_bytes(kind),
        ) {
            game.send_to(signal, target);
        }
        let table = s.resolve(game.key, self.end.buttons)?;
        s.restore_initial(table)?;
        let bg = s.resolve(game.key, self.end.background)?;
        s.set_visibility(bg, false, false)?;
        self.end.hide(&mut s, game.key, r.parameters)?;
        drop(s);
        game.request(live, false, false, false)
    }
    fn resume_game(
        &self,
        action: GameChoice,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let context = game.context();
        let mut scene = context.scene.borrow_mut();
        let live = scene.resolve(game.key, self.pause.controller)?;
        let _ = scene.script_owner(live);
        let (kind, dest) = match action {
            GameChoice::Resume => (crate::Signal::UnpauseLevel, self.gameplay),
            GameChoice::Restart => (crate::Signal::ResetLevel, self.balls),
            GameChoice::Leave => (crate::Signal::ExitLevel, self.balls),
            GameChoice::Quit => unreachable!(),
        };
        for slot in [self.level, dest] {
            if let Some(to) = p.read_with(slot, Value::object_id)? {
                game.send_to(kind, to);
            }
        }
        let buttons = scene.resolve(game.key, self.pause.buttons)?;
        scene.restore_initial(buttons)?;
        let bg = scene.resolve(game.key, self.pause.background)?;
        scene.set_visibility(bg, false, false)
    }
}
impl ButtonList {
    pub(super) fn text(&self) -> impl Iterator<Item = &Label> {
        self.labels.iter().chain(self.title.as_ref())
    }
    fn valid(&self, rows: usize, s: &SceneResource) -> bool {
        s.owners
            .values()
            .any(|o| o.scripts.contains(&self.controller))
            && s.tables
                .get(&self.buttons)
                .is_some_and(|t| t.rows.len() == rows && t.columns.len() >= 3)
            && self.labels.len() == rows
            && self.text().all(|l| l.valid(s))
            && [self.normal_material, self.focused_material]
                .iter()
                .all(|id| s.parameters.entries.contains_key(id))
            && s.objects
                .get(self.background as usize)
                .is_some_and(|o| o.class == 27)
    }
    fn set_focus(
        &self,
        scene: &mut SceneContext,
        key: &str,
        params: &ParameterGraph,
        p: &ParameterView<'_>,
        old: usize,
        new: usize,
    ) -> Result<()> {
        let table = scene.resolve(key, self.buttons)?;
        for (i, focus, material) in [
            (old, false, self.normal_material),
            (new, true, self.focused_material),
        ] {
            if let Some(value) = scene.tables[&table].cell_value(i as i32, 0, params)?
                && let Some(id) = value.object_id()?
            {
                scene
                    .object_mut(id)?
                    .properties
                    .insert("material".into(), p.read(material)?);
            }
            scene.tables.get_mut(&table).unwrap().set_cell(
                i as i32,
                2,
                &Value::integer(focus as i32),
                params,
            )?;
        }
        Ok(())
    }
    fn show(
        &self,
        scene: &mut SceneContext,
        key: &str,
        params: &ParameterGraph,
        p: &ParameterView<'_>,
    ) -> Result<usize> {
        scene.set_visibility(scene.resolve(key, self.background)?, true, false)?;
        if let Some(title) = &self.title {
            title.show(scene, key, p)?;
        }
        let table = scene.resolve(key, self.buttons)?;
        let mut highest = None;
        for (i, label) in self.labels.iter().enumerate() {
            let cell = |c| scene.tables[&table].cell_value(i as i32, c, params);
            let focus = cell(2)?.map(|v| v.as_int()).transpose()?.unwrap_or(0);
            if highest.is_none_or(|(_, v)| focus > v) {
                highest = Some((i, focus));
            }
            if !cell(1)?.is_some_and(|v| v.as_word().is_ok_and(|n| n != 0)) {
                continue;
            }
            let Some(id) = cell(0)?.map(|v| v.object_id()).transpose()?.flatten() else {
                continue;
            };
            scene.set_visibility(id, true, false)?;
            let material = if focus != 0 {
                self.focused_material
            } else {
                self.normal_material
            };
            scene
                .object_mut(id)?
                .properties
                .insert("material".into(), p.read(material)?);
            label.show(scene, key, p)?;
        }
        Ok(highest.map_or(0, |(i, _)| i))
    }
    fn hide(&self, scene: &mut SceneContext, key: &str, params: &ParameterGraph) -> Result<()> {
        let table = scene.resolve(key, self.buttons)?;
        for i in 0..scene.tables[&table].rows.len() {
            if let Some(v) = scene.tables[&table].cell_value(i as i32, 0, params)?
                && let Some(id) = v.object_id()?
            {
                scene.set_visibility(id, false, false)?;
            }
        }
        if let Some(title) = &self.title {
            scene.set_visibility(scene.resolve(key, title.sprite)?, false, false)?;
        }
        Ok(())
    }
}
#[derive(Clone, Default)]
pub(super) struct PageState {
    pub active: bool,
    page: Page,
    focused: usize,
    hovered: Option<usize>,
    mouse_down: bool,
    held: [bool; 4],
    keyboard_ready: bool,
    restore_text: bool,
}
#[derive(Clone, Copy, Default)]
enum Page {
    #[default]
    Closed,
    Opening,
    Browsing,
    Closing(u8),
    Confirming(GameChoice),
}
#[derive(Clone, Copy)]
enum GameChoice {
    Resume,
    Restart,
    Leave,
    Quit,
}
impl PageState {
    pub fn close(&mut self) {
        self.page = Page::Closing(1);
        self.active = true;
    }
    pub fn activate(&mut self, active: bool, reset: bool) {
        self.restore_text = active && !reset;
        if reset {
            *self = Self {
                page: Page::Opening,
                ..Default::default()
            };
        }
        self.active = active;
    }
    pub fn advance(
        &mut self,
        navigation: &Navigation,
        screen: Screen,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let d = navigation.layout(screen);
        if screen == Screen::End && matches!(self.page, Page::Opening) {
            navigation.prepare_end(p, game)?;
        }
        let context = game.context();
        let mut scene = context.scene.borrow_mut();
        let live = scene.resolve(game.key, d.controller)?;
        let _ = scene
            .script_owner(live)
            .ok_or_else(|| Error("main menu owner missing".into()))?;
        let message = |target: Option<u32>, kind: crate::Signal| {
            target.map(|to| crate::DispatchedSignal::single(kind, to))
        };
        let opening = matches!(self.page, Page::Opening);
        if std::mem::take(&mut self.restore_text) {
            for label in d.text() {
                label.show(&mut scene, game.key, p)?;
            }
        }
        match self.page {
            Page::Closed => {
                self.active = false;
                return Ok(false);
            }
            Page::Closing(0) => {
                d.hide(&mut scene, game.key, context.parameters)?;
                self.page = Page::Closed;
                drop(scene);
                game.request(live, false, false, false)?;
                return Ok(true);
            }
            Page::Closing(frames) => {
                self.page = Page::Closing(frames - 1);
                return Ok(true);
            }
            Page::Confirming(action) => {
                if screen == Screen::End {
                    drop(scene);
                    navigation.end_choice(b"Reset Level", p, game)?;
                    self.page = Page::Closed;
                    return Ok(true);
                }
                if !matches!(action, GameChoice::Quit) {
                    drop(scene);
                    navigation.resume_game(action, p, game)?;
                    self.page = Page::Closing(0);
                    return Ok(true);
                }
                if let Some(m) = message(
                    p.read_with(navigation.level, Value::object_id)?,
                    crate::Signal::ExitGame,
                ) {
                    game.send_signal(m);
                }
                self.page = Page::Closing(0);
                return Ok(true);
            }
            Page::Opening => {
                self.focused = d.show(&mut scene, game.key, context.parameters, p)?;
                self.page = Page::Browsing;
            }
            Page::Browsing => {}
        }
        let picked = scene.pick_2d(scene.mouse_position)?;
        let hovered = picked.and_then(|id| {
            d.labels
                .iter()
                .position(|label| scene.resolve(game.key, label.sprite) == Ok(id))
        });
        let down = input.mouse_button(0);
        let mut select = None;
        let mut focus = self.focused;
        if let Some(row) = hovered {
            if self.hovered != hovered {
                focus = row;
            }
            if down && !self.mouse_down && !opening {
                select = Some(row);
            }
        }
        self.mouse_down = down;
        self.hovered = hovered;
        if !opening {
            let held = [200, 208, 28, 1].map(|code| input.key_held(code));
            let [up, down, enter, escape] = std::array::from_fn(|i| held[i] && !self.held[i]);
            let rows = scene.tables[&scene.resolve(game.key, d.buttons)?]
                .rows
                .len();
            if rows == 0 {
                return Ok(true);
            }
            if up {
                focus = (focus + rows - 1) % rows;
            }
            if down {
                focus = (focus + 1) % rows;
            }
            if self.keyboard_ready && enter {
                select = Some(focus);
            }
            if self.keyboard_ready && escape {
                select = Some(if screen == Screen::End {
                    3
                } else {
                    d.labels.len() - 1
                });
            }
            self.held = held;
            self.keyboard_ready = true;
        }
        if focus != self.focused {
            d.set_focus(
                &mut scene,
                game.key,
                context.parameters,
                p,
                self.focused,
                focus,
            )?;
            self.focused = focus;
        }
        let Some(choice) = select else {
            return Ok(true);
        };
        if let Some(m) = message(
            p.read_with(navigation.sounds, Value::object_id)?,
            crate::Signal::MenuClick,
        ) {
            game.send_signal(m);
        }
        let go = match (screen, choice) {
            (Screen::Home, 0) => Some(navigation.start),
            (Screen::Home, 3) => Some(navigation.credits),
            (Screen::Home | Screen::Pause | Screen::End, 1 | 2) => {
                let prompt = (choice == 1).then(|| Value::text(b"back"));
                navigation.set_return(&mut scene, game.key, context.parameters, live, prompt)?;
                Some(if choice == 1 {
                    navigation.high_scores
                } else {
                    navigation.options.controller
                })
            }
            (Screen::Options, 0..=2) => {
                Some([navigation.graphics, navigation.keyboard, navigation.audio][choice])
            }
            (Screen::Options, 3) => {
                let table = scene.resolve(game.key, navigation.dialog)?;
                let parent = scene.tables[&table]
                    .cell_value(0, 1, context.parameters)?
                    .map(|v| v.object_id())
                    .transpose()?
                    .flatten();
                let buttons = scene.resolve(game.key, d.buttons)?;
                scene.restore_initial(buttons)?;
                drop(scene);
                if let Some(page) = parent {
                    game.request(page, true, true, true)?;
                }
                self.page = Page::Closing(0);
                return Ok(true);
            }
            (Screen::End, 3 | 4) => {
                drop(scene);
                navigation.end_choice(
                    if choice == 3 {
                        b"Exit Level"
                    } else {
                        b"Next Level"
                    },
                    p,
                    game,
                )?;
                self.page = Page::Closed;
                return Ok(true);
            }
            (Screen::Pause, 4) => {
                drop(scene);
                navigation.resume_game(GameChoice::Resume, p, game)?;
                self.page = Page::Closing(0);
                return Ok(true);
            }
            (Screen::Pause, 0 | 3) | (Screen::End, 0) | (Screen::Home, 4) => {
                let (choice, prompt) = match screen {
                    Screen::Home => (GameChoice::Quit, navigation.quit_prompt),
                    _ if choice == 0 => (GameChoice::Restart, navigation.restart_prompt),
                    _ => (GameChoice::Leave, navigation.leave_prompt),
                };
                d.hide(&mut scene, game.key, context.parameters)?;
                navigation.set_return(
                    &mut scene,
                    game.key,
                    context.parameters,
                    live,
                    Some(p.read(prompt)?),
                )?;
                self.page = Page::Confirming(choice);
                Some(navigation.confirm)
            }
            _ => None,
        };
        let confirming = matches!(self.page, Page::Confirming(_));
        let target = go.map(|id| scene.resolve(game.key, id)).transpose()?;
        let close_now = screen == Screen::End && !confirming;
        if close_now {
            d.hide(&mut scene, game.key, context.parameters)?;
        }
        drop(scene);
        if let Some(target) = target {
            game.request(target, true, true, true)?;
        }
        if close_now {
            game.request(live, false, false, false)?;
            self.page = Page::Closed;
        } else if confirming {
            game.request(live, false, false, false)?;
        } else {
            self.page = Page::Closing(0);
        }
        Ok(true)
    }
}
