//! Transitions between menus, loading, play, pause and settlement.
use super::Base;
use crate::{
    FrameInput, Result,
    host::{Host, LevelEvent},
};
use crate::{
    Signal,
    runtime::{ActionHost, Controller, Role},
};
use ballance_host::assets::{
    curve::Curve,
    lifecycle::Dependencies,
    parameter::{COLOR, OBJECT, Value},
    table::Cell,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameFlow {
    pub gravity: [f32; 3],
    pub fade_curve: Curve,
    pub level_fog: [Value; 5],
    pub remove_group: Dependencies,
    pub remove_template: Dependencies,
    pub ball_attribute: u32,
}
#[derive(Clone, Copy, PartialEq)]
enum Event {
    Menu,
    Load,
    Start,
    Reset,
    Pause,
    Resume,
    Exit,
    Next,
    Dead,
    End,
    Quit,
    MouseOn,
    MouseOff,
    FadeIn,
    FadeOut,
}
#[derive(Default, Clone, Copy)]
enum Transition {
    #[default]
    Idle,
    MenuBackdrop,
    LoadFade(f32),
    UnloadBackdrop,
    Build(u32, bool),
    ResetFade(f32),
    ResetBall(u8),
    ResetSector(u32),
    ExitFade(f32, bool),
    ExitPieces(u8, bool),
    ExitSector(u32, bool),
    ExitDelay(u8, bool),
    UnloadLevel(u32, bool),
    Settlement(u32),
    NameEntry(u32),
}
#[derive(Default, Clone)]
pub(super) struct FlowState {
    pub active: bool,
    level_controllers: Option<std::sync::Arc<[u32]>>,
    pending: Vec<Event>,
    state: Transition,
    loaded: bool,
    unloaded: bool,
    fade: Option<Fade>,
    show_cursor: bool,
}
#[derive(Clone)]
struct Fade {
    into_black: bool,
    elapsed: Option<f32>,
}
impl FlowState {
    #[inline]
    pub fn is_dormant(&self) -> bool {
        self.level_controllers.is_some()
            && self.pending.is_empty()
            && !self.show_cursor
            && self.fade.is_none()
            && matches!(self.state, Transition::Idle)
    }

    pub fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self::default();
        }
        self.active = active;
    }
    pub fn receive(&mut self, signal: crate::Signal) -> bool {
        if self.level_controllers.is_none() {
            return false;
        }
        let event = match signal {
            Signal::Loaded => {
                self.loaded = true;
                return true;
            }
            Signal::DeletedLoadId => {
                self.unloaded = true;
                return true;
            }
            Signal::StartMenu => Event::Menu,
            Signal::LoadLevel => Event::Load,
            Signal::StartLevel => Event::Start,
            Signal::ResetLevel => Event::Reset,
            Signal::PauseLevel => Event::Pause,
            Signal::UnpauseLevel => Event::Resume,
            Signal::ExitLevel => Event::Exit,
            Signal::NextLevel => Event::Next,
            Signal::Dead => Event::Dead,
            Signal::EndLevel => Event::End,
            Signal::ExitGame => Event::Quit,
            Signal::MouseOn => Event::MouseOn,
            Signal::MouseOff => Event::MouseOff,
            Signal::BlendFadeIn => Event::FadeIn,
            Signal::BlendFadeOut => Event::FadeOut,
            _ => return false,
        };
        if !self.pending.contains(&event) {
            self.pending.push(event);
        }
        true
    }
}
fn milestone(game: &mut ActionHost<'_, impl Host>, event: LevelEvent) -> Result<()> {
    game.host.level_event(event, &game.context())
}
fn batch(base: &Base, game: &mut ActionHost<'_, impl Host>, index: i32, load: bool) -> Result<()> {
    if load {
        let table = game.context().global(base.load_request)?;
        let files = game.required_object(b"MainLoading", 52)?;
        for (i, v) in [
            Value::object(OBJECT, Some(files)),
            Value::integer(8),
            Value::integer(8),
            Value::integer(index),
        ]
        .iter()
        .enumerate()
        {
            game.set_table_cell(table, 0, i as i32, v)?;
        }
        game.request(game.context().global(base.load)?, true, true, true)
    } else {
        game.set_table_cell(
            game.context().global(base.unload_request)?,
            0,
            1,
            &Value::integer(index),
        )?;
        game.request(game.context().global(base.unload_batch)?, true, true, true)
    }
}
fn set_flag(game: &mut ActionHost<'_, impl Host>, name: &[u8], col: i32, v: &Value) -> Result<()> {
    game.set_table_cell(game.required_object(name, 52)?, 0, col, v)
}
fn int(game: &ActionHost<'_, impl Host>, name: &[u8], col: i32) -> Result<i32> {
    game.table_cell(game.required_object(name, 52)?, 0, col)?
        .as_int()
}
impl FlowState {
    /// Capture the authored reset order once. Piece resets must keep running
    /// after a death or exit, so they are excluded from the stop list.
    fn bind_level_controllers(&mut self, game: &ActionHost<'_, impl Host>) -> Result<()> {
        let resets = [
            Controller::ResetPaper,
            Controller::ResetWood,
            Controller::ResetStone,
        ]
        .map(|kind| game.controller(kind));
        let scene = game.scene.borrow();
        let mut controllers = Vec::new();
        for name in [
            b"All_Gameplay".as_slice(),
            b"All_Camera",
            b"All_Balls",
            b"All_AnimTrafo",
        ] {
            let Some(group) = scene.find_global(name, 23) else {
                continue;
            };
            for owner in std::iter::once(group).chain(scene.object(group)?.group.iter().copied()) {
                for &id in scene.object(owner)?.scripts() {
                    if owner != group || !resets.contains(&Some(id)) {
                        controllers.push(id);
                    }
                }
            }
        }
        drop(scene);
        game.reserve_controller_slots(controllers.len())?;
        self.level_controllers = Some(controllers.into());
        Ok(())
    }
    fn pause(&self, base: &Base, game: &mut ActionHost<'_, impl Host>, pause: bool) -> Result<()> {
        for controller in [Controller::Events, Controller::Ingame, Controller::Tutorial] {
            if !pause
                && controller == Controller::Tutorial
                && (game.level().level_id != 1
                    || int(game, b"GameSettings", 12)? == 0
                    || !game.level().tutorial_active)
            {
                continue;
            }
            game.set_controller(controller, !pause, false)?;
        }
        if !pause {
            game.start_controller(Controller::Controls)?;
            let refresh = game.scene.borrow().find_global(b"Sound_Refresh", 8);
            if let Some(id) = refresh {
                game.request(id, true, true, true)?;
            }
        }
        game.host
            .set_physics_globals(base.flow.gravity, if pause { 0. } else { 2. })?;
        game.notify(
            Role::Sound,
            if pause {
                Signal::EndMusic
            } else {
                Signal::StartMusic
            },
        );
        if int(game, b"GameSettings", 5)? != 0 {
            game.notify(
                Role::Game,
                if pause {
                    Signal::MouseOn
                } else {
                    Signal::MouseOff
                },
            );
        }
        if pause {
            game.start_controller(Controller::Pause)?;
            milestone(game, LevelEvent::Pause)?;
        } else {
            game.notify(Role::Gameplay, Signal::BallNavActivate);
            if game.level().rolling_sound {
                game.notify(Role::Sound, Signal::BallNavActivate);
            }
            milestone(game, LevelEvent::Resume)?;
        }
        Ok(())
    }
    fn start_build(&self, game: &mut ActionHost<'_, impl Host>, next: bool) -> Result<Transition> {
        if int(game, b"GameSettings", 5)? != 0 {
            game.notify(Role::Game, Signal::MouseOff);
        }
        let id = game
            .start_controller(Controller::BuildLevel)?
            .ok_or_else(|| crate::Error("missing level builder".into()))?;
        Ok(Transition::Build(id, next))
    }
    fn reset_checkpoints(&self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        game.update_level(|level| level.fixtures_enabled = true);
        for &(id, _) in game.run.checkpoints.clone().iter() {
            let script = game.scene.borrow().object(id)?.scripts().first().copied();
            if let Some(script) = script {
                game.request(script, true, true, true)?;
            }
        }
        game.update_level(|level| level.fixtures_enabled = false);
        Ok(())
    }
    fn stop_level_controllers(&self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        for &id in self.level_controllers.as_deref().unwrap_or_default() {
            if game.scene.borrow().object(id).is_ok() {
                game.request(id, false, false, false)?;
            }
        }
        Ok(())
    }
    fn sector_off(&self, game: &mut ActionHost<'_, impl Host>) -> Result<u32> {
        game.update_level(|level| level.change_sector(0));
        game.start_controller(Controller::Sectors)?
            .ok_or_else(|| crate::Error("missing sector controller".into()))
    }
    fn restore_level(
        &self,
        base: &Base,
        game: &mut ActionHost<'_, impl Host>,
        exiting: bool,
    ) -> Result<()> {
        if exiting {
            *game.run = Default::default();
        } else {
            game.run.restart();
        }
        let keep_members = match &base.flow.remove_group {
            Dependencies::Custom(entries) if entries.get(&23).copied().unwrap_or(0) & 1 != 0 => {
                let mut map = entries.clone();
                map.insert(23, 4);
                Dependencies::Custom(map)
            }
            policy => policy.clone(),
        };
        game.release_life_slots(base.flow.remove_template.mask(23) & 1 != 0);
        for name in [b"LifeBalls".as_slice(), b"Trafos", b"DepthTest"] {
            if name == b"DepthTest" && !exiting {
                continue;
            }
            let id = game.scene.borrow().find_global(name, 23);
            if let Some(id) = id {
                game.retire_object(
                    id,
                    if exiting || name == b"LifeBalls" {
                        &base.flow.remove_template
                    } else {
                        &keep_members
                    },
                )?;
            }
        }
        let mut scene = game.scene.borrow_mut();
        if let Some(id) = scene.find_global(b"SkyLayer", 33) {
            scene.set_visibility(id, false, true)?;
        }
        for (name, class, hierarchy) in [
            (b"Balls_MF".as_slice(), 33, true),
            (b"Cam_MF", 33, true),
            (b"AnimTrafo_MF", 33, true),
            (b"Interface_Life_Startbogen", 27, false),
            (b"Interface_Life_Kugel", 27, false),
            (b"Interface_Life_End", 27, false),
        ] {
            if let Some(id) = scene.find_global(name, class) {
                scene.restore_initial_hierarchy(id, hierarchy)?;
            }
        }
        let kind = scene.resources[game.key]
            .source
            .attribute_types
            .get(base.flow.ball_attribute as usize)
            .and_then(Option::as_ref)
            .map(|t| t.name.clone());
        if let Some(name) = kind {
            for ball in [b"Ball_Paper".as_slice(), b"Ball_Wood", b"Ball_Stone"] {
                if let Some(id) = scene.find_global(ball, 41) {
                    scene.object_mut(id)?.attributes.remove(&name);
                }
            }
        }
        Ok(())
    }
    fn score(&mut self, base: &Base, game: &mut ActionHost<'_, impl Host>) -> Result<Transition> {
        let level = game.level().level_id;
        let points = game.settled_result()?.total();
        let name = format!("DB_Highscore_Lv{level:02}");
        let table = game.scene.borrow().find_global(name.as_bytes(), 52);
        if let Some(table) = table
            && game.table_cell(table, 9, 1)?.as_int()? < points
        {
            let mut scene = game.scene.borrow_mut();
            let rows = &mut scene.tables.get_mut(&table).unwrap().rows;
            rows.push(vec![
                Cell::String(b"xxxxxxxxxxxxxxxxxxxx".to_vec()),
                Cell::Integer(points),
            ]);
            rows.sort_by_key(|r| {
                std::cmp::Reverse(match r.get(1) {
                    Some(Cell::Integer(n)) => *n,
                    _ => 0,
                })
            });
            rows.truncate(10);
            drop(scene);
            if let Some(id) = game.start_controller(Controller::NameEntry)? {
                return Ok(Transition::NameEntry(id));
            }
        }
        self.finish_score(base, game, false)?;
        Ok(Transition::Idle)
    }
    fn finish_score(
        &self,
        base: &Base,
        game: &mut ActionHost<'_, impl Host>,
        entry: bool,
    ) -> Result<()> {
        let level = game.level().level_id;
        let table = game.required_object(b"DB_Levelfreischaltung", 52)?;
        if (level as usize) < game.scene.borrow().tables[&table].rows.len() {
            game.set_table_cell(table, level, 0, &Value::integer(1))?;
        }
        if entry {
            let name = game.table_cell(game.required_object(b"DB_Options", 52)?, 0, 9)?;
            let name = name.string()?;
            let hiscore = format!("DB_Highscore_Lv{level:02}");
            let scores = game.required_object(hiscore.as_bytes(), 52)?;
            let mut scene = game.scene.borrow_mut();
            for row in &mut scene.tables.get_mut(&scores).unwrap().rows {
                if matches!(&row[0],Cell::String(n) if n==b"xxxxxxxxxxxxxxxxxxxx") {
                    row[0] = Cell::String(name.into());
                }
            }
            drop(scene);
            let end = game.controller(Controller::End);
            set_flag(
                game,
                b"Menu_ScriptParameters",
                1,
                &Value::object(OBJECT, end),
            )?;
            set_flag(game, b"Menu_ScriptParameters", 0, &Value::text(b"next"))?;
        }
        game.scene
            .borrow_mut()
            .save_database(game.key, base.startup.events);
        game.start_controller(if entry {
            Controller::HighScores
        } else {
            Controller::End
        })?;
        milestone(
            game,
            if entry {
                LevelEvent::HighScore
            } else {
                LevelEvent::EndMenu
            },
        )
    }
    fn handle(
        &mut self,
        base: &Base,
        event: Event,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        match event {
            Event::Menu => {
                milestone(game, LevelEvent::PreStartMenu)?;
                self.loaded = false;
                batch(base, game, 2, true)?;
                self.state = Transition::MenuBackdrop;
            }
            Event::Load => {
                game.notify(Role::Game, Signal::BlendFadeIn);
                self.state = Transition::LoadFade(0.);
            }
            Event::Start => {
                game.start_controller(Controller::Ingame)?;
                game.notify(Role::Sound, Signal::StartLevel);
                milestone(game, LevelEvent::Start)?;
            }
            Event::Pause | Event::Resume => self.pause(base, game, event == Event::Pause)?,
            Event::Quit => {
                game.retire_dynamic_objects();
                milestone(game, LevelEvent::Quit)?;
                game.scene.borrow_mut().request_exit();
            }
            Event::Dead => {
                game.start_controller(Controller::GameOver)?;
                game.notify(Role::Game, Signal::MouseOn);
                milestone(game, LevelEvent::Dead)?;
            }
            Event::End => {
                // Timed reward pieces may still arrive between stop and PreEnd.
                game.run.pre_end();
                milestone(game, LevelEvent::PreEnd)?;
                game.notify(Role::Game, Signal::MouseOn);
                if let Some(id) = game.start_controller(Controller::Score)? {
                    self.state = Transition::Settlement(id);
                }
            }
            Event::Reset => {
                game.notify(Role::Game, Signal::BlendFadeIn);
                game.reset_pieces()?;
                self.state = Transition::ResetFade(0.);
            }
            Event::Next | Event::Exit => {
                game.notify(Role::Sound, Signal::MenuLoad);
                game.notify(Role::Sound, Signal::EndMusic);
                game.notify(Role::Game, Signal::BlendFadeIn);
                self.state = Transition::ExitFade(0., event == Event::Next);
            }
            Event::MouseOn | Event::MouseOff => {
                self.show_cursor = event == Event::MouseOn;
                game.scene
                    .borrow_mut()
                    .environment
                    .insert("cursor_visible".into(), Value::truth(false));
            }
            Event::FadeIn | Event::FadeOut => {
                let into_black = event == Event::FadeIn;
                self.fade = Some(Fade {
                    into_black,
                    elapsed: None,
                });
                if into_black {
                    let mut scene = game.scene.borrow_mut();
                    if let Some(id) = scene.find_global(b"Blackfade", 27) {
                        scene.set_visibility(id, true, false)?;
                    }
                }
            }
        }
        Ok(())
    }
    fn advance_effects(
        &mut self,
        base: &Base,
        input: &dyn FrameInput,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let mut scene = game.scene.borrow_mut();
        if self.show_cursor && input.mouse_relative().iter().any(|v| *v != 0.) {
            scene
                .environment
                .insert("cursor_visible".into(), Value::truth(true));
        }
        if let Some(fade) = &mut self.fade {
            let Some(elapsed) = fade.elapsed else {
                fade.elapsed = Some(0.);
                return Ok(());
            };
            let elapsed = elapsed + input.delta_millis();
            fade.elapsed = Some(elapsed);
            let f = (elapsed / if fade.into_black { 400. } else { 700. }).min(1.);
            let value = base.flow.fade_curve.y(f);
            let alpha = if fade.into_black { value } else { 1. - value };
            if let Some(id) = scene.find_global(b"BlackFadeMat", 30) {
                scene
                    .object_mut(id)?
                    .properties
                    .insert("diffuse".into(), Value::floats(COLOR, [0., 0., 0., alpha]));
            }
            if !fade.into_black {
                let id = scene.resolve(game.key, base.progress_material)?;
                let mut color = base.progress_colors[1];
                color[3] = alpha;
                scene
                    .object_mut(id)?
                    .properties
                    .insert("diffuse".into(), Value::floats(COLOR, color));
                if f >= 1. {
                    if let Some(id) = scene.find_global(b"Blackfade", 27) {
                        scene.set_visibility(id, false, false)?;
                    }
                    let sprite = scene.resolve(game.key, base.progress_sprite)?;
                    scene.set_visibility(sprite, false, false)?;
                    scene.restore_initial(sprite)?;
                }
            }
            if f >= 1. {
                self.fade = None;
            }
        }
        Ok(())
    }
    pub fn advance(
        &mut self,
        base: &Base,
        input: &dyn FrameInput,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if self.level_controllers.is_some()
            && self.pending.is_empty()
            && !self.show_cursor
            && self.fade.is_none()
            && matches!(self.state, Transition::Idle)
        {
            return Ok(true);
        }
        if self.level_controllers.is_none() {
            self.bind_level_controllers(game)?;
        }
        for event in std::mem::take(&mut self.pending) {
            self.handle(base, event, game)?;
        }
        self.advance_effects(base, input, game)?;
        let dt = input.delta_millis();
        self.state = match self.state {
            Transition::MenuBackdrop if self.loaded => {
                game.start_controller(Controller::Home)?;
                game.notify(Role::Game, Signal::BlendFadeOut);
                if int(game, b"GameSettings", 5)? != 0 {
                    game.notify(Role::Game, Signal::MouseOn);
                }
                milestone(game, LevelEvent::PostStartMenu)?;
                Transition::Idle
            }
            Transition::LoadFade(t) if t + dt >= 500. => {
                milestone(game, LevelEvent::PreLoad)?;
                game.start_controller(Controller::Progress)?;
                self.unloaded = false;
                batch(base, game, 2, false)?;
                Transition::UnloadBackdrop
            }
            Transition::LoadFade(t) => Transition::LoadFade(t + dt),
            Transition::UnloadBackdrop if self.unloaded => {
                {
                    let mut scene = game.scene.borrow_mut();
                    for (key, value) in [
                        "fog_mode",
                        "fog_start",
                        "fog_end",
                        "fog_density",
                        "fog_color",
                    ]
                    .into_iter()
                    .zip(&base.flow.level_fog)
                    {
                        scene.environment.insert(key.into(), value.clone());
                    }
                }
                self.start_build(game, false)?
            }
            Transition::Build(id, next) if !game.is_scheduled(id) => {
                game.notify(Role::Game, Signal::StartLevel);
                milestone(
                    game,
                    if next {
                        LevelEvent::PostNext
                    } else {
                        LevelEvent::PostLoad
                    },
                )?;
                Transition::Idle
            }
            Transition::ResetFade(t) if t + dt >= 500. => {
                milestone(game, LevelEvent::PreReset)?;
                game.notify(Role::Game, Signal::MouseOff);
                self.stop_level_controllers(game)?;
                Transition::ResetBall(2)
            }
            Transition::ResetFade(t) => Transition::ResetFade(t + dt),
            Transition::ResetBall(n) if n > 1 => Transition::ResetBall(n - 1),
            Transition::ResetBall(_) => {
                if let Some(id) = game.level().active_ball {
                    game.host.mechanism_body(id, None, &game.context())?;
                }
                self.reset_checkpoints(game)?;
                Transition::ResetSector(self.sector_off(game)?)
            }
            Transition::ResetSector(id) if !game.is_scheduled(id) => {
                self.restore_level(base, game, false)?;
                game.host.set_physics_globals(base.flow.gravity, 2.)?;
                game.notify(Role::Game, Signal::StartLevel);
                milestone(game, LevelEvent::PostReset)?;
                Transition::Idle
            }
            Transition::ExitFade(t, next) if t + dt >= 500. => {
                if next {
                    game.update_level(|level| level.level_id += 1);
                    game.start_controller(Controller::Progress)?;
                }
                milestone(
                    game,
                    if next {
                        LevelEvent::PreNext
                    } else {
                        LevelEvent::PreExit
                    },
                )?;
                game.notify(Role::Balls, Signal::ExitLevel);
                Transition::ExitPieces(2, next)
            }
            Transition::ExitFade(t, next) => Transition::ExitFade(t + dt, next),
            Transition::ExitPieces(n, next) if n > 1 => Transition::ExitPieces(n - 1, next),
            Transition::ExitPieces(_, next) => {
                game.reset_pieces()?;
                self.stop_level_controllers(game)?;
                self.reset_checkpoints(game)?;
                Transition::ExitSector(self.sector_off(game)?, next)
            }
            Transition::ExitSector(id, next) if !game.is_scheduled(id) => {
                game.set_controller(Controller::Music, false, false)?;
                let bodies = game
                    .scene
                    .borrow()
                    .objects()
                    .filter(|o| o.class == 41)
                    .map(|o| o.id)
                    .collect::<Vec<_>>();
                for id in bodies {
                    game.host.mechanism_body(id, None, &game.context())?;
                }
                self.restore_level(base, game, true)?;
                Transition::ExitDelay(10, next)
            }
            Transition::ExitDelay(n, next) if n > 1 => Transition::ExitDelay(n - 1, next),
            Transition::ExitDelay(_, next) => {
                batch(base, game, 1, false)?;
                Transition::UnloadLevel(game.context().global(base.unload_batch)?, next)
            }
            Transition::UnloadLevel(id, next) if !game.is_scheduled(id) => {
                if next {
                    self.start_build(game, true)?
                } else {
                    game.notify(Role::Game, Signal::StartMenu);
                    milestone(game, LevelEvent::PostExit)?;
                    game.update_level(|level| level.level_id = 1);
                    Transition::Idle
                }
            }
            Transition::Settlement(id) if !game.is_scheduled(id) => self.score(base, game)?,
            Transition::NameEntry(id) if !game.is_scheduled(id) => {
                self.finish_score(base, game, true)?;
                Transition::Idle
            }
            state => state,
        };
        Ok(true)
    }
}
