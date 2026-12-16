//! TT Extra's authored collectible controller, including its satellite scripts.
use super::*;
use crate::context::{Matrix, inverse, point, sse_rotation as rotation_matrix, vector};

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
struct Satellite {
    id: u32,
    previous: [f32; 3],
    force: f32,
    active: bool,
}
#[derive(Debug, Clone)]
pub(super) struct Extra {
    balls: Vec<Satellite>,
    floor: Option<u32>,
    center: u32,
    orbit: Option<Box<Orbit>>,
}

impl Extra {
    fn update_orbit(
        &mut self,
        scene: &mut SceneContext,
        target: u32,
        matrix: Matrix,
        angle: f32,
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
            // GetPosition relative to the parent reads its stored local
            // translation. Inverting the world position rounds differently.
            let local = scene.local_matrix(ball.id)?[3][..3].try_into().unwrap();
            let v = vector(rotation, local).map(f64::from);
            let length = (v[2] * v[2] + v[1] * v[1] + v[0] * v[0]).sqrt();
            let scale = if length > 0.0 { 2.0 / length } else { 1.0 };
            let position = point(matrix, v.map(|x| (x * scale) as f32));
            let mut satellite = scene.matrix(ball.id)?;
            satellite[3][..3].copy_from_slice(&position);
            scene.set_matrix_with_parent_frame(
                ball.id,
                satellite,
                true,
                Some((target, &matrix, &orbit.inverse)),
            )?;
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
                .and_then(|o| o.scripts().first())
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
        })
    }
    pub(super) fn extra_lifecycle(
        &mut self,
        event: Lifecycle,
        c: &mut BlockContext<'_>,
    ) -> Result<()> {
        let id = self.scene.borrow().resolve(self.key, c.node)?;
        let removed = self.resources.extras.remove(&id);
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
                self.resources.extra_reward_mode == ExtraRewardMode::Instant,
            )
        };
        let target = self.target(c)?;
        let initialized = c.local_value(5)?.boolean()?;
        let mut extra = self.resources.extras.remove(&id);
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
                self.resources.extras.insert(id, extra);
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
                self.resources.extras.insert(id, extra);
            }
            return Ok(if initialize && !initialized {
                BlockResult::Done
            } else {
                BlockResult::ActivateNextFrame
            });
        }
        let mut extra = extra.ok_or_else(|| Error("TT Extra: missing initialized state".into()))?;
        let exact = !instant && c.local_value(11)?.boolean()?;
        if on {
            c.set_local(0, Value::truth(true))?;
            if !instant {
                c.set_local(8, Value::real(FLOAT, c.input.delta_millis() * 0.001))?;
                if exact {
                    // The first motion tick refreshes the time sample before
                    // the regular sampling interval starts.
                    c.set_local(9, Value::integer(1))?;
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
                // On only reveals the crystal. Its orbit starts next frame.
                self.resources.extras.insert(id, extra);
                return Ok(BlockResult::ActivateNextFrame);
            }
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
                        extra.update_orbit(&mut self.scene.borrow_mut(), target, matrix, angle)?;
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
                        let next = scatter(p, ball.previous, away, damping, force);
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
                    let hits = self.collect_reward_pieces(c, &mut extra.balls, local(c, 8)?)?;
                    left -= hits;
                    c.set_local(7, Value::integer(left))?;
                    if hits > 0 {
                        award_pieces(c, hits)?;
                    }
                }
            }
            RewardPhase::Idle | RewardPhase::Settled => (),
        }
        self.resources.extras.insert(id, extra);
        Ok(BlockResult::ActivateNextFrame)
    }

    fn reward_player(&self, c: &BlockContext<'_>) -> Result<[f32; 3]> {
        let id = c
            .input_with(0, Value::object_id)?
            .ok_or_else(|| Error("TT Extra: null player ball".into()))?;
        self.extra_position(id)
    }

    fn collect_reward_pieces(
        &mut self,
        c: &BlockContext<'_>,
        balls: &mut [Satellite],
        dt: f32,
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
                        let script = self
                            .scene
                            .borrow()
                            .object(frame)?
                            .scripts()
                            .first()
                            .copied();
                        if let Some(script) = script {
                            self.request(script, true, true, false)?;
                        }
                    }
                }
            } else {
                let next = pursue(position, ball.previous, player, damping, ball.force, dt);
                ball.previous = position;
                self.extra_move(ball.id, next)?;
            }
        }
        Ok(hits)
    }
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let [x, y, z] = std::array::from_fn(|i| a[i] - b[i]);
    (x * x + y * y) + z * z
}

fn scatter(p: [f32; 3], last: [f32; 3], origin: [f32; 3], damping: f32, force: f32) -> [f32; 3] {
    // TT Extra spills the Y and Z offsets. X stays in the register, as
    // do the damped velocity and the sum until the position is published.
    std::array::from_fn(|i| {
        let x = f64::from(p[i]);
        let dx = if i == 0 {
            x - f64::from(origin[i])
        } else {
            f64::from(p[i] - origin[i])
        };
        let velocity = (x - f64::from(last[i])) * f64::from(damping);
        (x + (velocity + dx * f64::from(force))) as f32
    })
}

fn pursue(
    p: [f32; 3],
    last: [f32; 3],
    player: [f32; 3],
    damping: f32,
    force: f32,
    dt: f32,
) -> [f32; 3] {
    std::array::from_fn(|i| {
        let x = f64::from(p[i]);
        let pull = (f64::from(player[i]) - x) * f64::from(force) * f64::from(dt);
        let velocity = (x - f64::from(last[i])) * f64::from(damping);
        (x + (pull + velocity)) as f32
    })
}
