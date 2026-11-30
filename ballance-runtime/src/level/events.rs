//! Checkpoint handoff, the pause key, and the transitions to death or settlement.
use crate::runtime::{ActionHost, Notification};
use crate::{
    Error, FrameInput, Result,
    host::{Host, LevelEvent},
};
use ballance_host::{
    assets::{
        parameter::{COLOR, FLOAT, Value},
        scene::SceneResource,
    },
    scene::{
        Matrix, SceneContext,
        parameters::{ParameterGraph, ParameterView},
    },
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LevelEvents {
    pub controller: u32,
    pub owner: u32,
    pub level: u32,
    pub sectors: u32,
    pub sector_manager: u32,
    pub checkpoints: u32,
    pub reset_points: u32,
    pub checkpoint: u32,
    pub disable_pause: u32,
    pub was_paused: u32,
    pub god_mode: u32,
    pub level_manager: u32,
    pub sounds: u32,
    pub balls: u32,
    pub ball: u32,
    pub camera_frame: u32,
    pub camera: u32,
    pub cloud: u32,
    pub clip: [f32; 2],
    pub sky_colors: [[f32; 4]; 2],
    pub sky_fade_ms: f32,
    pub game_over_ms: f32,
    pub finish_ms: [f32; 2],
    pub restore_ms: f32,
}
impl LevelEvents {
    pub(crate) fn valid(&self, s: &SceneResource) -> bool {
        s.owners.get(&self.owner).is_some_and(|o| {
            o.scripts.contains(&self.controller) && o.scripts.contains(&self.sector_manager)
        }) && [self.level, self.sectors]
            .iter()
            .all(|&id| s.tables.contains_key(&id))
            && [
                self.checkpoints,
                self.reset_points,
                self.checkpoint,
                self.disable_pause,
                self.was_paused,
                self.god_mode,
                self.level_manager,
                self.sounds,
                self.balls,
                self.ball,
                self.camera_frame,
                self.camera,
                self.cloud,
            ]
            .iter()
            .all(|id| s.parameters.entries.contains_key(id))
            && [self.sky_fade_ms, self.game_over_ms, self.restore_ms]
                .into_iter()
                .chain(self.finish_ms)
                .all(|v| v.is_finite() && v > 0.)
    }
}

#[derive(Clone, Default)]
enum CheckpointTransition {
    #[default]
    Idle,
    WaitingForSector(u32),
    Next(u8),
    Place {
        frames: u8,
        entity: u32,
        matrix: Matrix,
    },
}
#[derive(Clone, Default)]
enum Ending {
    #[default]
    Playing,
    StopCounter(u8),
    Waiting {
        elapsed: f32,
        duration: f32,
        held: [bool; 3],
    },
    Settled(f32),
    RemoveBall,
    RestoreLevel,
}
#[derive(Clone, Default)]
enum GameOver {
    #[default]
    Idle,
    StopCounter(u8),
    Waiting(f32),
}
#[derive(Clone, Default)]
pub(crate) struct EventState {
    pub active: bool,
    initialized: bool,
    owner: Option<u32>,
    finish_reached: Notification,
    game_over: Notification,
    checkpoint_reached: Notification,
    checkpoint: CheckpointTransition,
    ending: Ending,
    loss: GameOver,
    cloud_fade: Option<(u32, f32)>,
    pause_next_frame: bool,
    pause_enabled: bool,
    escape_held: bool,
    cheat_finish: bool,
    cheat_life: bool,
    cheat_life_held: bool,
}
impl EventState {
    pub(super) fn receive(&mut self, kind: crate::Signal) -> bool {
        match kind {
            crate::Signal::LevelFinish => self.finish_reached.receive(),
            crate::Signal::GameOver => self.game_over.receive(),
            crate::Signal::CheckpointReached => self.checkpoint_reached.receive(),
            _ => false,
        }
    }
    pub(crate) fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self::default();
        }
        self.active = active;
    }
}

fn object(p: &ParameterView<'_>, binding: u32) -> Result<Option<u32>> {
    p.read_with(binding, Value::object_id)
}
fn set_cell(
    scene: &mut SceneContext,
    table: u32,
    row: i32,
    column: i32,
    value: &Value,
    params: &ParameterGraph,
) -> Result<bool> {
    scene
        .tables
        .get_mut(&table)
        .ok_or_else(|| Error("missing level event table".into()))?
        .set_cell(row, column, value, params)
}
fn checkpoint(
    scene: &SceneContext,
    table: Option<u32>,
    row: i32,
    values: &ParameterGraph,
) -> Result<Option<(u32, Matrix)>> {
    let Some(table) = table.and_then(|id| scene.tables.get(&id)) else {
        return Ok(None);
    };
    let Some(matrix) = table.cell_value(row, 0, values)? else {
        return Ok(None);
    };
    let Some(entity) = table
        .cell_value(row, 1, values)?
        .map(|v| v.object_id())
        .transpose()?
        .flatten()
    else {
        return Ok(None);
    };
    let array = matrix.float_values()?;
    let (rows, rest) = array.as_chunks::<4>();
    let matrix = Matrix::try_from(rows)
        .ok()
        .filter(|_| rest.is_empty())
        .ok_or_else(|| Error("invalid checkpoint matrix".into()))?;
    Ok(Some((entity, matrix)))
}
fn first_controller(scene: &SceneContext, entity: u32) -> Result<Option<u32>> {
    Ok(scene.object(entity)?.scripts.first().copied())
}
fn send(game: &mut ActionHost<'_, impl Host>, _owner: u32, target: Option<u32>, kind: &[u8]) {
    if let (Some(to), Some(signal)) = (target, crate::Signal::from_bytes(kind)) {
        game.send_to(signal, to);
    }
}
impl EventState {
    pub(crate) fn advance(
        &mut self,
        d: &LevelEvents,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let r = game.context();
        let owner = match self.owner {
            Some(id) => id,
            None => {
                let id = r.global(d.owner)?;
                self.owner = Some(id);
                id
            }
        };
        if !self.initialized {
            self.initialized = true;
            p.write(d.checkpoint, Value::integer(1))?;
            let placement = checkpoint(
                &r.scene.borrow(),
                object(p, d.checkpoints)?,
                0,
                r.parameters,
            )?;
            let Some((entity, matrix)) = placement else {
                self.active = false;
                return Ok(false);
            };
            let script = {
                let mut scene = r.scene.borrow_mut();
                scene.set_matrix(entity, matrix, true)?;
                scene.set_visibility(entity, true, true)?;
                first_controller(&scene, entity)?
            };
            if let Some(script) = script {
                game.request(script, true, true, true)?;
            }
            self.cheat_life = p.read_with(d.god_mode, Value::as_word)? == 1;
            self.cheat_finish = self.cheat_life;
            self.finish_reached = Notification::Waiting;
            self.game_over = Notification::Waiting;
        }
        let new_pause = p.read_with(d.disable_pause, Value::as_word)? == 0;
        if new_pause && !self.pause_enabled {
            self.escape_held = false;
        }
        self.pause_enabled = new_pause;
        if std::mem::take(&mut self.pause_next_frame) {
            p.write(d.was_paused, Value::truth(true))?;
        }
        let escape = input.key_held(1);
        if self.pause_enabled && escape && !self.escape_held {
            let sound_group = object(p, d.sounds)?;
            let level_manager = object(p, d.level_manager)?;
            send(game, owner, sound_group, b"Menu_Click");
            send(game, owner, Some(owner), b"BallNav deactivate");
            send(game, owner, sound_group, b"BallNav deactivate");
            send(game, owner, level_manager, b"Pause Level");
            send(game, owner, Some(owner), b"Pause Level");
            send(game, owner, sound_group, b"Pause Level");
            self.pause_next_frame = true;
        }
        self.escape_held = escape;
        if self.cheat_finish && input.key_held(4) {
            self.cheat_finish = false;
            send(game, owner, Some(owner), b"Level_Finish");
        }
        if self.cheat_life {
            let cheat_down = input.key_held(3);
            if cheat_down && !self.cheat_life_held {
                send(game, owner, Some(owner), b"Life_Up");
            }
            self.cheat_life_held = cheat_down;
        }

        let reached = self.checkpoint_reached.take();
        let finish = self.finish_reached.take();
        let lost = self.game_over.take();
        if !reached {
            self.checkpoint_reached = Notification::Waiting;
        }
        self.advance_checkpoint(d, owner, p, game)?;
        if reached {
            self.reach_checkpoint(d, p, game)?;
        }
        self.advance_ending(d, owner, input, p, game)?;
        self.advance_loss(d, owner, input.delta_millis(), p, game)?;
        for (triggered, event) in [
            (finish, LevelEvent::FinishReached),
            (lost, LevelEvent::GameOver),
        ] {
            if !triggered {
                continue;
            }
            game.host.level_event(event, &r)?;
            send(game, owner, Some(owner), b"CamNav deactivate");
            send(game, owner, Some(owner), b"BallNav deactivate");
            send(game, owner, object(p, d.sounds)?, b"BallNav deactivate");
            match event {
                LevelEvent::FinishReached => self.ending = Ending::StopCounter(2),
                _ => self.loss = GameOver::StopCounter(2),
            }
        }
        Ok(true)
    }
    fn reach_checkpoint(
        &mut self,
        d: &LevelEvents,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let r = game.context();
        game.host.level_event(LevelEvent::CheckpointReached, &r)?;
        let index = p.read_with(d.checkpoint, Value::as_int)?;
        let resets = object(p, d.reset_points)?;
        let level = r.global(d.level)?;
        let sectors = r.global(d.sectors)?;
        let manager = r.global(d.sector_manager)?;
        let mut scene = r.scene.borrow_mut();
        let Some(table) = resets.and_then(|id| scene.tables.get(&id)) else {
            return Ok(());
        };
        let Some(matrix) = table.cell_value(index, 0, r.parameters)? else {
            return Ok(());
        };
        set_cell(&mut scene, level, 0, 3, &matrix, r.parameters)?;
        set_cell(
            &mut scene,
            sectors,
            0,
            2,
            &Value::integer(index),
            r.parameters,
        )?;
        let next = Value::integer(index.wrapping_add(1));
        p.write(d.checkpoint, next.clone())?;
        set_cell(&mut scene, sectors, 0, 1, &next, r.parameters)?;
        game.progress.on_table_write(sectors, 0, 1, &next);
        drop(scene);
        game.request(manager, true, true, true)?;
        self.checkpoint = CheckpointTransition::WaitingForSector(manager);
        Ok(())
    }
    fn advance_checkpoint(
        &mut self,
        d: &LevelEvents,
        owner: u32,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let r = game.context();
        match &mut self.checkpoint {
            CheckpointTransition::Idle => {}
            CheckpointTransition::WaitingForSector(id) => {
                if !game.is_scheduled(*id) {
                    self.checkpoint = CheckpointTransition::Next(2);
                }
            }
            CheckpointTransition::Next(frames) => {
                *frames -= 1;
                if *frames != 0 {
                    return Ok(());
                }
                let row = p.read_with(d.checkpoint, Value::as_int)?.wrapping_sub(1);
                let placement = checkpoint(
                    &r.scene.borrow(),
                    object(p, d.checkpoints)?,
                    row,
                    r.parameters,
                )?;
                if let Some((entity, matrix)) = placement {
                    let level = r.global(d.level)?;
                    let mut scene = r.scene.borrow_mut();
                    set_cell(&mut scene, level, 0, 4, &Value::integer(0), r.parameters)?;
                    let script = first_controller(&scene, entity)?;
                    drop(scene);
                    if let Some(script) = script {
                        game.request(script, true, true, true)?;
                    }
                    self.checkpoint = CheckpointTransition::Place {
                        frames: 2,
                        entity,
                        matrix,
                    };
                } else {
                    send(
                        game,
                        owner,
                        object(p, d.sounds)?,
                        b"last Checkpoint reached",
                    );
                    game.host.level_event(LevelEvent::CheckpointReady, &r)?;
                    self.checkpoint = CheckpointTransition::Idle;
                }
            }
            CheckpointTransition::Place {
                frames,
                entity,
                matrix,
            } => {
                *frames -= 1;
                if *frames != 0 {
                    return Ok(());
                }
                let level = r.global(d.level)?;
                let mut scene = r.scene.borrow_mut();
                scene.set_matrix(*entity, *matrix, true)?;
                scene.set_visibility(*entity, true, true)?;
                set_cell(&mut scene, level, 0, 4, &Value::integer(1), r.parameters)?;
                let script = first_controller(&scene, *entity)?;
                drop(scene);
                if let Some(script) = script {
                    game.request(script, true, true, true)?;
                }
                game.host.level_event(LevelEvent::CheckpointReady, &r)?;
                self.checkpoint = CheckpointTransition::Idle;
            }
        }
        Ok(())
    }
    fn advance_loss(
        &mut self,
        d: &LevelEvents,
        owner: u32,
        dt: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if let GameOver::StopCounter(frames) = &mut self.loss {
            *frames -= 1;
            if *frames != 0 {
                return Ok(());
            }
            p.write(d.disable_pause, Value::truth(true))?;
            send(game, owner, Some(owner), b"Counter inactive");
            self.loss = GameOver::Waiting(0.);
        }
        if let GameOver::Waiting(elapsed) = &mut self.loss {
            *elapsed += dt;
            if *elapsed >= d.game_over_ms {
                if let Some(frame) = object(p, d.camera_frame)? {
                    game.scene.borrow_mut().set_parent(frame, None)?;
                }
                send(game, owner, object(p, d.level_manager)?, b"Dead");
                self.loss = GameOver::Idle;
            }
        }
        Ok(())
    }
    fn advance_ending(
        &mut self,
        d: &LevelEvents,
        owner: u32,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let dt = input.delta_millis();
        let r = game.context();
        if let Ending::StopCounter(frames) = &mut self.ending {
            *frames -= 1;
            if *frames != 0 {
                return Ok(());
            }
            p.write(d.disable_pause, Value::truth(true))?;
            send(game, owner, Some(owner), b"Counter inactive");
            let level = r.global(d.level)?;
            let mut scene = r.scene.borrow_mut();
            if let Some(frame) = object(p, d.camera_frame)? {
                scene.set_parent(frame, None)?;
            }
            let Some(camera) = object(p, d.camera)? else {
                self.ending = Ending::Playing;
                return Ok(());
            };
            let camera = scene.object_mut(camera)?;
            camera
                .properties
                .insert("camera_near".into(), Value::real(FLOAT, d.clip[0]));
            camera
                .properties
                .insert("camera_far".into(), Value::real(FLOAT, d.clip[1]));
            self.cloud_fade = object(p, d.cloud)?.map(|entity| (entity, 0.));
            let quest = scene.tables[&level]
                .cell_value(0, 0, r.parameters)?
                .ok_or_else(|| Error("missing finish level".into()))?
                .as_int()?;
            self.ending = Ending::Waiting {
                elapsed: 0.,
                duration: d.finish_ms[usize::from(quest >= 12)],
                held: [false; 3],
            };
        }
        if let Some((cloud, elapsed)) = &mut self.cloud_fade {
            *elapsed += dt;
            let t = (*elapsed / d.sky_fade_ms).min(1.);
            let colors = std::array::from_fn(|i| {
                let color = d.sky_colors[0][i] + (d.sky_colors[1][i] - d.sky_colors[0][i]) * t;
                ((color * 255.) as i32 as u32 & 255) as f32 * (1. / 255.)
            });
            let mut scene = r.scene.borrow_mut();
            if let Some(mesh) = scene.object(*cloud)?.current_mesh {
                let data = scene.mesh_mut(mesh)?;
                data.flags |= 0x80;
                data.colors.resize(data.positions.len(), colors);
                data.colors.fill(colors);
                scene
                    .object_mut(mesh)?
                    .properties
                    .insert("vertex_specular".into(), Value::floats(COLOR, [0.; 4]));
            }
            if *elapsed > d.sky_fade_ms {
                self.cloud_fade = None;
            }
        }
        match &mut self.ending {
            Ending::Waiting {
                elapsed,
                duration,
                held,
            } => {
                *elapsed += dt;
                let keys = [1, 28, 57].map(|key| input.key_held(key));
                let skip = keys.iter().zip(held.iter()).any(|(on, was)| *on && !*was);
                *held = keys;
                if *elapsed >= *duration || skip {
                    if skip {
                        send(game, owner, object(p, d.sounds)?, b"Menu_Click");
                    }
                    send(game, owner, object(p, d.level_manager)?, b"End Level");
                    send(game, owner, object(p, d.balls)?, b"End Level");
                    self.ending = Ending::Settled(dt);
                }
            }
            Ending::Settled(elapsed) => {
                *elapsed += dt;
                if *elapsed >= d.restore_ms {
                    let level = r.global(d.level)?;
                    let mut scene = r.scene.borrow_mut();
                    set_cell(&mut scene, level, 0, 4, &Value::integer(0), r.parameters)?;
                    let balloon = scene.find_global(b"PE_Balloon Script", 8);
                    drop(scene);
                    if let Some(id) = balloon {
                        game.request(id, true, true, true)?;
                    }
                    self.ending = Ending::RemoveBall;
                }
            }
            Ending::RemoveBall => {
                if let Some(ball) = object(p, d.ball)? {
                    game.host.mechanism_body(ball, None, &r)?;
                    r.scene.borrow_mut().restore_initial(ball)?;
                }
                self.ending = Ending::RestoreLevel;
            }
            Ending::RestoreLevel => {
                let level = r.global(d.level)?;
                set_cell(
                    &mut r.scene.borrow_mut(),
                    level,
                    0,
                    4,
                    &Value::integer(1),
                    r.parameters,
                )?;
                self.ending = Ending::Playing;
            }
            _ => {}
        }
        Ok(())
    }
}
