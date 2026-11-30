//! Transitions between menus, loading, play, pause and settlement.
use super::Base;
use crate::runtime::ActionHost;
use crate::{
    FrameInput, Result,
    host::{Host, LevelEvent},
};
use ballance_host::{
    assets::{
        curve::Curve,
        lifecycle::Dependencies,
        parameter::{COLOR, OBJECT, Value},
        table::Cell,
    },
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
    ready: bool,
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
        self.ready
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
        if !self.ready {
            return false;
        }
        use crate::Signal;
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
fn send(game: &mut ActionHost<'_, impl Host>, base: &Base, kind: &[u8], dest: &[u8]) -> Result<()> {
    let level = game.context().global(base.owner)?;
    let target = if dest == b"Level" {
        Some(level)
    } else {
        game.scene.borrow().find_global(dest, 23)
    };
    if let (Some(id), Some(signal)) = (target, crate::Signal::from_bytes(kind)) {
        game.send_to(signal, id);
    }
    Ok(())
}
fn actor(
    game: &mut ActionHost<'_, impl Host>,
    name: &[u8],
    active: bool,
    reset: bool,
) -> Result<Option<u32>> {
    let target = game.scene.borrow().find_global(name, 8);
    if let Some(id) = target {
        game.request(id, active, reset, active)?;
    }
    Ok(target)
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
fn start_pieces(game: &mut ActionHost<'_, impl Host>) -> Result<()> {
    for name in [
        b"Ball_ResetPieces_Paper".as_slice(),
        b"Ball_ResetPieces_Wood",
        b"Ball_ResetPieces_Stone",
    ] {
        actor(game, name, true, true)?;
    }
    Ok(())
}
impl FlowState {
    fn register_scripts(&self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let table = game.required_object(b"Logic_Scripts", 52)?;
        game.scene.borrow_mut().restore_initial(table)?;
        for name in [
            b"All_Gameplay".as_slice(),
            b"All_Camera",
            b"All_Balls",
            b"All_AnimTrafo",
        ] {
            let Some(group) = game.scene.borrow().find_global(name, 23) else {
                continue;
            };
            for owner in std::iter::once(group).chain(game.group_members(name)) {
                let ids = game.scene.borrow().object(owner)?.scripts.clone();
                for id in ids {
                    if owner == group
                        && matches!(
                            game.scene.borrow().object(id)?.name.as_slice(),
                            b"Ball_ResetPieces_Paper"
                                | b"Ball_ResetPieces_Wood"
                                | b"Ball_ResetPieces_Stone"
                        )
                    {
                        continue;
                    }
                    let row =
                        game.scene
                            .borrow_mut()
                            .insert_table_row(table, None, game.parameters)?
                            as i32;
                    game.set_table_cell(table, row, 0, &Value::object(OBJECT, Some(id)))?;
                }
            }
        }
        Ok(())
    }
    fn pause(&self, base: &Base, game: &mut ActionHost<'_, impl Host>, pause: bool) -> Result<()> {
        for name in [
            b"Gameplay_Events".as_slice(),
            b"Gameplay_Ingame",
            b"Gameplay_Tutorial",
        ] {
            if !pause
                && name == b"Gameplay_Tutorial"
                && (int(game, b"CurrentLevel", 0)? != 1
                    || int(game, b"GameSettings", 12)? == 0
                    || int(game, b"IngameParameter", 3)? == 0)
            {
                continue;
            }
            actor(game, name, !pause, false)?;
        }
        if !pause {
            actor(game, b"Gameplay_Refresh", true, true)?;
            actor(game, b"Sound_Refresh", true, true)?;
        }
        game.host
            .set_physics_globals(base.flow.gravity, if pause { 0. } else { 2. })?;
        send(
            game,
            base,
            if pause { b"End Music" } else { b"Start Music" },
            b"All_Sound",
        )?;
        if int(game, b"GameSettings", 5)? != 0 {
            send(
                game,
                base,
                if pause { b"Mouse On" } else { b"Mouse Off" },
                b"Level",
            )?;
        }
        if pause {
            actor(game, b"Menu_Pause", true, true)?;
            milestone(game, LevelEvent::Pause)?;
        } else {
            send(game, base, b"BallNav activate", b"All_Gameplay")?;
            if int(game, b"IngameParameter", 4)? != 0 {
                send(game, base, b"BallNav activate", b"All_Sound")?;
            }
            milestone(game, LevelEvent::Resume)?;
        }
        Ok(())
    }
    fn start_build(
        &self,
        base: &Base,
        game: &mut ActionHost<'_, impl Host>,
        next: bool,
    ) -> Result<Transition> {
        if int(game, b"GameSettings", 5)? != 0 {
            send(game, base, b"Mouse Off", b"Level")?;
        }
        let id = game.required_object(b"Levelinit_build", 8)?;
        game.request(id, true, true, true)?;
        Ok(Transition::Build(id, next))
    }
    fn reset_checkpoints(&self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let table = game.required_object(b"Checkpoints", 52)?;
        set_flag(game, b"CurrentLevel", 4, &Value::truth(true))?;
        let count = game.scene.borrow().tables[&table].rows.len();
        for row in 0..count {
            if let Some(id) = game.table_cell(table, row as i32, 1)?.object_id()? {
                let script = game.scene.borrow().object(id)?.scripts.first().copied();
                if let Some(script) = script {
                    game.request(script, true, true, true)?;
                }
            }
        }
        set_flag(game, b"CurrentLevel", 4, &Value::truth(false))
    }
    fn deactivate_scripts(&self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let table = game.required_object(b"Logic_Scripts", 52)?;
        let count = game.scene.borrow().tables[&table].rows.len();
        for row in 0..count {
            if let Some(id) = game.table_cell(table, row as i32, 0)?.object_id()? {
                game.request(id, false, false, false)?;
            }
        }
        Ok(())
    }
    fn sector_off(&self, game: &mut ActionHost<'_, impl Host>) -> Result<u32> {
        let active = int(game, b"IngameParameter", 1)?;
        set_flag(game, b"IngameParameter", 2, &Value::integer(active))?;
        set_flag(game, b"IngameParameter", 1, &Value::integer(0))?;
        let id = game.required_object(b"Gameplay_SectorManager", 8)?;
        game.request(id, true, true, true)?;
        Ok(id)
    }
    fn restore_level(
        &self,
        base: &Base,
        game: &mut ActionHost<'_, impl Host>,
        exiting: bool,
    ) -> Result<()> {
        let ph = game.required_object(b"PH", 52)?;
        if !exiting {
            let n = game.scene.borrow().tables[&ph].rows.len();
            for r in 0..n {
                game.set_table_cell(ph, r as i32, 4, &Value::truth(true))?;
            }
        }
        let keep_members = match &base.flow.remove_group {
            Dependencies::Custom(entries) if entries.get(&23).copied().unwrap_or(0) & 1 != 0 => {
                let mut map = entries.clone();
                map.insert(23, 4);
                Dependencies::Custom(map)
            }
            policy => policy.clone(),
        };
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
        let level = int(game, b"CurrentLevel", 0)?;
        let points = int(game, b"CurrentLevel", 5)?;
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
            if let Some(id) = actor(game, b"Menu_HighscoreEntry", true, true)? {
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
        let level = int(game, b"CurrentLevel", 0)?;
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
            let end = game.scene.borrow().find_global(b"Menu_End", 8);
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
        actor(
            game,
            if entry {
                b"Menu_Highscore"
            } else {
                b"Menu_End"
            },
            true,
            true,
        )?;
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
                send(game, base, b"Blend FadeIn", b"Level")?;
                self.state = Transition::LoadFade(0.);
            }
            Event::Start => {
                actor(game, b"Gameplay_Ingame", true, true)?;
                send(game, base, b"Start Level", b"All_Sound")?;
                milestone(game, LevelEvent::Start)?;
            }
            Event::Pause | Event::Resume => self.pause(base, game, event == Event::Pause)?,
            Event::Quit => {
                game.retire_dynamic_objects();
                milestone(game, LevelEvent::Quit)?;
                game.scene.borrow_mut().request_exit();
            }
            Event::Dead => {
                actor(game, b"Menu_Dead", true, true)?;
                send(game, base, b"Mouse On", b"Level")?;
                milestone(game, LevelEvent::Dead)?;
            }
            Event::End => {
                milestone(game, LevelEvent::PreEnd)?;
                send(game, base, b"Mouse On", b"Level")?;
                if let Some(id) = actor(game, b"Menu_Score", true, true)? {
                    self.state = Transition::Settlement(id);
                }
            }
            Event::Reset => {
                send(game, base, b"Blend FadeIn", b"Level")?;
                start_pieces(game)?;
                self.state = Transition::ResetFade(0.);
            }
            Event::Next | Event::Exit => {
                send(game, base, b"Menu_Load", b"All_Sound")?;
                send(game, base, b"End Music", b"All_Sound")?;
                send(game, base, b"Blend FadeIn", b"Level")?;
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
        if self.ready
            && self.pending.is_empty()
            && !self.show_cursor
            && self.fade.is_none()
            && matches!(self.state, Transition::Idle)
        {
            return Ok(true);
        }
        if !self.ready {
            self.register_scripts(game)?;
            self.ready = true;
        }
        for event in std::mem::take(&mut self.pending) {
            self.handle(base, event, game)?;
        }
        self.advance_effects(base, input, game)?;
        let dt = input.delta_millis();
        self.state = match self.state {
            Transition::MenuBackdrop if self.loaded => {
                actor(game, b"Menu_Main", true, true)?;
                send(game, base, b"Blend FadeOut", b"Level")?;
                if int(game, b"GameSettings", 5)? != 0 {
                    send(game, base, b"Mouse On", b"Level")?;
                }
                milestone(game, LevelEvent::PostStartMenu)?;
                Transition::Idle
            }
            Transition::LoadFade(t) if t + dt >= 500. => {
                milestone(game, LevelEvent::PreLoad)?;
                actor(game, b"Loading_Screen", true, true)?;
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
                self.start_build(base, game, false)?
            }
            Transition::Build(id, next) if !game.is_scheduled(id) => {
                send(game, base, b"Start Level", b"Level")?;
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
                send(game, base, b"Mouse Off", b"Level")?;
                self.deactivate_scripts(game)?;
                Transition::ResetBall(2)
            }
            Transition::ResetFade(t) => Transition::ResetFade(t + dt),
            Transition::ResetBall(n) if n > 1 => Transition::ResetBall(n - 1),
            Transition::ResetBall(_) => {
                let current = game.required_object(b"CurrentLevel", 52)?;
                if let Some(id) = game.table_cell(current, 0, 1)?.object_id()? {
                    game.host.mechanism_body(id, None, &game.context())?;
                }
                self.reset_checkpoints(game)?;
                Transition::ResetSector(self.sector_off(game)?)
            }
            Transition::ResetSector(id) if !game.is_scheduled(id) => {
                self.restore_level(base, game, false)?;
                game.host.set_physics_globals(base.flow.gravity, 2.)?;
                send(game, base, b"Start Level", b"Level")?;
                milestone(game, LevelEvent::PostReset)?;
                Transition::Idle
            }
            Transition::ExitFade(t, next) if t + dt >= 500. => {
                if next {
                    set_flag(
                        game,
                        b"CurrentLevel",
                        0,
                        &Value::integer(int(game, b"CurrentLevel", 0)? + 1),
                    )?;
                    actor(game, b"Loading_Screen", true, true)?;
                }
                milestone(
                    game,
                    if next {
                        LevelEvent::PreNext
                    } else {
                        LevelEvent::PreExit
                    },
                )?;
                send(game, base, b"Exit Level", b"All_Balls")?;
                Transition::ExitPieces(2, next)
            }
            Transition::ExitFade(t, next) => Transition::ExitFade(t + dt, next),
            Transition::ExitPieces(n, next) if n > 1 => Transition::ExitPieces(n - 1, next),
            Transition::ExitPieces(_, next) => {
                start_pieces(game)?;
                self.deactivate_scripts(game)?;
                self.reset_checkpoints(game)?;
                Transition::ExitSector(self.sector_off(game)?, next)
            }
            Transition::ExitSector(id, next) if !game.is_scheduled(id) => {
                actor(game, b"Music_Manager", false, false)?;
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
                    self.start_build(base, game, true)?
                } else {
                    send(game, base, b"Start Menu", b"Level")?;
                    milestone(game, LevelEvent::PostExit)?;
                    set_flag(game, b"CurrentLevel", 0, &Value::integer(1))?;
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
