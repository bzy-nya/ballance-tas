//! Physics_RT manager. Converts scene operations into physics calls and publishes the results.
use ballance_runtime::effect::Effect;
use virtools_runtime::behavior::Dispatch;
mod collision;
mod constraints;
mod physicalize;
#[cfg(test)]
mod tests;
use super::live::LiveBlock;
#[cfg(feature = "physics-profile")]
use crate::physics::world::profiling;
use crate::physics::{
    DeltaTime, ForceController,
    world::{ConstraintId, PhysicsWorld, Shape, WorldConfig},
};
use crate::resources::native::surfaces::SurfaceCache;
use crate::{Error, Result, error::physics_error};
use ballance_physics::compatibility::*;
use std::collections::BTreeMap;
use virtools_runtime::{
    FrameInput,
    assets::parameter::{FLOAT, Guid, Value},
    behavior::{BlockContext, BlockResult},
    context::{SceneContext, point, vector},
    host::{Host, Lifecycle, RejectHost, RuntimeContext},
    parameters::ParameterContext,
    session::SharedScene,
};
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
    block: LiveBlock,
}
#[derive(Debug, Clone, Copy)]
enum Handle {
    Force(u32),
    Constraint(ConstraintId),
    Collision,
    Contact,
}
#[derive(Default)]
struct PhysicsProfiler {
    lookups: i32,
    physicalizations: i32,
    dephysicalizations: i32,
    longest_lookup_ms: f32,
    last_lookup_ms: f32,
}
pub(crate) struct LevelHost {
    pub world: PhysicsWorld,
    pub(crate) sphere_addresses: BTreeMap<Vec<u8>, u32>,
    pending: Vec<Callback>,
    handles: BTreeMap<u32, Handle>,
    surfaces: BTreeMap<Vec<u8>, Shape>,
    pub(crate) surface_cache: Option<std::sync::Arc<SurfaceCache>>,
    listeners: BTreeMap<u32, collision::Listener>,
    continuous: BTreeMap<u32, collision::Continuous>,
    commands: Vec<virtools_runtime::host::Command>,
    profiler: PhysicsProfiler,
}
impl LevelHost {
    #[cfg(test)]
    pub fn new(config: WorldConfig) -> Result<Self> {
        Ok(Self {
            world: PhysicsWorld::new(config).map_err(physics_error)?,
            sphere_addresses: BTreeMap::new(),
            pending: vec![],
            handles: BTreeMap::new(),
            surfaces: BTreeMap::new(),
            surface_cache: None,
            listeners: BTreeMap::new(),
            continuous: BTreeMap::new(),
            commands: Vec::new(),
            profiler: PhysicsProfiler::default(),
        })
    }
    pub fn with_world(world: PhysicsWorld) -> Self {
        Self {
            world,
            sphere_addresses: BTreeMap::new(),
            pending: vec![],
            handles: BTreeMap::new(),
            surfaces: BTreeMap::new(),
            surface_cache: None,
            listeners: BTreeMap::new(),
            continuous: BTreeMap::new(),
            commands: vec![],
            profiler: PhysicsProfiler::default(),
        }
    }
    fn clear(&mut self, behavior: u32) -> Result<()> {
        self.pending.retain(|c| c.block.id != behavior);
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
        p: &ParameterContext,
    ) -> Result<bool> {
        let b = &callback.block;
        if scene.object(b.id).is_err() {
            return Ok(true);
        }
        if let CallbackKind::DeleteSurfaces = callback.kind {
            if self.world.bodies().next().is_some() {
                return Ok(false);
            }
            self.surfaces.clear();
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
                self.world.ensure_in_simulation(target).map_err(physics_error)?;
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
                        block: b.clone(),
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
        p: &ParameterContext,
    ) -> Result<()> {
        if !self.process(&callback, scene, p)? {
            self.pending.push(callback);
        }
        Ok(())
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
        let impulse = ForceController::from_direction(0, [0.0; 3], direction, magnitude).map_err(physics_error)?
            .impulse_ws
            .map(f64::from);
        self.world.impulse(id, position.map(f64::from), impulse).map_err(physics_error)?;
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
        if self.world.body(id).is_ok() {
            self.world.remove(id).map_err(physics_error)?;
        }
        self.listeners.retain(|_, listener| listener.target != id);
        self.continuous.retain(|_, listener| listener.target != id);
        // Constraints referring to the deleted body were removed by the world.
        let ids: Vec<_> = self.handles.keys().copied().collect();
        for id in ids {
            self.has_handle(id);
        }
        Ok(())
    }
}
impl Host for LevelHost {
    fn execute(&mut self, c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<BlockResult> {
        match c.dispatch() {
            Dispatch::Native(Effect::GetProfilerValues)
            | Dispatch::Legacy([0x1c8e61d1, 0x32723c6f], 0x10000) => {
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
            Dispatch::Native(Effect::Physicalize)
            | Dispatch::Legacy([0x7522370e, 0x37ec15ec], 0x10000) => return self.physicalize(c, r),
            Dispatch::Native(Effect::PhysicsImpulse)
            | Dispatch::Legacy([0x0c7e39bb, 0x16db20d5], 0x10000) => return self.impulse(c, r),
            Dispatch::Native(Effect::PhysicsWakeUp)
            | Dispatch::Legacy([0x38b851b5, 0x72ca74ac], 0x10000) => {
                let block = LiveBlock::bind(c, r)?;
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
            Dispatch::Native(Effect::SetPhysicsGlobals)
            | Dispatch::Legacy([0x72af347c, 0x03da71e1], 0x10000) => {
                let gravity = c.input_value(0)?.vector()?;
                let factor = c.input_value(1)?.float()?;
                if c.input_active(0)? {
                    c.consume_input(0)?;
                    self.world.set_globals(gravity, factor).map_err(physics_error)?;
                }
                if c.input_active(1)? {
                    c.consume_input(1)?;
                    self.world.reset(WorldConfig::default()).map_err(physics_error)?;
                    self.pending.clear();
                    self.listeners.clear();
                    self.continuous.clear();
                    self.commands.clear();
                    self.handles.clear();
                    self.surfaces.clear();
                }
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::PhysicsCollDetection | Effect::PhysicsContinuousContact)
            | Dispatch::Legacy([0x7435488d, 0x201d1188] | [0x199e4cf1, 0x545a78fe], 0x10001) => {
                let start = c.input_active(0)?;
                if !start && !c.input_active(1)? {
                    return Ok(BlockResult::ActivateNextFrame);
                }
                let guid = c.behavior.prototype.unwrap();
                let block = LiveBlock::bind(c, r)?;
                self.pending.retain(|p| p.block.id != block.id);
                if start {
                    if !self.has_handle(block.id) {
                        self.process_or_queue(
                            Callback {
                                kind: if guid == [0x7435488d, 0x201d1188] {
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
            Dispatch::Native(Effect::DeleteCollisionSurfaces)
            | Dispatch::Legacy([0x53bf75aa, 0x770c7021], 0x10000) => {
                let block = LiveBlock::bind(c, r)?;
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
                let Some(kind) = (match c.dispatch() {
                    Dispatch::Native(Effect::SetPhysicsForce) => Some(CallbackKind::Force),
                    Dispatch::Native(Effect::SetPhysicsBallJoint) => Some(CallbackKind::Ball),
                    Dispatch::Native(Effect::SetPhysicsHinge) => Some(CallbackKind::Hinge),
                    Dispatch::Native(Effect::SetPhysicsSlider) => Some(CallbackKind::Slider),
                    Dispatch::Native(Effect::SetPhysicsSpring) => Some(CallbackKind::Spring),
                    Dispatch::Native(_) => None,
                    Dispatch::Legacy(guid, version) => callback_kind(guid, version),
                }) else {
                    return RejectHost.execute(c, r);
                };
                let block = LiveBlock::bind(c, r)?;
                if c.input_active(0)? || c.input_active(1)? {
                    self.pending.retain(|p| p.block.id != block.id);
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
    fn commands(&mut self) -> Vec<virtools_runtime::host::Command> {
        std::mem::take(&mut self.commands)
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
        ) && callback_kind(
            c.behavior.prototype.unwrap_or([0; 2]),
            c.behavior.version.unwrap_or(0),
        )
        .is_some()
        {
            self.clear(r.global(c.node)?)?;
        }
        Ok(())
    }
    fn postprocess(
        &mut self,
        input: &dyn FrameInput,
        scene: &SharedScene,
        p: &ParameterContext,
    ) -> Result<()> {
        #[cfg(feature = "physics-profile")]
        let _span = profiling::span(profiling::Component::Manager);
        // PhysicsCallbackContainer processes pending type-2 callbacks backwards;
        // retaining failures at the front preserves that order on later ticks.
        let mut pending = std::mem::take(&mut self.pending);
        while let Some(callback) = pending.pop() {
            if !self.process(&callback, &scene.borrow(), p)? {
                self.pending.insert(0, callback);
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
    fn destroyed(&mut self, objects: &[u32], _: &SharedScene, _: &ParameterContext) -> Result<()> {
        for &id in objects {
            self.clear(id)?;
            self.remove_body(id)?;
        }
        Ok(())
    }
}
fn callback_kind(g: Guid, v: u32) -> Option<CallbackKind> {
    match (g, v) {
        ([0x56e20c57, 0x0b926068], 0x10000) => Some(CallbackKind::Force),
        ([0x7435488d, 0x201d1188], 0x10001) => Some(CallbackKind::Collision),
        ([0x199e4cf1, 0x545a78fe], 0x10001) => Some(CallbackKind::ContinuousContact),
        ([0x5e624f0a, 0x35160450], 0x10001) => Some(CallbackKind::Ball),
        ([0x41cd3653, 0x0de60c1d], 0x10001) => Some(CallbackKind::Hinge),
        ([0x2973360e, 0x23d31aa7], 0x10001) => Some(CallbackKind::Slider),
        ([0x24a06a3a, 0x07100fce], 0x10001) => Some(CallbackKind::Spring),
        _ => None,
    }
}
