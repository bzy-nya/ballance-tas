//! Physics_RT manager. Converts scene operations into physics calls and publishes the results.
use ballance_host::binding::Effect;
mod callback;
mod collision;
mod constraints;
mod physicalize;
#[cfg(all(test, feature = "virtools"))]
mod tests;
#[cfg(feature = "physics-profile")]
use crate::physics::world::profiling;
use crate::physics::{
    DeltaTime, ForceController,
    world::{ConstraintId, PhysicsWorld, Shape, WorldConfig},
};
use crate::resources::native::surfaces::SurfaceCache;
use crate::{Error, Result, error::physics_error};
use ballance_host::{
    FrameInput,
    action::{BlockContext, BlockResult},
    assets::parameter::{FLOAT, Value},
    host::{Host, Lifecycle, Movement, MovementTarget, RejectHost, RuntimeContext, Services},
    scene::{SceneContext, parameters::ParameterGraph, point, vector},
};
use ballance_physics::compatibility::*;
use callback::CallbackBinding;
use std::cell::RefCell;
use std::collections::BTreeMap;
#[derive(Debug, Clone, Copy)]
enum CallbackKind {
    Force,
    WakeUp,
    Ball,
    Hinge,
    Slider,
    Spring,
    DeleteSurfaces,
    Collision,
    ContinuousContact,
}
#[derive(Debug, Clone)]
struct Callback {
    kind: CallbackKind,
    block: CallbackBinding,
}
#[derive(Debug, Clone)]
enum Pending {
    Script(Callback),
    Movement(Movement),
    Impact {
        handle: u32,
        body: u32,
        filter: ballance_host::rigid_body::ImpactFilter,
    },
}

impl Pending {
    fn id(&self) -> u32 {
        match self {
            Self::Script(callback) => callback.block.id,
            Self::Movement(command) => command.handle(),
            Self::Impact { handle, .. } => *handle,
        }
    }
}
#[derive(Debug, Clone, Copy)]
enum Handle {
    Force(u32),
    Constraint(ConstraintId),
    Collision,
    Contact,
}
#[derive(Clone, Default)]
struct PhysicsProfiler {
    lookups: i32,
    physicalizations: i32,
    dephysicalizations: i32,
    longest_lookup_ms: f32,
    last_lookup_ms: f32,
}
pub(crate) struct LevelHost {
    pub world: PhysicsWorld,
    pub(crate) sphere_addresses: ballance_host::scene::CowMap<Vec<u8>, u32>,
    pending: Vec<Pending>,
    handles: ballance_host::scene::CowMap<u32, Handle>,
    surfaces: std::sync::Arc<BTreeMap<Vec<u8>, Shape>>,
    pub(crate) surface_cache: Option<std::sync::Arc<SurfaceCache>>,
    listeners: ballance_host::scene::CowMap<u32, collision::Listener>,
    continuous: ballance_host::scene::CowMap<u32, collision::Continuous>,
    contact_attrs: (u64, collision::ContactAttrMap),
    commands: Vec<ballance_host::host::Command>,
    profiler: PhysicsProfiler,
}
pub(crate) struct LevelHostSnapshot {
    world: crate::physics::world::PhysicsCheckpoint,
    sphere_addresses: ballance_host::scene::CowMap<Vec<u8>, u32>,
    pending: Vec<Pending>,
    handles: ballance_host::scene::CowMap<u32, Handle>,
    surfaces: std::sync::Arc<BTreeMap<Vec<u8>, Shape>>,
    surface_cache: Option<std::sync::Arc<SurfaceCache>>,
    listeners: ballance_host::scene::CowMap<u32, collision::Listener>,
    continuous: ballance_host::scene::CowMap<u32, collision::Continuous>,
    commands: Vec<ballance_host::host::Command>,
    profiler: PhysicsProfiler,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<LevelHostSnapshot>();
};

impl LevelHostSnapshot {
    pub(crate) fn into_host(self) -> LevelHost {
        LevelHost {
            world: self.world.into_world(),
            sphere_addresses: self.sphere_addresses,
            pending: self.pending,
            handles: self.handles,
            surfaces: self.surfaces,
            surface_cache: self.surface_cache,
            listeners: self.listeners,
            continuous: self.continuous,
            contact_attrs: (u64::MAX, collision::ContactAttrMap::default()),
            commands: self.commands,
            profiler: self.profiler,
        }
    }

    pub(crate) fn to_host(&self) -> Result<LevelHost> {
        Ok(LevelHost {
            world: self.world.clone_world().map_err(physics_error)?,
            sphere_addresses: self.sphere_addresses.clone(),
            pending: self.pending.clone(),
            handles: self.handles.clone(),
            surfaces: self.surfaces.clone(),
            surface_cache: self.surface_cache.clone(),
            listeners: self.listeners.clone(),
            continuous: self.continuous.clone(),
            contact_attrs: (u64::MAX, collision::ContactAttrMap::default()),
            commands: self.commands.clone(),
            profiler: self.profiler.clone(),
        })
    }

    pub(crate) fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            world: self.world.try_clone().map_err(physics_error)?,
            sphere_addresses: self.sphere_addresses.clone(),
            pending: self.pending.clone(),
            handles: self.handles.clone(),
            surfaces: self.surfaces.clone(),
            surface_cache: self.surface_cache.clone(),
            listeners: self.listeners.clone(),
            continuous: self.continuous.clone(),
            commands: self.commands.clone(),
            profiler: self.profiler.clone(),
        })
    }
}

impl LevelHost {
    pub(crate) fn snapshot(&self) -> Result<LevelHostSnapshot> {
        Ok(LevelHostSnapshot {
            world: self.world.checkpoint().map_err(physics_error)?,
            sphere_addresses: self.sphere_addresses.clone(),
            pending: self.pending.clone(),
            handles: self.handles.clone(),
            surfaces: self.surfaces.clone(),
            surface_cache: self.surface_cache.clone(),
            listeners: self.listeners.clone(),
            continuous: self.continuous.clone(),
            commands: self.commands.clone(),
            profiler: self.profiler.clone(),
        })
    }

    pub(crate) fn restore_snapshot(&mut self, snapshot: &LevelHostSnapshot) -> Result<()> {
        self.world
            .restore_checkpoint(&snapshot.world)
            .map_err(physics_error)?;
        self.sphere_addresses
            .restore_from(&snapshot.sphere_addresses);
        if !self.pending.is_empty() || !snapshot.pending.is_empty() {
            self.pending.clone_from(&snapshot.pending);
        }
        self.handles.restore_from(&snapshot.handles);
        if !std::sync::Arc::ptr_eq(&self.surfaces, &snapshot.surfaces) {
            self.surfaces = snapshot.surfaces.clone();
        }
        match (&self.surface_cache, &snapshot.surface_cache) {
            (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a, b) => {}
            (None, None) => {}
            _ => self.surface_cache = snapshot.surface_cache.clone(),
        }
        self.listeners.restore_from(&snapshot.listeners);
        self.continuous.restore_from(&snapshot.continuous);
        self.contact_attrs.0 = u64::MAX;
        if !self.contact_attrs.1.is_empty() {
            self.contact_attrs.1.clear();
        }
        if !self.commands.is_empty() || !snapshot.commands.is_empty() {
            self.commands.clone_from(&snapshot.commands);
        }
        self.profiler.clone_from(&snapshot.profiler);
        Ok(())
    }

    #[cfg(all(test, feature = "virtools"))]
    pub fn new(config: WorldConfig) -> Result<Self> {
        Ok(Self {
            world: PhysicsWorld::new(config).map_err(physics_error)?,
            sphere_addresses: ballance_host::scene::CowMap::new(),
            pending: vec![],
            handles: ballance_host::scene::CowMap::new(),
            surfaces: std::sync::Arc::default(),
            surface_cache: None,
            listeners: ballance_host::scene::CowMap::new(),
            continuous: ballance_host::scene::CowMap::new(),
            contact_attrs: (u64::MAX, collision::ContactAttrMap::default()),
            commands: Vec::new(),
            profiler: PhysicsProfiler::default(),
        })
    }
    pub fn with_world(world: PhysicsWorld) -> Self {
        Self {
            world,
            sphere_addresses: ballance_host::scene::CowMap::new(),
            pending: vec![],
            handles: ballance_host::scene::CowMap::new(),
            surfaces: std::sync::Arc::default(),
            surface_cache: None,
            listeners: ballance_host::scene::CowMap::new(),
            continuous: ballance_host::scene::CowMap::new(),
            contact_attrs: (u64::MAX, collision::ContactAttrMap::default()),
            commands: vec![],
            profiler: PhysicsProfiler::default(),
        }
    }
    fn clear(&mut self, behavior: u32) -> Result<()> {
        self.pending.retain(|c| c.id() != behavior);
        if let Some(handle) = self.handles.remove(&behavior) {
            match handle {
                Handle::Force(body) => {
                    if self.world.body(body).is_ok() {
                        self.world
                            .remove_force(body, behavior)
                            .map_err(physics_error)?;
                    }
                }
                Handle::Constraint(id) => self.world.remove_constraint(id),
                Handle::Contact => {
                    self.continuous.remove(&behavior);
                }
                Handle::Collision => {
                    self.listeners.remove(&behavior);
                }
            }
        }
        Ok(())
    }
    fn has_handle(&mut self, id: u32) -> bool {
        let valid = match self.handles.get(&id) {
            Some(Handle::Force(body)) => self.world.has_force(*body, id),
            Some(Handle::Constraint(handle)) => self.world.has_constraint(*handle),
            Some(Handle::Collision) => self.listeners.contains_key(&id),
            Some(Handle::Contact) => self.continuous.contains_key(&id),
            None => false,
        };
        if !valid {
            self.handles.remove(&id);
        }
        valid
    }
    fn process(
        &mut self,
        callback: &Callback,
        scene: &SceneContext,
        p: &ParameterGraph,
    ) -> Result<bool> {
        let b = &callback.block;
        if scene.object(b.id).is_err() {
            return Ok(true);
        }
        if let CallbackKind::DeleteSurfaces = callback.kind {
            if self.world.bodies().next().is_some() {
                return Ok(false);
            }
            std::sync::Arc::make_mut(&mut self.surfaces).clear();
            return Ok(true);
        }
        let Some(target) = b.target(p)? else {
            return Ok(true);
        };
        match callback.kind {
            CallbackKind::WakeUp => {
                if self.world.body(target).is_err() {
                    return Ok(false);
                }
                self.world
                    .ensure_in_simulation(target)
                    .map_err(physics_error)?;
            }
            CallbackKind::ContinuousContact => {
                if self.world.body(target).is_err() {
                    return Ok(true);
                }
                if self
                    .continuous
                    .values()
                    .any(|listener| listener.target == target)
                {
                    return Ok(true);
                }
                let count = (b.local(p, 0)?.as_int()?.max(0) as usize).min(b.output_count / 2);
                self.continuous.insert(
                    b.id,
                    collision::Continuous {
                        target,
                        start: b.input(p, 0)?.float()?,
                        end: b.input(p, 1)?.float()?,
                        groups: (0..count).map(|_| Default::default()).collect(),
                        counts: vec![0; count],
                        sound_changes: None,
                        any_group_busy: false,
                    },
                );
                self.handles.insert(b.id, Handle::Contact);
            }
            CallbackKind::Collision => {
                if self.world.body(target).is_err() {
                    return Ok(false);
                }
                self.listeners.insert(
                    b.id,
                    collision::Listener {
                        receiver: collision::Receiver::Script(b.clone()),
                        target,
                        min: b.input(p, 0)?.float()?,
                        max: b.input(p, 1)?.float()?,
                        sleep: b.input(p, 2)?.float()?,
                        collision_id: b.input(p, 3)?.as_int()?,
                        time: 0.0,
                    },
                );
                self.handles.insert(b.id, Handle::Collision);
            }
            CallbackKind::Force => {
                let position = b.input(p, 0)?.vector()?;
                let reference = b.input(p, 1)?.object_id()?;
                let direction = b.input(p, 2)?.vector()?;
                let direction_ref = b.input(p, 3)?.object_id()?;
                let magnitude = b.input(p, 4)?.float()?;
                let Ok(body) = self.world.body(target) else {
                    return Ok(false);
                };
                let direction = direction_ref
                    .map_or(Ok(direction), |id| Ok(vector(scene.matrix(id)?, direction)))?;
                let position = if reference == Some(target) {
                    position.map(f64::from)
                } else {
                    let world = reference
                        .map_or(Ok(position), |id| Ok(point(scene.matrix(id)?, position)))?;
                    body.point_to_core(world.map(f64::from))
                };
                let force = ForceController::from_direction(b.id, position, direction, magnitude)
                    .map_err(physics_error)?;
                self.world.force(target, force).map_err(physics_error)?;
                self.handles.insert(b.id, Handle::Force(target));
            }
            CallbackKind::Ball
            | CallbackKind::Hinge
            | CallbackKind::Slider
            | CallbackKind::Spring => {
                return self.create_constraint(callback, target, scene, p);
            }
            CallbackKind::DeleteSurfaces => unreachable!(),
        }
        Ok(true)
    }
    fn process_or_queue(
        &mut self,
        callback: Callback,
        scene: &SceneContext,
        p: &ParameterGraph,
    ) -> Result<()> {
        if !self.process(&callback, scene, p)? {
            self.pending.push(Pending::Script(callback));
        }
        Ok(())
    }
    fn arm_impacts(
        &mut self,
        handle: u32,
        body: u32,
        filter: ballance_host::rigid_body::ImpactFilter,
    ) -> bool {
        if self.world.body(body).is_err() {
            return false;
        }
        self.listeners.insert(
            handle,
            collision::Listener {
                receiver: collision::Receiver::Sound {
                    filter_material: filter.material.is_some(),
                    hit: None,
                },
                target: body,
                min: filter.min_speed,
                max: filter.max_speed,
                sleep: filter.cooldown_seconds,
                collision_id: filter.material.unwrap_or(-1),
                time: 0.,
            },
        );
        self.handles.insert(handle, Handle::Collision);
        true
    }
    fn process_movement(
        &mut self,
        command: Movement,
        scene: &SceneContext,
        parameters: &ParameterGraph,
    ) -> Result<bool> {
        let handle = command.handle();
        if scene.object(handle).is_err() {
            return Ok(true);
        }
        let ball = match command {
            Movement::Wake { target, .. } | Movement::Push { target, .. } => match target {
                MovementTarget::Player => parameters.level().active_ball,
                MovementTarget::Binding(id) => parameters.read(id)?.object_id()?,
            },
            Movement::Release { .. } => {
                // SetPhysicsForce can release an installed controller. Until
                // the body exists there is no controller, and a pending
                // activation still runs in the physics callback queue.
                if self.handles.contains_key(&handle) {
                    self.clear(handle)?;
                }
                return Ok(true);
            }
        }
        .ok_or_else(|| Error("null movement target".into()))?;
        if self.world.body(ball).is_err() {
            return Ok(false);
        }
        if let Movement::Push {
            camera,
            direction,
            strength,
            ..
        } = command
        {
            let heading = match parameters.read(camera)?.object_id()? {
                Some(id) => vector(scene.matrix(id)?, direction),
                None => direction,
            };
            let magnitude = parameters.read(strength)?.float()?;
            let force = ForceController::from_direction(handle, [0.; 3], heading, magnitude)
                .map_err(physics_error)?;
            self.world
                .attach_force(ball, force)
                .map_err(physics_error)?;
            self.handles.insert(handle, Handle::Force(ball));
        } else {
            self.world
                .ensure_in_simulation(ball)
                .map_err(physics_error)?;
        }
        Ok(true)
    }

    fn impulse(&mut self, c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<BlockResult> {
        let id = r
            .target(c)?
            .ok_or_else(|| Error("null impulse target".into()))?;
        let two_points = c.local_value(0)?.as_word()? != 0;
        let constant = c.local_value(1)?.as_word()? != 0;
        let position = c.input_value(0)?.vector()?;
        let reference = c.input_value(1)?.object_id()?;
        let direction = c.input_value(2)?.vector()?;
        let direction_ref = c.input_value(3)?.object_id()?;
        let mut magnitude = c.input_value(4)?.float()?;
        if constant {
            magnitude *= self.world.progress().last_physics_delta_seconds;
        }
        if self.world.body(id).is_err() || self.world.body(id).map_err(physics_error)?.fixed {
            return Ok(BlockResult::Done);
        }
        let scene = r.scene.borrow();
        let position =
            reference.map_or(Ok(position), |id| Ok(point(scene.matrix(id)?, position)))?;
        let direction = if two_points {
            let end = direction_ref
                .map_or(Ok(direction), |id| Ok(point(scene.matrix(id)?, direction)))?;
            std::array::from_fn(|i| end[i] - position[i])
        } else {
            direction_ref.map_or(Ok(direction), |id| Ok(vector(scene.matrix(id)?, direction)))?
        };
        ballance_host::host::Services::impulse_at(self, id, position, direction, magnitude)?;
        c.consume_input(0)?;
        c.activate_output(0)?;
        Ok(BlockResult::Done)
    }
    pub(crate) fn activate_body(
        &mut self,
        scene: &SceneContext,
        definition: crate::physics::world::BodyDefinition,
    ) -> Result<()> {
        let id = definition.id;
        let scale = physicalize::scene_scale(&scene.matrix(id)?);
        if scale.iter().any(|s| !s.is_finite() || *s <= 1e-15) {
            return Err(Error("singular physicalized transform".into()));
        }
        self.world.insert(definition).map_err(physics_error)?;
        Ok(())
    }
    pub(crate) fn remove_body(&mut self, id: u32) -> Result<()> {
        if self.remove_body_entries(id)? {
            self.prune_stale_handles();
        }
        Ok(())
    }

    fn remove_body_entries(&mut self, id: u32) -> Result<bool> {
        let mut changed = false;
        if self.world.body(id).is_ok() {
            self.world.remove(id).map_err(physics_error)?;
            changed = true;
        }
        if self.listeners.values().any(|listener| listener.target == id) {
            self.listeners.retain(|_, listener| listener.target != id);
            changed = true;
        }
        if self
            .continuous
            .values()
            .any(|listener| listener.target == id)
        {
            self.continuous.retain(|_, listener| listener.target != id);
            changed = true;
        }
        self.contact_attrs.1.remove(&id);
        Ok(changed)
    }

    fn prune_stale_handles(&mut self) {
        // Constraints referring to the deleted body were removed by the world.
        let stale: Vec<_> = self
            .handles
            .iter()
            .filter_map(|(&id, handle)| {
                let valid = match handle {
                    Handle::Force(body) => self.world.has_force(*body, id),
                    Handle::Constraint(handle) => self.world.has_constraint(*handle),
                    Handle::Collision => self.listeners.contains_key(&id),
                    Handle::Contact => self.continuous.contains_key(&id),
                };
                (!valid).then_some(id)
            })
            .collect();
        for id in stale {
            self.handles.remove(&id);
        }
    }
}
impl ballance_host::host::Services for LevelHost {
    fn listen_impacts(
        &mut self,
        handle: u32,
        body: Option<(u32, ballance_host::rigid_body::ImpactFilter)>,
    ) -> Result<()> {
        let Some((body, filter)) = body else {
            return self.clear(handle);
        };
        self.pending.retain(|c| c.id() != handle);
        if !self.has_handle(handle) && !self.arm_impacts(handle, body, filter) {
            self.pending.push(Pending::Impact {
                handle,
                body,
                filter,
            });
        }
        Ok(())
    }
    fn listen_roll_contacts(
        &mut self,
        handle: u32,
        target: Option<u32>,
        delays: [f32; 2],
    ) -> Result<()> {
        let Some(target) = target else {
            return self.clear(handle);
        };
        if self.world.body(target).is_ok()
            && !self.has_handle(handle)
            && !self.continuous.values().any(|c| c.target == target)
        {
            self.continuous.insert(
                handle,
                collision::Continuous {
                    target,
                    start: delays[0],
                    end: delays[1],
                    groups: vec![Default::default(); 3],
                    counts: vec![0; 3],
                    sound_changes: Some(Vec::new()),
                    any_group_busy: false,
                },
            );
            self.handles.insert(handle, Handle::Contact);
        }
        Ok(())
    }
    fn take_roll_contacts(&mut self, handle: u32) -> Vec<(usize, bool)> {
        self.continuous
            .get_mut(&handle)
            .and_then(|c| c.sound_changes.as_mut())
            .map(std::mem::take)
            .unwrap_or_default()
    }
    fn take_impact(&mut self, handle: u32) -> Option<(usize, f32)> {
        match &mut self.listeners.get_mut(&handle)?.receiver {
            collision::Receiver::Sound { hit, .. } => hit.take(),
            collision::Receiver::Script(_) => None,
        }
    }
    fn impulse_at(
        &mut self,
        id: u32,
        position: [f32; 3],
        direction: [f32; 3],
        magnitude: f32,
    ) -> Result<()> {
        let impulse = ForceController::from_direction(0, [0.0; 3], direction, magnitude)
            .map_err(physics_error)?
            .impulse_ws
            .map(f64::from);
        self.world
            .impulse(id, position.map(f64::from), impulse)
            .map_err(physics_error)
    }
    fn set_physics_globals(&mut self, gravity: [f32; 3], time_factor: f32) -> Result<()> {
        self.world
            .set_globals(gravity, time_factor)
            .map_err(physics_error)
    }
    fn mechanism_body(
        &mut self,
        id: u32,
        body: Option<&ballance_host::rigid_body::RigidBody>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        if self.prepare_body(id, body.is_some())?
            && let Some(body) = body
        {
            self.install_body(id, body, &r.scene.borrow(), |slot| {
                r.parameters.read(r.global(slot)?)?.object_id()
            })?;
        }
        Ok(())
    }

    fn mechanism_force(
        &mut self,
        force: ballance_host::rigid_body::AppliedForce,
        enabled: bool,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        let id = r.global(force.handle)?;
        if !enabled {
            return self.clear(id);
        }
        self.pending.retain(|pending| pending.id() != id);
        if self.has_handle(id) {
            return Ok(());
        }
        let block = CallbackBinding {
            id,
            target: Some(r.global(force.target)?),
            owner: 0,
            inputs: [
                force.position,
                force.position_frame,
                force.direction,
                force.direction_frame,
                force.magnitude,
            ]
            .into_iter()
            .map(|slot| r.global(slot))
            .collect::<Result<_>>()?,
            outputs: Vec::new(),
            output_count: 0,
            locals: Vec::new(),
        };
        self.process_or_queue(
            Callback {
                kind: CallbackKind::Force,
                block,
            },
            &r.scene.borrow(),
            r.parameters,
        )
    }
    fn mechanism_joint(
        &mut self,
        handle: u32,
        target: u32,
        joint: Option<ballance_host::rigid_body::Joint>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        use ballance_host::rigid_body::Joint;
        let id = r.global(handle)?;
        let Some(joint) = joint else {
            return self.clear(id);
        };
        self.pending.retain(|p| p.id() != id);
        let kind = match joint {
            Joint::Ball { .. } => CallbackKind::Ball,
            Joint::Hinge { .. } => {
                self.clear(id)?;
                CallbackKind::Hinge
            }
            Joint::Slider { .. } => CallbackKind::Slider,
            Joint::Spring { .. } => CallbackKind::Spring,
        };
        if self.has_handle(id) {
            return Ok(());
        }
        let block = CallbackBinding {
            id,
            target: Some(r.global(target)?),
            owner: 0,
            inputs: joint
                .channels()
                .into_iter()
                .map(|slot| r.global(slot))
                .collect::<Result<_>>()?,
            outputs: Vec::new(),
            output_count: 0,
            locals: Vec::new(),
        };
        if block.target(r.parameters)?.is_none() {
            return Err(Error("null mechanism joint target".into()));
        }
        self.process_or_queue(Callback { kind, block }, &r.scene.borrow(), r.parameters)
    }
    fn movement(
        &mut self,
        command: Movement,
        scene: &RefCell<SceneContext>,
        parameters: &ParameterGraph,
    ) -> Result<()> {
        // A pending activation does not occupy the local handle. Each
        // additional press still gets its own callback until installation.
        if let Movement::Push { handle, .. } = command
            && self.has_handle(handle)
        {
            return Ok(());
        }
        if !self.process_movement(command, &scene.borrow(), parameters)? {
            self.pending.push(Pending::Movement(command));
        }
        Ok(())
    }

    #[inline]
    fn has_commands(&self) -> bool {
        !self.commands.is_empty()
    }

    fn commands(&mut self) -> Vec<ballance_host::host::Command> {
        std::mem::take(&mut self.commands)
    }
    fn postprocess(
        &mut self,
        input: &dyn FrameInput,
        scene: &RefCell<SceneContext>,
        p: &ParameterGraph,
    ) -> Result<()> {
        #[cfg(feature = "physics-profile")]
        let _span = profiling::span(profiling::Component::Manager);
        // PhysicsCallbackContainer processes pending type-2 callbacks backwards;
        // retaining failures at the front preserves that order on later ticks.
        if !self.pending.is_empty() {
            let mut pending = std::mem::take(&mut self.pending);
            while let Some(callback) = pending.pop() {
                let done = match &callback {
                    Pending::Impact {
                        handle,
                        body,
                        filter,
                    } => self.arm_impacts(*handle, *body, *filter),
                    Pending::Script(callback) => self.process(callback, &scene.borrow(), p)?,
                    Pending::Movement(command) => {
                        self.process_movement(*command, &scene.borrow(), p)?
                    }
                };
                if !done {
                    self.pending.insert(0, callback);
                }
            }
        }
        if !self.sphere_addresses.is_empty() {
            let scene = scene.borrow();
            self.world.bind_sphere_addresses(|id| -> Result<_> {
                Ok(self.sphere_addresses.get(&scene.object(id)?.name).copied())
            })?;
            self.sphere_addresses.clear();
        }
        let delta = DeltaTime::from_millis(input.delta_millis()).map_err(physics_error)?;
        self.world.advance(delta).map_err(physics_error)?;
        {
            #[cfg(feature = "physics-profile")]
            let _span = profiling::span(profiling::Component::ManagerNotifications);
            self.notify_collisions(scene, p)?;
            self.notify_continuous(scene, p)?;
        }
        #[cfg(feature = "physics-profile")]
        let _sync = profiling::span(profiling::Component::ManagerSceneSync);
        let mut scene = scene.borrow_mut();
        // A frozen Physics_RT object keeps the last entity matrix written by
        // the manager. Its core's PSI anchors are a separate state; publishing
        // those again on the sleep frame moves an already stationary entity.
        for body in self.world.awake_bodies() {
            // CKIpionManager::UpdateObjectWorldMatrix (CKIpionManager.cpp,
            // 0x10006ec0) copies the IVP transform directly to SetWorldMatrix.
            scene.set_matrix(body.id, body.matrix(), true)?;
        }
        Ok(())
    }
    fn destroyed(
        &mut self,
        objects: &[u32],
        _: &RefCell<SceneContext>,
        _: &ParameterGraph,
    ) -> Result<()> {
        let mut needs_prune = false;
        for &id in objects {
            self.clear(id)?;
            needs_prune |= self.remove_body_entries(id)?;
        }
        if needs_prune {
            self.prune_stale_handles();
        }
        Ok(())
    }
}
impl Host for LevelHost {
    fn execute(&mut self, c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<BlockResult> {
        let effect = c.effect();
        match effect {
            Some(Effect::GetProfilerValues) => {
                if c.input_active(1)? {
                    self.profiler = PhysicsProfiler::default();
                    c.consume_input(1)?;
                    c.activate_output(1)?;
                } else {
                    c.set_output(0, Value::integer(self.profiler.lookups))?;
                    c.set_output(1, Value::integer(self.profiler.physicalizations))?;
                    c.set_output(2, Value::integer(self.profiler.dephysicalizations))?;
                    c.set_output(
                        3,
                        Value::word(FLOAT, self.profiler.longest_lookup_ms.to_bits()),
                    )?;
                    c.set_output(
                        4,
                        Value::word(FLOAT, self.profiler.last_lookup_ms.to_bits()),
                    )?;
                    c.consume_input(0)?;
                    c.activate_output(0)?;
                }
            }
            Some(Effect::Physicalize) => return self.physicalize(c, r),
            Some(Effect::PhysicsImpulse) => return self.impulse(c, r),
            Some(Effect::PhysicsWakeUp) => {
                let block = CallbackBinding::bind(c, r)?;
                if block.target(r.parameters)?.is_none() {
                    return Err(Error("null wake target".into()));
                }
                self.process_or_queue(
                    Callback {
                        kind: CallbackKind::WakeUp,
                        block,
                    },
                    &r.scene.borrow(),
                    r.parameters,
                )?;
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Some(Effect::SetPhysicsGlobals) => {
                let gravity = c.input_value(0)?.vector()?;
                let factor = c.input_value(1)?.float()?;
                if c.input_active(0)? {
                    c.consume_input(0)?;
                    self.set_physics_globals(gravity, factor)?;
                }
                if c.input_active(1)? {
                    c.consume_input(1)?;
                    self.world
                        .reset(WorldConfig::default())
                        .map_err(physics_error)?;
                    self.pending.clear();
                    self.listeners.clear();
                    self.continuous.clear();
                    self.contact_attrs.0 = u64::MAX;
                    self.contact_attrs.1.clear();
                    self.commands.clear();
                    self.handles.clear();
                    std::sync::Arc::make_mut(&mut self.surfaces).clear();
                }
                c.activate_output(0)?;
            }
            Some(Effect::PhysicsCollDetection | Effect::PhysicsContinuousContact) => {
                let start = c.input_active(0)?;
                if !start && !c.input_active(1)? {
                    return Ok(BlockResult::ActivateNextFrame);
                }
                let detects_collision = matches!(effect, Some(Effect::PhysicsCollDetection));
                let block = CallbackBinding::bind(c, r)?;
                self.pending.retain(|p| p.id() != block.id);
                if start {
                    if !self.has_handle(block.id) {
                        self.process_or_queue(
                            Callback {
                                kind: if detects_collision {
                                    CallbackKind::Collision
                                } else {
                                    CallbackKind::ContinuousContact
                                },
                                block,
                            },
                            &r.scene.borrow(),
                            r.parameters,
                        )?;
                    }
                    c.consume_input(0)?;
                    return Ok(BlockResult::ActivateNextFrame);
                }
                self.clear(block.id)?;
                c.consume_input(1)?;
                return Ok(BlockResult::Done);
            }
            Some(Effect::DeleteCollisionSurfaces) => {
                let block = CallbackBinding::bind(c, r)?;
                self.clear(block.id)?;
                self.process_or_queue(
                    Callback {
                        kind: CallbackKind::DeleteSurfaces,
                        block,
                    },
                    &r.scene.borrow(),
                    r.parameters,
                )?;
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            _ => {
                let Some(kind) = callback_for(effect) else {
                    return RejectHost.execute(c, r);
                };
                let block = CallbackBinding::bind(c, r)?;
                if c.input_active(0)? || c.input_active(1)? {
                    self.pending.retain(|p| p.id() != block.id);
                }
                if c.input_active(0)? {
                    if matches!(kind, CallbackKind::Hinge) {
                        self.clear(block.id)?;
                    }
                    if !self.has_handle(block.id) {
                        if block.target(r.parameters)?.is_none() {
                            return Err(Error("null physics callback target".into()));
                        }
                        self.process_or_queue(
                            Callback { kind, block },
                            &r.scene.borrow(),
                            r.parameters,
                        )?;
                    }
                    c.consume_input(0)?;
                    c.activate_output(0)?;
                } else {
                    self.clear(block.id)?;
                    c.consume_input(1)?;
                    c.activate_output(1)?;
                }
            }
        }
        Ok(BlockResult::Done)
    }
    fn lifecycle(
        &mut self,
        event: Lifecycle,
        c: &mut BlockContext<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        if matches!(
            event,
            Lifecycle::Load | Lifecycle::Attach | Lifecycle::Reset | Lifecycle::Delete
        ) && callback_for(c.effect()).is_some()
        {
            self.clear(r.global(c.node)?)?;
        }
        Ok(())
    }
}
fn callback_for(effect: Option<Effect>) -> Option<CallbackKind> {
    Some(match effect? {
        Effect::SetPhysicsForce => CallbackKind::Force,
        Effect::SetPhysicsBallJoint => CallbackKind::Ball,
        Effect::SetPhysicsHinge => CallbackKind::Hinge,
        Effect::SetPhysicsSlider => CallbackKind::Slider,
        Effect::SetPhysicsSpring => CallbackKind::Spring,
        Effect::PhysicsCollDetection => CallbackKind::Collision,
        Effect::PhysicsContinuousContact => CallbackKind::ContinuousContact,
        _ => return None,
    })
}
