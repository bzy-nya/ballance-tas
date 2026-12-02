//! The point crystal releases six orbiting pieces toward the current ball.
use super::proximity::{DistanceRule, FloorProbe, Sensor, Trigger};
use crate::{
    Error, Result,
    host::{Host, Lifecycle},
    runtime::ActionHost,
};
use ballance_host::{
    assets::{
        parameter::{ENTITY_3D, Value},
        scene::SceneResource,
    },
    frame::ExtraRewardMode,
    scene::{
        self, Matrix, SceneContext, inverse, parameters::ParameterView, point, rotation_matrix,
        vector,
    },
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointCrystal {
    pub controller: u32,
    pub owner: u32,
    pub pieces_handle: u32,
    pub player: u32,
    pub level: u32,
    pub sector: u32,
    pub objects: u32,
    pub energy: u32,
    pub gameplay_group: u32,
    pub sound_group: u32,
    pub points: [i32; 2],
    pub distance: DistanceRule,
    pub ground: FloorProbe,
    pub floor: u32,
    pub center: u32,
    pub satellites: Vec<u32>,
    pub hit_effects: u32,
    pub stop_actors: Vec<u32>,
    pub trigger_radius: f32,
    pub hit_distance_squared: f32,
    pub orbit_speed: f32,
    pub scatter_strength: f32,
    pub scatter_damping: f32,
    pub pull_strength: f32,
    pub pull_damping: f32,
    pub pull_spread: f32,
    pub scatter_ms: f32,
    pub sample_frames: Option<i32>,
}

impl PointCrystal {
    pub(crate) fn valid(&self, resource: &SceneResource) -> bool {
        let object = |id: u32| (id as usize) < resource.objects.len();
        resource
            .owners
            .get(&self.owner)
            .is_some_and(|o| o.scripts.contains(&self.controller))
            && [self.pieces_handle, self.floor, self.center]
                .into_iter()
                .chain(self.satellites.iter().copied())
                .chain(self.stop_actors.iter().copied())
                .all(object)
            && [
                self.player,
                self.level,
                self.sector,
                self.objects,
                self.energy,
                self.gameplay_group,
                self.sound_group,
                self.hit_effects,
            ]
            .into_iter()
            .all(|id| resource.parameters.entries.contains_key(&id))
            && !self.satellites.is_empty()
            && self.satellites.len() <= 9
            && self.ground.valid()
            && [
                self.trigger_radius,
                self.hit_distance_squared,
                self.orbit_speed,
                self.scatter_strength,
                self.scatter_damping,
                self.pull_strength,
                self.pull_damping,
                self.pull_spread,
                self.scatter_ms,
            ]
            .into_iter()
            .all(f32::is_finite)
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

type Position = [f32; 3];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Orbiting,
    Scattering { remaining_ms: f32, origin: Position },
    Collecting,
    Settled,
}

#[derive(Debug, Clone)]
struct Reward {
    phase: Phase,
    remaining_pieces: i32,
    release_ms: f32,
    sample_seconds: f32,
    next_sample: i32,
}

impl Reward {
    fn new(pieces: i32, release_ms: f32) -> Self {
        Self {
            phase: Phase::Orbiting,
            remaining_pieces: pieces,
            release_ms,
            sample_seconds: 0.,
            next_sample: 0,
        }
    }

    fn enable(&mut self, delta_ms: f32, sample_every: Option<i32>) {
        self.sample_seconds = delta_ms * 0.001;
        if let Some(interval) = sample_every {
            self.next_sample = interval;
        }
    }

    fn tick_clock(&mut self, delta_ms: f32, sample_every: Option<i32>) -> f32 {
        if let Some(interval) = sample_every {
            self.next_sample = self.next_sample.wrapping_sub(1);
            if self.next_sample == 0 {
                self.enable(delta_ms, Some(interval));
            }
        }
        self.sample_seconds
    }

    fn trigger(&mut self, mut player: Position) {
        player[1] -= 2.1;
        self.phase = Phase::Scattering {
            remaining_ms: self.release_ms,
            origin: player,
        };
    }

    fn scatter_frame(&mut self, delta_ms: f32) -> Option<Position> {
        let Phase::Scattering {
            remaining_ms,
            mut origin,
        } = self.phase
        else {
            return None;
        };
        let remaining_ms = remaining_ms - delta_ms;
        if remaining_ms <= 0.0 {
            self.phase = Phase::Collecting;
            None
        } else {
            self.phase = Phase::Scattering {
                remaining_ms,
                origin,
            };
            origin[1] -= 3.0;
            Some(origin)
        }
    }
}

fn distance_squared(a: Position, b: Position) -> f32 {
    let [x, y, z] = std::array::from_fn(|i| a[i] - b[i]);
    (x * x + y * y) + z * z
}

fn scatter(p: Position, last: Position, origin: Position, damping: f32, force: f32) -> Position {
    std::array::from_fn(|i| p[i] + (p[i] - last[i]) * damping + (p[i] - origin[i]) * force)
}

fn pursue(
    p: Position,
    last: Position,
    player: Position,
    damping: f32,
    force: f32,
    dt: f32,
) -> Position {
    std::array::from_fn(|i| p[i] + (p[i] - last[i]) * damping + (player[i] - p[i]) * force * dt)
}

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
    pos: [f32; 3],
    previous: [f32; 3],
    force: f32,
    active: bool,
}
#[derive(Debug, Clone)]
struct Pieces {
    balls: Vec<Satellite>,
    floor: u32,
    center: u32,
    orbit: Option<Box<Orbit>>,
    state: Reward,
    particle_children: Option<bool>,
}

impl Pieces {
    fn update_orbit_memory(&mut self, matrix: Matrix, angle: f32) -> Result<()> {
        let orbit = match &mut self.orbit {
            Some(orbit) => {
                orbit.refresh(matrix, angle)?;
                orbit
            }
            slot => slot.insert(Box::new(Orbit::new(matrix, angle, self.balls.len())?)),
        };
        for (i, ball) in self.balls.iter_mut().enumerate() {
            let rotation = orbit
                .rotations
                .get(i)
                .copied()
                .unwrap_or(orbit.rotations[0]);
            let mut p = vector(rotation, point(orbit.inverse, ball.pos));
            let length = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
            if length > 0.0 && length != 2.0 {
                p.iter_mut().for_each(|v| *v *= (1.0 / length) * 2.0);
            }
            ball.pos = point(matrix, p);
        }
        Ok(())
    }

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
        for (i, ball) in self.balls.iter_mut().enumerate() {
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
            let next = step(ball.pos);
            ball.pos = next;
            if position_only {
                scene.move_reward_satellite(ball.id, |_| next)?;
            } else {
                let mut satellite = scene.matrix(ball.id)?;
                satellite[3][..3].copy_from_slice(&next);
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
#[derive(Clone, Copy, Default)]
enum Preparation {
    #[default]
    Idle,
    Probe {
        floors: Option<u32>,
    },
    BeginWatch,
}

#[derive(Clone)]
pub(crate) struct PointState {
    pub active: bool,
    start: bool,
    preparation: Preparation,
    watching: bool,
    running: bool,
    flying: bool,
    sensor: Sensor,
    cached_owner: Option<u32>,
    cached_player: Option<u32>,
    pieces: Option<Pieces>,
    /// The level object list can contain this prefab in several sectors.
    mark_row: Option<(i32, i32)>,
}

impl Default for PointState {
    fn default() -> Self {
        Self {
            active: false,
            start: true,
            preparation: Preparation::Idle,
            watching: false,
            running: false,
            flying: false,
            sensor: Sensor::default(),
            cached_owner: None,
            cached_player: None,
            pieces: None,
            mark_row: None,
        }
    }
}

fn position(scene: &SceneContext, id: u32) -> Result<[f32; 3]> {
    Ok(scene.matrix(id)?[3][..3].try_into().unwrap())
}
fn set_position(scene: &mut SceneContext, id: u32, p: [f32; 3], position_only: bool) -> Result<()> {
    if position_only {
        return scene.move_reward_satellite(id, |_| p);
    }
    let mut matrix = scene.matrix(id)?;
    matrix[3][..3].copy_from_slice(&p);
    scene.set_matrix(id, matrix, true)
}
fn light(game: &mut ActionHost<'_, impl Host>, id: u32, active: bool) -> Result<()> {
    let actor = {
        let scene = game.scene.borrow();
        scene
            .children(id)?
            .first()
            .and_then(|child| scene.object(*child).ok())
            .and_then(|o| o.scripts.first().copied())
    };
    if let Some(actor) = actor {
        game.request(actor, active, active, false)?;
    }
    Ok(())
}
fn object(p: &ParameterView<'_>, slot: u32) -> Result<u32> {
    p.read_with(slot, Value::object_id)?
        .ok_or_else(|| Error("missing point crystal resource".into()))
}
fn send(
    game: &mut ActionHost<'_, impl Host>,
    p: &ParameterView<'_>,
    owner: u32,
    group: u32,
    kind: &[u8],
) -> Result<()> {
    if let (Some(target), Some(signal)) = (
        p.read_with(group, Value::object_id)?,
        crate::Signal::from_bytes(kind),
    ) {
        let _ = owner;
        game.send_to(signal, target);
    }
    Ok(())
}

impl PointState {
    pub(crate) fn initialized(&self) -> bool {
        self.pieces.is_some()
    }

    pub(crate) fn notify(
        &mut self,
        event: Lifecycle,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if matches!(
            event,
            Lifecycle::Load
                | Lifecycle::Attach
                | Lifecycle::Reset
                | Lifecycle::Deactivate
                | Lifecycle::Delete
        ) && let Some(pieces) = self.pieces.take()
        {
            let mut scene = game.scene.borrow_mut();
            for ball in pieces.balls {
                scene.object_mut(ball.id)?.hidden = false;
            }
        }
        Ok(())
    }

    pub(crate) fn activate(
        &mut self,
        enabled: bool,
        reset: bool,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.active = enabled;
        if reset {
            self.notify(Lifecycle::Reset, game)?;
            self.start = true;
            self.preparation = Preparation::Idle;
            self.mark_row = None;
            self.cached_owner = None;
            self.cached_player = None;
            self.running = false;
            self.watching = false;
        }
        if !enabled {
            self.notify(Lifecycle::Deactivate, game)?;
        }
        Ok(())
    }

    fn initialize(
        &mut self,
        def: &PointCrystal,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let scene = game.scene.borrow();
        let floor = scene.resolve(game.key, def.floor)?;
        let center = scene.resolve(game.key, def.center)?;
        let count = def.satellites.len();
        let step = def.pull_spread / count as f32;
        let mut force = def.pull_strength - step;
        let mut balls = Vec::with_capacity(count);
        for &id in &def.satellites {
            let id = scene.resolve(game.key, id)?;
            force += step;
            let pos = position(&scene, id)?;
            balls.push(Satellite {
                id,
                pos,
                previous: pos,
                force,
                active: true,
            });
        }
        drop(scene);
        {
            let mut scene = game.scene.borrow_mut();
            let f = scene.object_mut(floor)?;
            f.hidden = true;
            f.activity &= !8;
            game.change_owner(f.ck_id, floor, -1);
        }
        for id in std::iter::once(center).chain(balls.iter().map(|s| s.id)) {
            light(game, id, false)?;
            game.scene.borrow_mut().object_mut(id)?.hidden = true;
        }
        self.pieces = Some(Pieces {
            floor,
            center,
            balls,
            orbit: None,
            particle_children: None,
            state: Reward::new(count as i32, def.scatter_ms),
        });
        Ok(())
    }

    #[inline]
    pub(crate) fn sleep_frames(&self) -> u32 {
        if self.active
            && self.watching
            && !self.running
            && !self.start
            && self.mark_row.is_none()
            && matches!(self.preparation, Preparation::Idle)
        {
            self.sensor.sleep_frames()
        } else {
            0
        }
    }

    #[inline]
    pub(crate) fn fast_forward_sleep(&mut self, skipped: u32) {
        self.sensor.fast_forward(skipped);
    }

    pub(crate) fn advance(
        &mut self,
        def: &PointCrystal,
        delta_ms: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let owner = match self.cached_owner {
            Some(id) => id,
            None => {
                let id = game.context().global(def.owner)?;
                self.cached_owner = Some(id);
                id
            }
        };
        let instant = game.resources.extra_reward_mode == ExtraRewardMode::Instant;
        let start = std::mem::take(&mut self.start);
        let next = std::mem::take(&mut self.preparation);
        let mut start_watch = false;
        if start {
            let level = object(p, def.level)?;
            let active = game.scene.borrow().tables[&level].cell_value(0, 4, game.parameters)?;
            if let Some(active) = active {
                if active.boolean()? {
                    self.preparation = Preparation::Probe {
                        floors: game.scene.borrow().find_global(&def.ground.group, 23),
                    };
                } else {
                    self.stop(def, instant, p, game)?;
                    for &id in &def.stop_actors {
                        game.request(game.context().global(id)?, false, false, false)?;
                    }
                    let mut scene = game.scene.borrow_mut();
                    let children = scene.descendants(owner)?;
                    scene.restore_initial(owner)?;
                    for id in children {
                        scene.restore_initial(id)?;
                    }
                    if let Some(pieces) = &mut self.pieces {
                        for ball in &mut pieces.balls {
                            ball.pos = position(&scene, ball.id)?;
                        }
                    }
                    self.watching = false;
                }
            }
        } else {
            match next {
                Preparation::Probe { floors } => {
                    self.flying = !def.ground.hit(&game.scene.borrow(), owner, floors)?;
                    if self.pieces.is_none() {
                        self.initialize(def, game)?;
                    }
                    self.preparation = Preparation::BeginWatch;
                }
                Preparation::BeginWatch => {
                    self.watching = true;
                    start_watch = true;
                }
                Preparation::Idle => {}
            }
        }
        if self.running {
            self.step_motion(def, owner, delta_ms, instant, p, game)?;
        }
        if self.watching {
            let event = self.sensor.tick_player(
                start_watch,
                def.distance,
                def.player,
                def.owner,
                p,
                game,
            )?;
            match event {
                Some(Trigger::Enter) => {
                    if self.pieces.is_none() {
                        self.initialize(def, game)?;
                    }
                    self.running = true;
                    let pieces = self.pieces.as_mut().expect("initialized crystal");
                    if !instant {
                        pieces.state.enable(delta_ms, def.sample_frames);
                        game.scene.borrow_mut().object_mut(pieces.center)?.hidden = false;
                        if !self.flying {
                            game.scene.borrow_mut().object_mut(pieces.floor)?.hidden = false;
                        }
                        for s in &pieces.balls {
                            light(game, s.id, true)?;
                            game.scene.borrow_mut().object_mut(s.id)?.hidden = false;
                        }
                    }
                    self.step_motion(def, owner, delta_ms, instant, p, game)?;
                }
                Some(Trigger::Leave) => self.stop(def, instant, p, game)?,
                _ => {}
            }
        }
        if let Some((row, sector)) = self.mark_row.take() {
            self.mark_collected(def, owner, row, sector, p, game)?;
        }
        self.active = self.watching
            || self.running
            || self.mark_row.is_some()
            || !matches!(self.preparation, Preparation::Idle);
        Ok(self.active)
    }

    fn stop(
        &mut self,
        def: &PointCrystal,
        instant: bool,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.running = false;
        let Some(pieces) = self.pieces.as_mut() else {
            return Ok(());
        };
        if instant {
            if pieces.state.phase == Phase::Collecting && pieces.state.remaining_pieces > 0 {
                let count = std::mem::take(&mut pieces.state.remaining_pieces);
                pieces.state.phase = Phase::Settled;
                Self::award(
                    def,
                    game.context().global(def.owner)?,
                    count,
                    false,
                    p,
                    game,
                )?;
            }
        } else {
            light(game, pieces.center, false)?;
            game.scene.borrow_mut().object_mut(pieces.center)?.hidden = true;
            if !self.flying {
                game.scene.borrow_mut().object_mut(pieces.floor)?.hidden = true;
            }
            for s in &pieces.balls {
                light(game, s.id, false)?;
                game.scene.borrow_mut().object_mut(s.id)?.hidden = true;
            }
        }
        Ok(())
    }

    fn step_motion(
        &mut self,
        def: &PointCrystal,
        owner: u32,
        delta: f32,
        instant: bool,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let player_id = match self.cached_player {
            Some(id) => id,
            None => {
                let id = object(p, def.player)?;
                self.cached_player = Some(id);
                id
            }
        };
        let pieces = self
            .pieces
            .as_mut()
            .ok_or_else(|| Error("missing crystal pieces".into()))?;
        let dt = pieces.state.tick_clock(delta, def.sample_frames);
        let (player, skip, headless, owner_matrix) = {
            let scene = game.scene.borrow();
            let player = position(&scene, player_id)?;
            let skip = scene.particle_mode() == scene::particles::ParticleMode::Skip;
            let headless = scene.headless_presentation();
            let owner_matrix = if matches!(pieces.state.phase, Phase::Orbiting) {
                Some(scene.matrix(owner)?)
            } else {
                None
            };
            (player, skip, headless, owner_matrix)
        };
        if !headless && skip && pieces.particle_children.is_none() {
            let mut scene = game.scene.borrow_mut();
            let mut all = true;
            for b in &pieces.balls {
                all &= scene.cache_reward_children(b.id)?;
            }
            pieces.particle_children = Some(all);
        }
        let fast = headless || (skip && pieces.particle_children == Some(true));
        game.stats.reward_frames += 1;
        game.stats.reward_direct_frames += 1;
        match pieces.state.phase {
            Phase::Orbiting => {
                let matrix = owner_matrix.unwrap();
                if distance_squared(matrix[3][..3].try_into().unwrap(), player)
                    > def.trigger_radius * def.trigger_radius
                {
                    if !instant {
                        if headless {
                            pieces.update_orbit_memory(matrix, def.orbit_speed * dt)?;
                            game.stats.reward_position_updates += pieces.balls.len() as u64;
                        } else {
                            pieces.update_orbit(
                                &mut game.scene.borrow_mut(),
                                owner,
                                matrix,
                                def.orbit_speed * dt,
                                fast,
                            )?;
                            game.stats.reward_position_updates += pieces.balls.len() as u64;
                        }
                    }
                } else {
                    if instant {
                        pieces.state.phase = Phase::Collecting;
                    } else {
                        pieces.state.trigger(player);
                        if !self.flying {
                            game.scene.borrow_mut().object_mut(pieces.floor)?.hidden = true;
                        }
                        light(game, pieces.center, false)?;
                        game.scene.borrow_mut().object_mut(pieces.center)?.hidden = true;
                        light(game, pieces.center, true)?;
                        for b in &mut pieces.balls {
                            b.previous = b.pos;
                        }
                    }
                    self.watching = false;
                    if let Some(sector) = game.scene.borrow().tables[&object(p, def.sector)?]
                        .cell_value(0, 1, game.parameters)?
                    {
                        self.mark_row = Some((0, sector.as_int()?));
                    }
                    Self::award(def, owner, 1, true, p, game)?;
                }
            }
            Phase::Scattering { .. } => {
                if let Some(origin) = pieces.state.scatter_frame(delta) {
                    if headless {
                        for ball in &mut pieces.balls {
                            let pos = ball.pos;
                            let next = scatter(
                                pos,
                                ball.previous,
                                origin,
                                def.scatter_damping,
                                def.scatter_strength * dt,
                            );
                            ball.previous = pos;
                            ball.pos = next;
                            game.stats.reward_position_updates += 1;
                        }
                    } else {
                        let mut scene = game.scene.borrow_mut();
                        for ball in &mut pieces.balls {
                            let pos = position(&scene, ball.id)?;
                            let next = scatter(
                                pos,
                                ball.previous,
                                origin,
                                def.scatter_damping,
                                def.scatter_strength * dt,
                            );
                            ball.previous = pos;
                            ball.pos = next;
                            set_position(&mut scene, ball.id, next, fast)?;
                            game.stats.reward_position_updates += 1;
                        }
                    }
                }
            }
            Phase::Collecting => {
                if pieces.state.remaining_pieces <= 0 {
                    pieces.state.phase = Phase::Settled;
                    self.stop(def, instant, p, game)?;
                    return Ok(());
                }
                let mut hits = 0;
                if instant {
                    hits = pieces.state.remaining_pieces;
                } else {
                    for (i, ball) in pieces.balls.iter_mut().enumerate() {
                        if !ball.active {
                            continue;
                        }
                        let pos = if headless {
                            ball.pos
                        } else {
                            position(&game.scene.borrow(), ball.id)?
                        };
                        if distance_squared(player, pos) <= def.hit_distance_squared {
                            hits += 1;
                            ball.active = false;
                            light(game, ball.id, false)?;
                            game.scene.borrow_mut().object_mut(ball.id)?.hidden = true;
                            let group = p.read_with(def.hit_effects, Value::object_id)?;
                            let frame = group
                                .map(|id| {
                                    game.scene
                                        .borrow()
                                        .object(id)
                                        .map(|o| o.group.get(i).copied())
                                })
                                .transpose()?
                                .flatten();
                            if let Some(frame) = frame {
                                let mut scene = game.scene.borrow_mut();
                                set_position(&mut scene, frame, pos, false)?;
                                let flash = scene.object(frame)?.scripts.first().copied();
                                drop(scene);
                                if let Some(flash) = flash {
                                    game.request(flash, true, true, false)?;
                                }
                            }
                        } else {
                            let next = pursue(
                                pos,
                                ball.previous,
                                player,
                                def.pull_damping,
                                ball.force,
                                dt,
                            );
                            ball.previous = pos;
                            ball.pos = next;
                            if headless {
                                game.stats.reward_position_updates += 1;
                            } else {
                                set_position(&mut game.scene.borrow_mut(), ball.id, next, fast)?;
                                game.stats.reward_position_updates += 1;
                            }
                        }
                    }
                }
                if hits > 0 {
                    pieces.state.remaining_pieces -= hits;
                    if !instant {
                        game.stats.reward_piece_hits += hits as u64;
                    }
                    Self::award(def, owner, hits, false, p, game)?;
                }
            }
            Phase::Settled => {}
        }
        Ok(())
    }

    fn award(
        def: &PointCrystal,
        owner: u32,
        count: i32,
        first: bool,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        send(
            game,
            p,
            owner,
            def.sound_group,
            if first {
                b"Extrapoint_Hit"
            } else {
                b"Extrapoint_Pieces"
            },
        )?;
        let Some(id) = p.read_with(def.energy, Value::object_id)? else {
            return Ok(());
        };
        let mut scene = game.scene.borrow_mut();
        let energy = scene
            .tables
            .get_mut(&id)
            .ok_or_else(|| Error("missing energy table".into()))?;
        let Some(before) = energy.cell_value(0, 0, game.parameters)? else {
            return Ok(());
        };
        let old = before.as_int()?;
        let each = def.points[usize::from(!first)];
        let total = old.wrapping_add(each.wrapping_mul(count));
        let value = Value::integer(total);
        if energy.set_cell(0, 0, &value, game.parameters)? {
            game.progress.on_table_write(id, 0, 0, &value);
            game.stats.energy_point_awards += 1;
            if scene
                .environment
                .get("debug_enabled")
                .map(Value::boolean)
                .transpose()?
                .unwrap_or(false)
            {
                let mut text = scene.object(owner)?.name.clone();
                text.extend_from_slice(format!(" add {each} * {count} to {old}").as_bytes());
                scene
                    .diagnostics
                    .push((game.key.into(), def.controller, text));
            }
            drop(scene);
            send(game, p, owner, def.gameplay_group, b"Extrapoint")?;
        }
        Ok(())
    }

    fn mark_collected(
        &mut self,
        def: &PointCrystal,
        owner: u32,
        start: i32,
        sector: i32,
        p: &ParameterView<'_>,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let id = object(p, def.objects)?;
        let mut scene = game.scene.borrow_mut();
        let table = scene
            .tables
            .get_mut(&id)
            .ok_or_else(|| Error("missing level objects".into()))?;
        let row = table.find_row(
            3,
            1,
            &Value::object(ENTITY_3D, Some(owner)),
            start,
            game.parameters,
        )?;
        if let Some(row) = row {
            let row = row as i32;
            if table
                .cell_value(row, 0, game.parameters)?
                .map(|value| value.as_int())
                .transpose()?
                == Some(sector)
            {
                table.set_cell(row, 4, &Value::truth(false), game.parameters)?;
            } else {
                self.mark_row = Some((row + 1, sector));
            }
        }
        Ok(())
    }
}
