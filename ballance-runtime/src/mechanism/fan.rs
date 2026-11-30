//! The fan wakes its rotor at a distance and lifts balls inside its air column.
use super::proximity::{DistanceRule, Sensor, Trigger};
use crate::{
    Error, FrameInput, Result,
    host::{Host, Lifecycle, Movement, RuntimeContext},
    particles::{ParticleSource, SourceState},
    runtime::ActionHost,
};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    scene::{self, media::WaveTimeline, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fan {
    pub setup: u32,
    pub controller: u32,
    pub blades: u32,
    pub level: u32,
    pub level_output: u32,
    pub position_output: u32,
    pub ball_output: u32,
    pub ball_position: u32,
    pub wake_center: u32,
    pub sound_center: u32,
    pub wind_center: u32,
    pub air_column: u32,
    pub wake_distance: DistanceRule,
    pub wind_distance: DistanceRule,
    pub sound_distance: DistanceRule,
    pub wind_handle: u32,
    pub strength: u32,
    pub basis: u32,
    pub direction: [f32; 3],
    pub sound_pool: u32,
    pub sound_row: u32,
    pub sound: u32,
    pub can_start_sound: u32,
    pub can_stop_sound: u32,
    pub sounds: Vec<Vec<u8>>,
    pub volume_near: f32,
    pub volume_far: f32,
    pub rotor: u32,
    pub axis: [f32; 3],
    pub angular_speed: f32,
    pub streams: [ParticleSource; 2],
}

impl Fan {
    pub(crate) fn actors(&self) -> [u32; 3] {
        [self.setup, self.controller, self.blades]
    }

    pub(crate) fn valid(&self, resource: &SceneResource) -> bool {
        let parameter = |id| resource.parameters.entries.contains_key(&id);
        self.actors().into_iter().all(|id| {
            resource
                .owners
                .values()
                .any(|owner| owner.scripts.contains(&id))
        }) && [
            self.level,
            self.level_output,
            self.position_output,
            self.ball_output,
            self.ball_position,
            self.wake_center,
            self.sound_center,
            self.wind_center,
            self.air_column,
            self.sound_pool,
            self.sound_row,
            self.sound,
            self.can_start_sound,
            self.can_stop_sound,
            self.rotor,
            self.strength,
            self.basis,
        ]
        .into_iter()
        .all(parameter)
            && (self.wind_handle as usize) < resource.objects.len()
            && self.streams.iter().all(|s| s.valid(self.blades, resource))
            && self.volume_near.is_finite()
            && self.volume_far > self.volume_near
            && self.angular_speed.is_finite()
            && self
                .direction
                .iter()
                .chain(&self.axis)
                .all(|v| v.is_finite())
    }

    pub(crate) fn handles(&self) -> impl Iterator<Item = u32> {
        self.streams
            .each_ref()
            .map(|e| e.handle)
            .into_iter()
            .chain([self.wind_handle])
    }

    pub(crate) fn notify(
        &self,
        id: u32,
        event: Lifecycle,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if let Some(stream) = self.streams.iter().find(|s| s.handle == id) {
            stream.notify(event, p, &game.context())?;
        } else if id == self.wind_handle
            && matches!(
                event,
                Lifecycle::Load | Lifecycle::Attach | Lifecycle::Reset | Lifecycle::Delete
            )
        {
            let handle = game.context().global(id)?;
            game.host
                .movement(Movement::Release { handle }, game.scene, game.parameters)?;
        }
        Ok(())
    }
}

fn object(p: &ParameterView<'_>, slot: u32) -> Result<u32> {
    p.read_with(slot, Value::object_id)?
        .ok_or_else(|| Error("missing fan object".into()))
}

fn write_object(p: &mut ParameterView<'_>, output: u32, id: Option<u32>) -> Result<()> {
    let kind = p.read_with(output, |v| Ok(v.guid))?;
    p.write(output, Value::object(kind, id))
}

#[derive(Clone, Copy)]
struct Actor {
    active: bool,
    start: bool,
}

#[derive(Clone)]
pub(crate) struct FanState {
    actors: [Actor; 3],
    streams: [SourceState; 2],
    outer: Sensor,
    column: Sensor,
    audible: Sensor,
    awake: bool,
    watching: bool,
    lifting: bool,
    adjust_volume: bool,
    release_after: u8,
}

impl FanState {
    pub(crate) fn new(def: &Fan) -> Self {
        Self {
            actors: [Actor {
                active: false,
                start: true,
            }; 3],
            streams: def.streams.each_ref().map(SourceState::new),
            outer: Sensor::default(),
            column: Sensor::default(),
            audible: Sensor::default(),
            awake: false,
            watching: false,
            lifting: false,
            adjust_volume: false,
            release_after: 0,
        }
    }

    pub(crate) fn active(&self, def: &Fan, actor: u32) -> bool {
        def.actors()
            .iter()
            .position(|&id| id == actor)
            .is_some_and(|i| self.actors[i].active)
    }

    pub(crate) fn activate(
        &mut self,
        def: &Fan,
        actor: u32,
        enabled: bool,
        reset: bool,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let i = def
            .actors()
            .iter()
            .position(|&id| id == actor)
            .ok_or_else(|| Error("unknown fan actor".into()))?;
        self.actors[i].active = enabled;
        self.actors[i].start |= reset;
        if actor == def.blades {
            for (stream, state) in def.streams.iter().zip(&mut self.streams) {
                state.activate(stream, enabled, reset, p, &game.context())?;
            }
        } else if actor == def.controller && reset {
            def.notify(def.wind_handle, Lifecycle::Reset, p, game)?;
            self.awake = false;
            self.watching = false;
            self.lifting = false;
            self.adjust_volume = false;
            self.release_after = 0;
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn controller_sleep_frames(&self) -> u32 {
        if self.actors[1].active
            && !self.actors[1].start
            && self.watching
            && !self.awake
            && !self.adjust_volume
            && self.release_after == 0
        {
            self.outer.sleep_frames()
        } else {
            0
        }
    }

    #[inline]
    pub(crate) fn fast_forward_controller_sleep(&mut self, skipped: u32) {
        self.outer.fast_forward(skipped);
    }

    pub(crate) fn advance(
        &mut self,
        def: &Fan,
        actor: u32,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let i = def
            .actors()
            .iter()
            .position(|&id| id == actor)
            .ok_or_else(|| Error("unknown fan actor".into()))?;
        let start = std::mem::take(&mut self.actors[i].start);
        let active = if actor == def.setup {
            if start {
                self.setup(def, p, &game.context())?;
            }
            false
        } else if actor == def.blades {
            self.turn_blades(def, input, p, &game.context())?;
            true
        } else {
            self.wind(def, start, p, game)?;
            self.watching || self.adjust_volume || self.release_after > 0
        };
        self.actors[i].active = active;
        Ok(active)
    }

    fn setup(&self, def: &Fan, p: &mut ParameterView<'_>, r: &RuntimeContext<'_>) -> Result<()> {
        let mut scene = r.scene.borrow_mut();
        let level = scene.find_global(b"CurrentLevel", 52);
        write_object(p, def.level_output, level)?;
        let Some(level) = level else { return Ok(()) };
        let Some(ball) = scene.tables[&level].cell_value(0, 2, r.parameters)? else {
            return Ok(());
        };
        write_object(p, def.position_output, ball.object_id()?)?;
        let pool = object(p, def.sound_pool)?;
        let pool = scene
            .tables
            .get_mut(&pool)
            .ok_or_else(|| Error("missing fan sound pool".into()))?;
        for (row, name) in def.sounds.iter().enumerate() {
            pool.set_cell(row as i32, 0, &Value::text(name), r.parameters)?;
        }
        Ok(())
    }

    fn turn_blades(
        &mut self,
        def: &Fan,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        // The rear emitter draws its particles before the front emitter.
        self.streams[0].advance(&def.streams[0], input, p, r)?;
        let rotor = object(p, def.rotor)?;
        let angle = def.angular_speed * (input.delta_millis() * 0.001);
        if angle.abs() >= f32::EPSILON {
            let mut scene = r.scene.borrow_mut();
            let old = scene.matrix(rotor)?;
            let rotation = scene::rotation_matrix(scene::vector(old, def.axis), angle);
            let mut matrix = scene::multiply(old, rotation);
            matrix[3] = old[3];
            scene.set_matrix(rotor, matrix, false)?;
        }
        self.streams[1].advance(&def.streams[1], input, p, r)?;
        Ok(())
    }

    fn wind(
        &mut self,
        def: &Fan,
        start: bool,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let r = RuntimeContext {
            resource: game.key,
            scene: game.scene,
            parameters: game.parameters,
        };
        if self.release_after > 0 {
            self.release_after -= 1;
            if self.release_after == 0 {
                Self::reserve_voice(
                    def,
                    p.read_with(def.sound_row, Value::as_int)?,
                    false,
                    p,
                    &r,
                )?;
            }
        }
        if start {
            let id = object(p, def.level)?;
            let flag = game.scene.borrow().tables[&id].cell_value(0, 4, game.parameters)?;
            self.watching = flag
                .as_ref()
                .map(Value::boolean)
                .transpose()?
                .unwrap_or(false);
            if !self.watching {
                game.request(r.global(def.controller)?, false, false, false)?;
                game.request(r.global(def.blades)?, false, false, false)?;
                self.set_lift(def, false, game)?;
                self.stop_voice(def, p, &r)?;
                self.awake = false;
                return Ok(());
            }
        }
        if !self.watching {
            return Ok(());
        }
        let detected = self.outer.tick_objects(
            start,
            def.wake_distance,
            [def.ball_position, def.wake_center],
            p,
            &r,
        )?;
        let waking = matches!(detected, Some(Trigger::Enter));
        if waking {
            self.awake = true;
            p.write(def.can_start_sound, Value::truth(true))?;
            p.write(def.can_stop_sound, Value::truth(false))?;
            game.request(r.global(def.blades)?, true, true, true)?;
            self.set_lift(def, false, game)?;
        } else if matches!(detected, Some(Trigger::Leave)) {
            game.request(r.global(def.blades)?, false, false, false)?;
            self.awake = false;
        }
        if !self.awake {
            if self.adjust_volume {
                if let Some(id) = p.read_with(def.sound, Value::object_id)? {
                    Self::volume(def, id, p, &r)?;
                }
            }
            return Ok(());
        }
        match self.column.tick_objects(
            waking,
            def.wind_distance,
            [def.ball_position, def.wind_center],
            p,
            &r,
        )? {
            Some(Trigger::Enter) => {
                let level = object(p, def.level)?;
                if let Some(v) =
                    game.scene.borrow().tables[&level].cell_value(0, 1, game.parameters)?
                {
                    write_object(p, def.ball_output, v.object_id()?)?;
                }
            }
            Some(Trigger::Inside) => {
                if let Some(ball) = p.read_with(def.ball_output, Value::object_id)? {
                    let overlapping = game.scene.borrow().boxes_intersect(
                        ball,
                        false,
                        object(p, def.air_column)?,
                        false,
                    )?;
                    if overlapping != self.lifting {
                        self.set_lift(def, overlapping, game)?;
                    }
                }
            }
            _ => {}
        }
        let sound = self.audible.tick_objects(
            waking,
            def.sound_distance,
            [def.ball_position, def.sound_center],
            p,
            &r,
        )?;
        if matches!(sound, Some(Trigger::Enter)) {
            self.start_voice(def, p, &r)?;
        } else if matches!(sound, Some(Trigger::Leave)) {
            self.stop_voice(def, p, &r)?;
        } else if self.adjust_volume
            && let Some(id) = p.read_with(def.sound, Value::object_id)?
        {
            Self::volume(def, id, p, &r)?;
        }
        Ok(())
    }

    fn set_lift(
        &mut self,
        def: &Fan,
        lifting: bool,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.lifting = lifting;
        let r = game.context();
        let handle = r.global(def.wind_handle)?;
        let movement = if lifting {
            Movement::Push {
                handle,
                ball: r.global(def.ball_output)?,
                camera: r.global(def.basis)?,
                strength: r.global(def.strength)?,
                direction: def.direction,
            }
        } else {
            Movement::Release { handle }
        };
        game.host.movement(movement, game.scene, game.parameters)
    }

    fn reserve_voice(
        def: &Fan,
        row: i32,
        used: bool,
        p: &ParameterView<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        let pool = object(p, def.sound_pool)?;
        r.scene
            .borrow_mut()
            .tables
            .get_mut(&pool)
            .ok_or_else(|| Error("missing fan sound pool".into()))?
            .set_cell(row, 1, &Value::integer(i32::from(used)), r.parameters)?;
        Ok(())
    }

    fn start_voice(
        &mut self,
        def: &Fan,
        p: &mut ParameterView<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        if !p.read_with(def.can_start_sound, Value::boolean)? {
            return Ok(());
        }
        p.write(def.can_start_sound, Value::truth(false))?;
        p.write(def.can_stop_sound, Value::truth(true))?;
        let pool = object(p, def.sound_pool)?;
        let scene = r.scene.borrow();
        let table = &scene.tables[&pool];
        let Some(row) = table.find_row(1, 1, &Value::integer(0), 0, r.parameters)? else {
            return Ok(());
        };
        p.write(def.sound_row, Value::integer(row as i32))?;
        let Some(name) = table.cell_value(row as i32, 0, r.parameters)? else {
            return Ok(());
        };
        let id = scene.find_global(name.string()?, 25);
        drop(scene);
        write_object(p, def.sound, id)?;
        Self::reserve_voice(def, row as i32, true, p, r)?;
        if let Some(id) = id {
            self.adjust_volume = true;
            Self::volume(def, id, p, r)?;
            let mut scene = r.scene.borrow_mut();
            if let Some((sound, time, audio)) = scene.wave_transport(id) {
                *time = WaveTimeline {
                    playing: sound.duration_ms > 0.,
                    looping: true,
                    ..Default::default()
                };
                if audio {
                    sound.set_timeline(*time);
                }
            }
        }
        Ok(())
    }

    fn stop_voice(
        &mut self,
        def: &Fan,
        p: &mut ParameterView<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        if !p.read_with(def.can_stop_sound, Value::boolean)? {
            return Ok(());
        }
        p.write(def.can_start_sound, Value::truth(true))?;
        p.write(def.can_stop_sound, Value::truth(false))?;
        self.adjust_volume = false;
        if let Some(id) = p.read_with(def.sound, Value::object_id)? {
            Self::volume(def, id, p, r)?;
            let mut scene = r.scene.borrow_mut();
            if let Some((sound, time, audio)) = scene.wave_transport(id) {
                time.playing = false;
                time.paused = false;
                if audio {
                    sound.set_timeline(*time);
                }
                if self.release_after == 0 {
                    self.release_after = 2;
                }
            }
        }
        Ok(())
    }

    fn volume(def: &Fan, id: u32, p: &ParameterView<'_>, r: &RuntimeContext<'_>) -> Result<()> {
        let mut scene = r.scene.borrow_mut();
        let ball = scene.matrix(object(p, def.ball_position)?)?[3];
        let local = scene::point(
            scene::inverse(scene.matrix(object(p, def.sound_center)?)?)?,
            [ball[0], ball[1], ball[2]],
        );
        let distance = local.iter().map(|n| n * n).sum::<f32>();
        let near = def.volume_near.powi(2);
        let far = def.volume_far.powi(2);
        let gain = if distance >= far {
            0.
        } else if distance <= near {
            1.
        } else {
            1. - (distance - near) / (far - near)
        };
        if let Some(s) = scene.sounds.get_mut(&id) {
            s.gain = 50.0f32.powf(gain) * 0.02;
        }
        Ok(())
    }
}
