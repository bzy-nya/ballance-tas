//! Sector-controlled rigid scenery. Bodies and their joints are installed in
//! authored order. A proximity sensor can wake the moving part once per activation.
use super::{
    bridge::Breakaway,
    proximity::{DistanceRule, Sensor, Trigger},
    swing::{Cycle, Swing, SwingState},
};
use crate::{
    Error, Result,
    host::{Host, Lifecycle, Movement, RuntimeContext},
    runtime::ActionHost,
};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    rigid_body::{CollisionShape, Joint, RigidBody},
    scene::parameters::ParameterView,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub entity: u32,
    pub body: RigidBody,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    pub handle: u32,
    pub entity: u32,
    pub joint: Joint,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DepthRegistration {
    pub group_name: u32,
    pub pieces: u32,
    pub use_member: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WakeArea {
    pub ball: u32,
    pub center: u32,
    pub entity: u32,
    pub handle: u32,
    pub distance: DistanceRule,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth_test: Option<DepthRegistration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakaway: Option<Breakaway>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MovingFixture {
    pub controller: u32,
    pub owner: u32,
    pub level: u32,
    pub sector_active: u32,
    pub parts: Vec<Part>,
    pub mounts: Vec<Mount>,
    pub wake: Option<WakeArea>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swing: Option<Swing>,
    pub restore_children: bool,
}

impl MovingFixture {
    pub(crate) fn validate(&self, scene: &SceneResource) -> Result<()> {
        let parameter = |id| scene.parameters.entries.contains_key(&id);
        let object = |id: u32| (id as usize) < scene.objects.len();
        if !scene
            .owners
            .get(&self.owner)
            .is_some_and(|o| o.scripts.contains(&self.controller))
            || !parameter(self.level)
            || !parameter(self.sector_active)
            || self.parts.is_empty()
            || !self.parts.iter().all(|part| {
                parameter(part.entity)
                    && match &part.body.shape {
                        CollisionShape::CurrentMesh | CollisionShape::CurrentConcaveMesh => true,
                        CollisionShape::Sphere { radius } => radius.is_finite() && *radius > 0.,
                        CollisionShape::Mesh {
                            convex, concave, ..
                        } => convex.iter().chain(concave).all(|&id| parameter(id)),
                    }
            })
            || !self.mounts.iter().all(|m| {
                object(m.handle)
                    && parameter(m.entity)
                    && m.joint.channels().into_iter().all(parameter)
            })
            || self
                .swing
                .as_ref()
                .is_some_and(|s| self.wake.is_some() || !s.valid(scene))
            || !self.wake.is_none_or(|w| {
                object(w.handle)
                    && [w.ball, w.center, w.entity].into_iter().all(parameter)
                    && w.breakaway
                        .is_none_or(|b| w.depth_test.is_none() && b.valid(self, scene))
                    && w.depth_test
                        .is_none_or(|d| parameter(d.group_name) && parameter(d.pieces))
            })
        {
            return Err(Error("invalid moving fixture resources".into()));
        }
        Ok(())
    }

    pub(crate) fn handles(&self) -> impl Iterator<Item = u32> + '_ {
        self.mounts
            .iter()
            .map(|m| m.handle)
            .chain(self.swing.iter().flat_map(|s| s.strokes.map(|f| f.handle)))
    }

    pub(crate) fn release_selected(
        &self,
        event: Lifecycle,
        selected: impl IntoIterator<Item = u32>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if !matches!(
            event,
            Lifecycle::Load | Lifecycle::Attach | Lifecycle::Reset | Lifecycle::Delete
        ) {
            return Ok(());
        }
        let r = RuntimeContext {
            resource: game.key,
            scene: game.scene,
            parameters: game.parameters,
        };
        for handle in selected {
            if let Some(m) = self.mounts.iter().find(|m| m.handle == handle) {
                game.host.mechanism_joint(m.handle, m.entity, None, &r)?;
            } else if let Some(swing) = &self.swing {
                if swing.strokes.iter().any(|s| s.handle == handle) {
                    swing.release(handle, game)?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Idle,
    Watching,
    OnBridge,
    BridgeSound(u32),
    FindDepthGroup,
    RegisterDepth {
        group: Option<u32>,
        index: usize,
    },
    Restore,
    StartSwing,
    Swinging,
}

#[derive(Clone)]
pub(crate) struct FixtureState {
    pub active: bool,
    start: bool,
    phase: Phase,
    sensor: Sensor,
    motor: SwingState,
    bridge_sensor: Sensor,
}
impl Default for FixtureState {
    fn default() -> Self {
        Self {
            active: false,
            start: true,
            phase: Phase::Idle,
            sensor: Sensor::default(),
            motor: SwingState::default(),
            bridge_sensor: Sensor::default(),
        }
    }
}

impl FixtureState {
    pub fn activate(
        &mut self,
        enabled: bool,
        reset: bool,
        def: &MovingFixture,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.active = enabled;
        if reset {
            self.start = true;
            self.phase = Phase::Idle;
            def.release_selected(Lifecycle::Reset, def.handles(), game)?;
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn sleep_frames(&self) -> u32 {
        if !self.active || self.start {
            return 0;
        }
        match self.phase {
            Phase::Watching => self.sensor.sleep_frames(),
            Phase::OnBridge => self.bridge_sensor.sleep_frames(),
            _ => 0,
        }
    }

    #[inline]
    pub(crate) fn fast_forward_sleep(&mut self, skipped: u32) {
        match self.phase {
            Phase::Watching => self.sensor.fast_forward(skipped),
            Phase::OnBridge => self.bridge_sensor.fast_forward(skipped),
            _ => {}
        }
    }

    pub fn advance(
        &mut self,
        def: &MovingFixture,
        delta_ms: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let r = RuntimeContext {
            resource: game.key,
            scene: game.scene,
            parameters: game.parameters,
        };
        let start = std::mem::take(&mut self.start);
        if start {
            let table = p
                .read_with(def.level, Value::object_id)?
                .ok_or_else(|| Error("missing fixture level table".into()))?;
            let flag = game
                .scene
                .borrow()
                .tables
                .get(&table)
                .ok_or_else(|| Error("missing fixture level table".into()))?
                .cell_value(0, 4, game.parameters)?;
            let Some(flag) = flag else {
                self.active = false;
                return Ok(false);
            };
            let enabled = flag.boolean()?;
            let kind = p.read_with(def.sector_active, |v| Ok(v.guid))?;
            p.write(def.sector_active, Value::word(kind, u32::from(enabled)))?;
            if !enabled {
                if let Some(swing) = def
                    .swing
                    .as_ref()
                    .filter(|s| matches!(s.cycle, Cycle::Pendulum { .. }))
                {
                    for stroke in &swing.strokes {
                        swing.release(stroke.handle, game)?;
                    }
                    def.release_selected(
                        Lifecycle::Reset,
                        def.mounts.iter().map(|m| m.handle),
                        game,
                    )?;
                } else {
                    def.release_selected(Lifecycle::Reset, def.handles(), game)?;
                }
            }
            for part in &def.parts {
                let target = p
                    .read_with(part.entity, Value::object_id)?
                    .ok_or_else(|| Error("null fixture body".into()))?;
                game.host
                    .mechanism_body(target, enabled.then_some(&part.body), &r)?;
            }
            self.phase = if enabled {
                for m in &def.mounts {
                    game.host
                        .mechanism_joint(m.handle, m.entity, Some(m.joint), &r)?;
                }
                if def.wake.is_some() {
                    Phase::Watching
                } else if let Some(swing) = &def.swing {
                    match swing.cycle {
                        Cycle::Pendulum { .. } => {
                            self.motor.advance(swing, true, delta_ms, game)?;
                            Phase::Swinging
                        }
                        Cycle::Platform { .. } => Phase::StartSwing,
                    }
                } else {
                    Phase::Idle
                }
            } else {
                Phase::Restore
            };
        }
        let mut just_woke = false;
        match self.phase {
            Phase::StartSwing if !start => {
                self.motor.advance(
                    def.swing.as_ref().expect("bound swing"),
                    true,
                    delta_ms,
                    game,
                )?;
                self.phase = Phase::Swinging;
            }
            Phase::Swinging if !start => {
                self.motor.advance(
                    def.swing.as_ref().expect("bound swing"),
                    false,
                    delta_ms,
                    game,
                )?;
            }
            Phase::Restore if !start => {
                if def
                    .swing
                    .as_ref()
                    .is_some_and(|s| matches!(s.cycle, Cycle::Platform { .. }))
                {
                    game.request(r.global(def.controller)?, false, false, false)?;
                }
                let id = r.global(def.owner)?;
                let mut scene = game.scene.borrow_mut();
                let children = if def.restore_children {
                    scene.descendants(id)?
                } else {
                    Vec::new()
                };
                scene.restore_initial(id)?;
                for child in children {
                    scene.restore_initial(child)?;
                }
                self.phase = Phase::Idle;
            }
            Phase::Watching => {
                let area = def.wake.as_ref().expect("watching requires a wake area");
                let event = self.sensor.tick_objects(
                    start,
                    area.distance,
                    [area.ball, area.center],
                    p,
                    &r,
                )?;
                if matches!(event, Some(Trigger::Enter)) {
                    game.host.movement(
                        Movement::Wake {
                            handle: r.global(area.handle)?,
                            ball: r.global(area.entity)?,
                        },
                        game.scene,
                        game.parameters,
                    )?;
                    just_woke = true;
                    self.phase = if area.breakaway.is_some() {
                        Phase::OnBridge
                    } else if area.depth_test.is_some() {
                        Phase::FindDepthGroup
                    } else {
                        Phase::Idle
                    };
                }
            }
            Phase::BridgeSound(id) => {
                if !game
                    .scene
                    .borrow_mut()
                    .wave_transport(id)
                    .is_some_and(|(_, t, _)| t.playing)
                {
                    self.phase = Phase::Idle;
                }
            }
            Phase::FindDepthGroup => {
                let registration = def
                    .wake
                    .and_then(|w| w.depth_test)
                    .expect("bound depth registration");
                let group = p.read_with(registration.group_name, |v| {
                    Ok(game.scene.borrow().find_global(v.string()?, 23))
                })?;
                self.phase = Phase::RegisterDepth { group, index: 0 };
            }
            Phase::RegisterDepth { group, index } => {
                let registration = def
                    .wake
                    .and_then(|w| w.depth_test)
                    .expect("bound depth registration");
                let members = p.read_with(registration.pieces, Value::object_id)?;
                let mut scene = game.scene.borrow_mut();
                let member = members
                    .map(|id| scene.object(id))
                    .transpose()?
                    .and_then(|o| o.group.get(index))
                    .copied();
                if let Some(member) = member {
                    let destination =
                        group.ok_or_else(|| Error("missing falling-object group".into()))?;
                    let target = if registration.use_member {
                        member
                    } else {
                        scene.resolve(game.key, def.owner)?
                    };
                    scene.insert_group_member(destination, target)?;
                    self.phase = Phase::RegisterDepth {
                        group,
                        index: index + 1,
                    };
                } else {
                    self.phase = Phase::Idle;
                }
            }
            _ => {}
        }
        if matches!(self.phase, Phase::OnBridge) {
            let bridge = def
                .wake
                .and_then(|w| w.breakaway)
                .expect("bound breakaway bridge");
            if bridge.crossed(&mut self.bridge_sensor, just_woke, p, &r)? {
                let m = def.mounts.last().expect("bridge end hinge");
                game.host.mechanism_joint(m.handle, m.entity, None, &r)?;
                self.phase = bridge.play(p, &r)?.map_or(Phase::Idle, Phase::BridgeSound);
            }
        }
        self.active = !matches!(self.phase, Phase::Idle);
        Ok(self.active)
    }
}
