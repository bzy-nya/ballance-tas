//! Checkpoint handoff, the pause key, and the transitions to death or settlement.
use crate::runtime::{ActionHost, Notification};
use crate::{
    FrameInput, Result,
    host::{Host, LevelEvent},
};
use ballance_host::{
    assets::{
        parameter::{COLOR, FLOAT, Value},
        scene::SceneResource,
    },
    scene::{Matrix, SceneContext, parameters::ParameterView},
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
    pub disable_pause: u32,
    pub was_paused: u32,
    pub god_mode: u32,
    pub level_manager: u32,
    pub sounds: u32,
    pub balls: u32,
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
                self.disable_pause,
                self.was_paused,
                self.god_mode,
                self.level_manager,
                self.sounds,
                self.balls,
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
fn first_controller(scene: &SceneContext, entity: u32) -> Result<Option<u32>> {
    Ok(scene.object(entity)?.scripts().first().copied())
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
            let placement = game.run.checkpoints.first().copied();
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
            game.send_if_bound(crate::Signal::MenuClick, sound_group);
            game.send_to(crate::Signal::BallNavDeactivate, owner);
            game.send_if_bound(crate::Signal::BallNavDeactivate, sound_group);
            game.send_if_bound(crate::Signal::PauseLevel, level_manager);
            game.send_to(crate::Signal::PauseLevel, owner);
            game.send_if_bound(crate::Signal::PauseLevel, sound_group);
            self.pause_next_frame = true;
        }
        self.escape_held = escape;
        if self.cheat_finish && input.key_held(4) {
            self.cheat_finish = false;
            game.send_to(crate::Signal::LevelFinish, owner);
        }
        if self.cheat_life {
            let cheat_down = input.key_held(3);
            if cheat_down && !self.cheat_life_held {
                game.send_to(crate::Signal::LifeUp, owner);
            }
            self.cheat_life_held = cheat_down;
        }

        let reached = self.checkpoint_reached.take();
        let finish = self.finish_reached.take();
        let lost = self.game_over.take();
        if !reached {
            self.checkpoint_reached = Notification::Waiting;
        }
        self.advance_checkpoint(d, p, game)?;
        if reached {
            self.reach_checkpoint(d, game)?;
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
            game.send_to(crate::Signal::CamNavDeactivate, owner);
            game.send_to(crate::Signal::BallNavDeactivate, owner);
            game.send_if_bound(crate::Signal::BallNavDeactivate, object(p, d.sounds)?);
            match event {
                LevelEvent::FinishReached => {
                    game.run.finish_reached();
                    self.ending = Ending::StopCounter(2);
                }
                _ => self.loss = GameOver::StopCounter(2),
            }
        }
        Ok(true)
    }
    fn reach_checkpoint(
        &mut self,
        d: &LevelEvents,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let r = game.context();
        game.host.level_event(LevelEvent::CheckpointReached, &r)?;
        let index = game.level().sector;
        let respawn = game.run.respawn(index)?;
        let manager = r.global(d.sector_manager)?;
        game.update_level(|level| {
            level.respawn = respawn;
            level.change_sector(index.wrapping_add(1));
        });
        game.request(manager, true, true, true)?;
        self.checkpoint = CheckpointTransition::WaitingForSector(manager);
        Ok(())
    }
    fn advance_checkpoint(
        &mut self,
        d: &LevelEvents,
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
                let row = game.level().sector.wrapping_sub(1);
                let placement = game.run.checkpoints.get(row as usize).copied();
                if let Some((entity, matrix)) = placement {
                    game.update_level(|level| level.fixtures_enabled = false);
                    let script = first_controller(&r.scene.borrow(), entity)?;
                    if let Some(script) = script {
                        game.request(script, true, true, true)?;
                    }
                    self.checkpoint = CheckpointTransition::Place {
                        frames: 2,
                        entity,
                        matrix,
                    };
                } else {
                    game.send_if_bound(crate::Signal::LastCheckpointReached, object(p, d.sounds)?);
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
                let mut scene = r.scene.borrow_mut();
                scene.set_matrix(*entity, *matrix, true)?;
                scene.set_visibility(*entity, true, true)?;
                game.update_level(|level| level.fixtures_enabled = true);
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
            game.send_to(crate::Signal::CounterInactive, owner);
            self.loss = GameOver::Waiting(0.);
        }
        if let GameOver::Waiting(elapsed) = &mut self.loss {
            *elapsed += dt;
            if *elapsed >= d.game_over_ms {
                if let Some(frame) = object(p, d.camera_frame)? {
                    game.scene.borrow_mut().set_parent(frame, None)?;
                }
                game.send_if_bound(crate::Signal::Dead, object(p, d.level_manager)?);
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
            game.send_to(crate::Signal::CounterInactive, owner);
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
            self.ending = Ending::Waiting {
                elapsed: 0.,
                duration: d.finish_ms[usize::from(game.level().level_id >= 12)],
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
                        game.send_if_bound(crate::Signal::MenuClick, object(p, d.sounds)?);
                    }
                    game.send_if_bound(crate::Signal::EndLevel, object(p, d.level_manager)?);
                    game.send_if_bound(crate::Signal::EndLevel, object(p, d.balls)?);
                    self.ending = Ending::Settled(dt);
                }
            }
            Ending::Settled(elapsed) => {
                *elapsed += dt;
                if *elapsed >= d.restore_ms {
                    game.update_level(|level| level.fixtures_enabled = false);
                    let balloon = r.scene.borrow().find_global(b"PE_Balloon Script", 8);
                    if let Some(id) = balloon {
                        game.request(id, true, true, true)?;
                    }
                    self.ending = Ending::RemoveBall;
                }
            }
            Ending::RemoveBall => {
                if let Some(ball) = game.level().active_ball {
                    game.host.mechanism_body(ball, None, &r)?;
                    r.scene.borrow_mut().restore_initial(ball)?;
                }
                self.ending = Ending::RestoreLevel;
            }
            Ending::RestoreLevel => {
                game.update_level(|level| level.fixtures_enabled = true);
                self.ending = Ending::Playing;
            }
            _ => {}
        }
        Ok(())
    }
}
