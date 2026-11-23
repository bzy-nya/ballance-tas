//! TT Extra's authored collectible controller, including its satellite scripts.
use super::*;
use crate::context::{Matrix, inverse, point, rotation_matrix, vector};
use ballance_runtime::reward::{self, Phase, Reward, distance_squared as distance};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExtraRewardMode {
    #[default]
    Simulate,
    /// Award the trigger bonus and all remaining pieces through the authored outputs.
    Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
enum RewardPhase {
    Idle = -1,
    Armed = 0,
    Releasing = 1,
    Collecting = 2,
    Settled = 3,
}

impl RewardPhase {
    fn read(c: &BlockContext<'_>) -> Result<Self> {
        Ok(match c.local_with(4, Value::as_int)? {
            0 => Self::Armed,
            1 => Self::Releasing,
            2 => Self::Collecting,
            3 => Self::Settled,
            _ => Self::Idle,
        })
    }

    fn set(self, c: &mut BlockContext<'_>) -> Result<()> {
        c.set_local(4, Value::integer(self as i32))
    }
}

const ORBIT_AXES: [[f32; 3]; 6] = [
    [0.0, 1.0, 0.0],
    [0.0, 0.0, 1.0],
    [1.0, 0.0, 0.0],
    [0.5, 0.5, 0.707],
    [0.707, -0.707, 0.0],
    [-0.5, -0.5, 0.707],
];

#[derive(Debug, Clone)]
struct Orbit {
    parent: Matrix,
    inverse: Matrix,
    angle: u32,
    rotations: Vec<Matrix>,
}

impl Orbit {
    fn new(parent: Matrix, angle: f32, count: usize) -> Result<Self> {
        Ok(Self {
            parent,
            inverse: inverse(parent)?,
            angle: angle.to_bits(),
            rotations: ORBIT_AXES[..count.min(ORBIT_AXES.len())]
                .iter()
                .map(|&axis| rotation_matrix(axis, angle))
                .collect(),
        })
    }

    fn refresh(&mut self, parent: Matrix, angle: f32) -> Result<()> {
        if !self
            .parent
            .iter()
            .flatten()
            .zip(parent.iter().flatten())
            .all(|(a, b)| a.to_bits() == b.to_bits())
        {
            self.inverse = inverse(parent)?;
            self.parent = parent;
        }
        if self.angle != angle.to_bits() {
            for (rotation, &axis) in self.rotations.iter_mut().zip(&ORBIT_AXES) {
                *rotation = rotation_matrix(axis, angle);
            }
            self.angle = angle.to_bits();
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Satellite {
    id: u32,
    previous: [f32; 3],
    force: f32,
    active: bool,
}
#[derive(Debug, Clone)]
pub(crate) struct Extra {
    balls: Vec<Satellite>,
    floor: Option<u32>,
    center: u32,
    orbit: Option<Box<Orbit>>,
    native: Option<Reward>,
    particle_children: Option<bool>,
}

impl Extra {
    fn update_orbit(
        &mut self,
        scene: &mut SceneContext,
        target: u32,
        matrix: Matrix,
        angle: f32,
        position_only: bool,
    ) -> Result<()> {
        let orbit = match &mut self.orbit {
            Some(orbit) => {
                orbit.refresh(matrix, angle)?;
                orbit
            }
            slot => slot.insert(Box::new(Orbit::new(matrix, angle, self.balls.len())?)),
        };
        for (i, ball) in self.balls.iter().enumerate() {
            let rotation = orbit
                .rotations
                .get(i)
                .copied()
                .unwrap_or(orbit.rotations[0]);
            // Extra.cpp reads the current position before rotating and
            // renormalizing it on each tick, including between pickups.
            let step = |position| {
                let mut p = vector(rotation, point(orbit.inverse, position));
                let length = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
                if length > 0.0 && length != 2.0 {
                    p.iter_mut().for_each(|v| *v *= (1.0 / length) * 2.0);
                }
                point(matrix, p)
            };
            if position_only {
                scene.move_reward_satellite(ball.id, step)?;
            } else {
                let mut satellite = scene.matrix(ball.id)?;
                let position = step(satellite[3][..3].try_into().unwrap());
                satellite[3][..3].copy_from_slice(&position);
                scene.set_matrix_with_parent_frame(
                    ball.id,
                    satellite,
                    true,
                    Some((target, &matrix, &orbit.inverse)),
                )?;
            }
        }
        Ok(())
    }
}
fn scalar(c: &BlockContext<'_>, slot: usize) -> Result<f32> {
    c.input_with(slot, Value::float)
}
fn local(c: &BlockContext<'_>, slot: usize) -> Result<f32> {
    c.local_with(slot, Value::float)
}
fn award_pieces(c: &mut BlockContext<'_>, count: i32) -> Result<()> {
    c.set_output(0, Value::integer(count))?;
    c.activate_output(1)
}

impl<R: Host> SessionRunner<'_, R> {
    fn extra_position(&self, id: u32) -> Result<[f32; 3]> {
        Ok(self.scene.borrow().matrix(id)?[3][..3].try_into().unwrap())
    }
    fn extra_move(&self, id: u32, position: [f32; 3]) -> Result<()> {
        let mut scene = self.scene.borrow_mut();
        let mut m = scene.matrix(id)?;
        m[3][..3].copy_from_slice(&position);
        scene.set_matrix(id, m, true)
    }
    fn extra_show(&self, id: u32, show: bool) -> Result<()> {
        self.scene.borrow_mut().object_mut(id)?.hidden = !show;
        Ok(())
    }
    fn extra_script(&mut self, id: u32, active: bool) -> Result<()> {
        let script = {
            let scene = self.scene.borrow();
            scene
                .children(id)?
                .first()
                .and_then(|id| scene.object(*id).ok())
                .and_then(|o| o.scripts.first())
                .copied()
        };
        if let Some(script) = script {
            self.request(script, active, active, false)?;
        }
        Ok(())
    }
    fn extra_initialize(&mut self, c: &mut BlockContext<'_>, target: u32) -> Result<Extra> {
        let count = c.input_value(1)?.as_int()?.clamp(1, 9);
        let flying = c.input_value(12)?.boolean()?;
        let child = |offset: usize, prefix: &[u8]| -> Result<Option<u32>> {
            let scene = self.scene.borrow();
            Ok(scene.children(target)?.iter().copied().find(|id| {
                scene
                    .object(*id)
                    .is_ok_and(|o| o.name.get(offset..).is_some_and(|n| n.starts_with(prefix)))
            }))
        };
        // These prefixes/offsets are part of the TT Extra prototype's native contract.
        let floor = child(14, b"Floor")?;
        let center = child(14, b"Ball0")?
            .ok_or_else(|| Error("TT Extra: missing center billboard".into()))?;
        if !flying && floor.is_none() {
            return Err(Error("TT Extra: missing floor billboard".into()));
        }
        let step = scalar(c, 9)? / count as f32;
        let mut force = scalar(c, 7)? - step;
        let mut balls = Vec::new();
        for i in 1..=count {
            let id = child(18, i.to_string().as_bytes())?
                .ok_or_else(|| Error("TT Extra: missing satellite billboard".into()))?;
            force += step;
            balls.push(Satellite {
                id,
                previous: self.extra_position(id)?,
                force,
                active: true,
            });
        }
        if let Some(floor) = floor {
            self.extra_show(floor, false)?;
            let mut scene = self.scene.borrow_mut();
            let object = scene.object_mut(floor)?;
            object.activity &= !8;
            self.schedule.objects.change(object.ck_id, floor, -1);
        }
        self.extra_script(center, false)?;
        self.extra_show(center, false)?;
        for ball in &balls {
            self.extra_script(ball.id, false)?;
            self.extra_show(ball.id, false)?;
        }
        c.set_local(2, Value::object(ENTITY_3D, floor))?;
        c.set_local(3, Value::object(ENTITY_3D, Some(center)))?;
        RewardPhase::Armed.set(c)?;
        c.set_local(5, Value::truth(true))?;
        c.set_local(6, Value::real(FLOAT, scalar(c, 10)?))?;
        c.set_local(7, Value::integer(count))?;
        Ok(Extra {
            balls,
            floor,
            center,
            orbit: None,
            native: None,
            particle_children: None,
        })
    }
    pub(super) fn extra_lifecycle(
        &mut self,
        event: Lifecycle,
        c: &mut BlockContext<'_>,
    ) -> Result<()> {
        let id = self.scene.borrow().resolve(self.key, c.node)?;
        let removed = self.scene.borrow_mut().extras.remove(&id);
        if let Some(extra) = removed {
            for ball in &extra.balls {
                self.extra_show(ball.id, true)?;
            }
        }
        c.set_local(5, Value::truth(false))?;
        RewardPhase::Idle.set(c)?;
        if matches!(event, Lifecycle::Load | Lifecycle::Attach) {
            c.set_local(0, Value::truth(false))?;
        }
        Ok(())
    }
    pub(super) fn extra(&mut self, c: &mut BlockContext<'_>) -> Result<BlockResult> {
        let (id, instant) = {
            let scene = self.scene.borrow();
            (
                scene.resolve(self.key, c.node)?,
                scene.extra_reward_mode == ExtraRewardMode::Instant,
            )
        };
        let target = self.target(c)?;
        let initialized = c.local_value(5)?.boolean()?;
        let mut extra = self.scene.borrow_mut().extras.remove(&id);
        let off = c.input_active(1)?;
        let on = c.input_active(0)?;
        let initialize = c.input_active(2)?;
        if off {
            c.consume_input(1)?;
            c.set_local(0, Value::truth(false))?;
            if instant && initialized && RewardPhase::read(c)? == RewardPhase::Collecting {
                let left = c.local_value(7)?.as_int()?;
                if left > 0 {
                    // A stop request can arrive on the tick after the bonus.
                    c.set_local(7, Value::integer(0))?;
                    RewardPhase::Settled.set(c)?;
                    award_pieces(c, left)?;
                }
            }
            if !instant && let Some(extra) = &extra {
                self.extra_script(extra.center, false)?;
                self.extra_show(extra.center, false)?;
                if let Some(floor) = extra.floor
                    && !c.input_value(12)?.boolean()?
                {
                    self.extra_show(floor, false)?;
                }
                for ball in &extra.balls {
                    self.extra_script(ball.id, false)?;
                    self.extra_show(ball.id, false)?;
                }
            }
            if let Some(extra) = extra {
                self.scene.borrow_mut().extras.insert(id, extra);
            }
            return Ok(BlockResult::Done);
        }
        if on || initialize {
            c.consume_input(if on { 0 } else { 2 })?;
            if !initialized {
                extra = Some(self.extra_initialize(c, target)?);
            }
        }
        if initialize && !on || (!on && !c.local_value(0)?.boolean()?) {
            if let Some(extra) = extra {
                self.scene.borrow_mut().extras.insert(id, extra);
            }
            return Ok(if initialize && !initialized {
                BlockResult::Done
            } else {
                BlockResult::ActivateNextFrame
            });
        }
        let mut extra = extra.ok_or_else(|| Error("TT Extra: missing initialized state".into()))?;
        let use_native = !instant
            && c.action() == Some(ballance_runtime::machines::Action::Reward)
            && self.key.split('#').next() == Some("P_Extra_Point");
        let exact = !instant && c.local_value(11)?.boolean()?;
        if on {
            c.set_local(0, Value::truth(true))?;
            if !instant {
                c.set_local(8, Value::real(FLOAT, c.input.delta_millis() * 0.001))?;
                if exact {
                    c.set_local(9, Value::integer(c.input_value(13)?.as_int()?))?;
                }
                self.extra_show(extra.center, true)?;
                if let Some(floor) = extra.floor
                    && !c.input_value(12)?.boolean()?
                {
                    self.extra_show(floor, true)?;
                }
                for ball in &extra.balls {
                    self.extra_script(ball.id, true)?;
                    self.extra_show(ball.id, true)?;
                }
            }
        }
        if use_native {
            let mut state = match extra.native.take() {
                Some(state) => state,
                None => Reward::new(extra.balls.len() as i32, local(c, 6)?),
            };
            if on {
                state.enable(
                    c.input.delta_millis(),
                    exact.then(|| c.input_value(13)?.as_int()).transpose()?,
                );
            }
            self.advance_reward(c, target, &mut extra, &mut state, exact)?;
            extra.native = Some(state);
            self.scene.borrow_mut().extras.insert(id, extra);
            return Ok(BlockResult::ActivateNextFrame);
        }
        if exact {
            let mut delay = c.local_value(9)?.as_int()?.wrapping_sub(1);
            if delay == 0 {
                c.set_local(8, Value::real(FLOAT, c.input.delta_millis() * 0.001))?;
                delay = c.input_value(13)?.as_int()?;
            }
            c.set_local(9, Value::integer(delay))?;
        }
        match RewardPhase::read(c)? {
            RewardPhase::Armed => {
                let ball = c
                    .input_value(0)?
                    .object_id()?
                    .ok_or_else(|| Error("TT Extra: null player ball".into()))?;
                let mut position = self.extra_position(ball)?;
                let activation = scalar(c, 2)?;
                let matrix = self.scene.borrow().matrix(target)?;
                if distance(matrix[3][..3].try_into().unwrap(), position) > activation * activation
                {
                    if !instant {
                        let angle = scalar(c, 4)? * local(c, 8)?;
                        extra.update_orbit(
                            &mut self.scene.borrow_mut(),
                            target,
                            matrix,
                            angle,
                            false,
                        )?;
                    }
                } else {
                    if instant {
                        RewardPhase::Collecting
                    } else {
                        RewardPhase::Releasing
                    }
                    .set(c)?;
                    if !instant {
                        if let Some(floor) = extra.floor
                            && !c.input_value(12)?.boolean()?
                        {
                            self.extra_show(floor, false)?;
                        }
                        self.extra_script(extra.center, false)?;
                        self.extra_show(extra.center, false)?;
                        self.extra_script(extra.center, true)?;
                        for ball in &mut extra.balls {
                            ball.previous = self.extra_position(ball.id)?;
                        }
                    }
                    c.set_output(0, Value::integer(1))?;
                    c.activate_output(0)?;
                    if !instant {
                        position[1] -= 2.1;
                        c.set_local(10, Value::floats(VECTOR, position))?;
                    }
                }
            }
            RewardPhase::Releasing => {
                let mut away = c.local_value(10)?.vector()?;
                away[1] -= 3.0;
                let time = local(c, 6)? - c.input.delta_millis();
                if time <= 0.0 {
                    RewardPhase::Collecting.set(c)?;
                } else {
                    c.set_local(6, Value::real(FLOAT, time))?;
                    let force = scalar(c, 5)? * local(c, 8)?;
                    let damping = scalar(c, 6)?;
                    for ball in &mut extra.balls {
                        let p = self.extra_position(ball.id)?;
                        let next = reward::scatter(p, ball.previous, away, damping, force);
                        ball.previous = p;
                        self.extra_move(ball.id, next)?;
                    }
                }
            }
            RewardPhase::Collecting => {
                let mut left = c.local_value(7)?.as_int()?;
                if left <= 0 {
                    RewardPhase::Settled.set(c)?;
                    c.activate_output(2)?;
                } else if instant {
                    // Both scoring outputs share Current Hits. Publish the
                    // trigger first and the piece count on the next tick.
                    c.set_local(7, Value::integer(0))?;
                    award_pieces(c, left)?;
                } else {
                    let hits =
                        self.collect_reward_pieces(c, &mut extra.balls, local(c, 8)?, false)?;
                    left -= hits;
                    c.set_local(7, Value::integer(left))?;
                    if hits > 0 {
                        award_pieces(c, hits)?;
                    }
                }
            }
            RewardPhase::Idle | RewardPhase::Settled => (),
        }
        self.scene.borrow_mut().extras.insert(id, extra);
        Ok(BlockResult::ActivateNextFrame)
    }

    fn advance_reward(
        &mut self,
        c: &mut BlockContext<'_>,
        target: u32,
        extra: &mut Extra,
        state: &mut Reward,
        exact: bool,
    ) -> Result<()> {
        let skip_particles =
            self.scene.borrow().particle_mode == crate::particles::ParticleMode::Skip;
        if skip_particles && extra.particle_children.is_none() {
            let mut scene = self.scene.borrow_mut();
            let mut particle_children = true;
            for satellite in &extra.balls {
                particle_children &= scene.cache_reward_children(satellite.id)?;
            }
            extra.particle_children = Some(particle_children);
        }
        let position_only = skip_particles && extra.particle_children == Some(true);
        let delta_ms = c.input.delta_millis();
        let dt = state.tick_clock(delta_ms, exact, || c.input_with(13, Value::as_int))?;
        self.resources.mechanism_stats.reward_frames += 1;
        match state.phase {
            Phase::Orbiting => {
                let player = self.reward_player(c)?;
                let activation = scalar(c, 2)?;
                let matrix = self.scene.borrow().matrix(target)?;
                if distance(matrix[3][..3].try_into().unwrap(), player) > activation * activation {
                    self.orbit_reward(extra, target, matrix, scalar(c, 4)? * dt, position_only)?;
                } else {
                    state.trigger(player);
                    self.start_reward_release(c, extra)?;
                }
            }
            Phase::Scattering { .. } => {
                if let Some(origin) = state.scatter_frame(delta_ms) {
                    let force = scalar(c, 5)? * dt;
                    let damping = scalar(c, 6)?;
                    for ball in &mut extra.balls {
                        let p = self.extra_position(ball.id)?;
                        let next = reward::scatter(p, ball.previous, origin, damping, force);
                        ball.previous = p;
                        self.move_reward_piece(ball.id, next, position_only)?;
                    }
                } else {
                    RewardPhase::Collecting.set(c)?;
                }
            }
            Phase::Collecting => {
                if state.remaining_pieces <= 0 {
                    state.phase = Phase::Settled;
                    RewardPhase::Settled.set(c)?;
                    c.activate_output(2)?;
                } else {
                    let hits =
                        self.collect_reward_pieces(c, &mut extra.balls, dt, position_only)?;
                    state.remaining_pieces -= hits;
                    if hits != 0 {
                        self.resources.mechanism_stats.reward_piece_hits += hits as u64;
                        c.set_local(7, Value::integer(state.remaining_pieces))?;
                        award_pieces(c, hits)?;
                    }
                }
            }
            Phase::Settled => {}
        }
        Ok(())
    }

    fn orbit_reward(
        &mut self,
        extra: &mut Extra,
        target: u32,
        matrix: Matrix,
        angle: f32,
        position_only: bool,
    ) -> Result<()> {
        extra.update_orbit(
            &mut self.scene.borrow_mut(),
            target,
            matrix,
            angle,
            position_only,
        )?;
        if position_only {
            self.resources.mechanism_stats.reward_position_updates += extra.balls.len() as u64;
        }
        Ok(())
    }

    pub(super) fn advance_quiet_reward(
        &mut self,
        c: &mut BlockContext<'_>,
        step_controller: bool,
        proximity_delay: Option<u32>,
    ) -> Result<bool> {
        let mut next_delay = None;
        if let Some(slot) = proximity_delay {
            let delay = c.parameters.read_with(slot, Value::as_int)?;
            let next = delay.wrapping_sub(1);
            if next <= 0 {
                // An actual distance sample may activate the controller.
                return Ok(false);
            }
            next_delay = Some((slot, next));
        }
        if step_controller {
            let target = self.target(c)?;
            let (id, matrix, position_only) = {
                let scene = self.scene.borrow();
                let id = scene.resolve(self.key, c.node)?;
                let Some(extra) = scene.extras.get(&id) else {
                    return Ok(false);
                };
                let skip_particles = scene.particle_mode == crate::particles::ParticleMode::Skip;
                if !extra
                    .native
                    .as_ref()
                    .is_some_and(|reward| reward.phase == Phase::Orbiting)
                    || skip_particles && extra.particle_children.is_none()
                    || !c.local_with(0, Value::boolean)?
                {
                    return Ok(false);
                }
                (
                    id,
                    scene.matrix(target)?,
                    skip_particles && extra.particle_children == Some(true),
                )
            };
            let activation = scalar(c, 2)?;
            let player = self.reward_player(c)?;
            let outside =
                distance(matrix[3][..3].try_into().unwrap(), player) > activation * activation;
            if !outside {
                return Ok(false);
            }
            let exact = c.local_with(11, Value::boolean)?;
            let speed = scalar(c, 4)?;
            let mut scene = self.scene.borrow_mut();
            // Orbit updates write entity transforms without dispatching other
            // rewards. Borrow the controller separately while updating them.
            let mut controllers = std::mem::take(&mut scene.extras);
            let result = (|| {
                let extra = controllers.get_mut(&id).expect("active reward");
                let dt = extra.native.as_mut().expect("native reward").tick_clock(
                    c.input.delta_millis(),
                    exact,
                    || c.input_with(13, Value::as_int),
                )?;
                extra.update_orbit(&mut scene, target, matrix, speed * dt, position_only)?;
                Ok::<_, Error>(extra.balls.len())
            })();
            scene.extras = controllers;
            let satellite_count = result?;
            let stats = &mut self.resources.mechanism_stats;
            stats.reward_position_updates += if position_only { satellite_count as u64 } else { 0 };
            stats.reward_frames += 1;
        }
        let stats = &mut self.resources.mechanism_stats;
        if let Some((slot, next)) = next_delay {
            c.parameters.write(slot, Value::integer(next))?;
            stats.proximity_polls += 1;
        }
        stats.reward_direct_frames += 1;
        Ok(true)
    }

    fn reward_player(&self, c: &BlockContext<'_>) -> Result<[f32; 3]> {
        let id = c
            .input_with(0, Value::object_id)?
            .ok_or_else(|| Error("TT Extra: null player ball".into()))?;
        self.extra_position(id)
    }

    fn start_reward_release(&mut self, c: &mut BlockContext<'_>, extra: &mut Extra) -> Result<()> {
        RewardPhase::Releasing.set(c)?;
        if let Some(floor) = extra.floor
            && !c.input_with(12, Value::boolean)?
        {
            self.extra_show(floor, false)?;
        }
        self.extra_script(extra.center, false)?;
        self.extra_show(extra.center, false)?;
        self.extra_script(extra.center, true)?;
        for ball in &mut extra.balls {
            ball.previous = self.extra_position(ball.id)?;
        }
        c.set_output(0, Value::integer(1))?;
        c.activate_output(0)
    }

    fn move_reward_piece(
        &mut self,
        id: u32,
        position: [f32; 3],
        position_only: bool,
    ) -> Result<()> {
        if position_only {
            self.scene
                .borrow_mut()
                .move_reward_satellite(id, |_| position)?;
            self.resources.mechanism_stats.reward_position_updates += 1;
            Ok(())
        } else {
            self.extra_move(id, position)
        }
    }

    fn collect_reward_pieces(
        &mut self,
        c: &BlockContext<'_>,
        balls: &mut [Satellite],
        dt: f32,
        position_only: bool,
    ) -> Result<i32> {
        let player = self.reward_player(c)?;
        let damping = scalar(c, 8)?;
        let threshold = scalar(c, 3)?;
        let mut hits = 0;
        for (i, ball) in balls.iter_mut().enumerate() {
            if !ball.active {
                continue;
            }
            let position = self.extra_position(ball.id)?;
            if distance(player, position) <= threshold {
                hits += 1;
                ball.active = false;
                self.extra_script(ball.id, false)?;
                self.extra_show(ball.id, false)?;
                if let Some(group) = c.input_with(11, Value::object_id)? {
                    let frame = self.scene.borrow().object(group)?.group.get(i).copied();
                    if let Some(frame) = frame {
                        self.extra_move(frame, position)?;
                        let script = self.scene.borrow().object(frame)?.scripts.first().copied();
                        if let Some(script) = script {
                            self.request(script, true, true, false)?;
                        }
                    }
                }
            } else {
                let next = reward::pursue(position, ball.previous, player, damping, ball.force, dt);
                ball.previous = position;
                self.move_reward_piece(ball.id, next, position_only)?;
            }
        }
        Ok(hits)
    }
}
