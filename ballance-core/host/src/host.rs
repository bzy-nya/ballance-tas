//! Capabilities supplied by an application around the generic runtime.
use crate::{
    Error, Result,
    action::{BlockContext, BlockResult, FlowPoint},
    scene::{SceneContext, parameters::ParameterGraph},
};
use std::cell::RefCell;

use serde::Serialize;

#[derive(Clone, Debug, Default, Serialize)]
pub struct GameplayRuntimeStats {
    pub key_polls: u64,
    pub key_wakes: u64,
    pub bound_key_polls: u64,
    /// Native signal count before and after explicit group/compatibility routing.
    pub signals_sent: u64,
    pub signal_deliveries: u64,
    pub class_broadcasts: u64,
    pub message_checks: u64,
    pub message_wakes: u64,
    pub music_fade_batches: u64,
    pub music_fade_tracks: u64,
    pub depth_scan_polls: u64,
    pub depth_scan_hits: u64,
    pub ball_scan_polls: u64,
    pub ball_scan_hits: u64,
    pub delay_polls: u64,
    pub energy_polls: u64,
    pub energy_frames: u64,
    pub energy_deductions: u64,
    pub energy_point_awards: u64,
    pub energy_life_grants: u64,
    pub energy_life_losses: u64,
    pub reward_frames: u64,
    pub reward_position_updates: u64,
    pub reward_direct_frames: u64,
    pub reward_piece_hits: u64,
    pub map_objects_loaded: u64,
    pub proximity_polls: u64,
    pub proximity_samples: u64,
    pub proximity_wakes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    Load,
    Attach,
    Reset,
    Activate,
    Deactivate,
    Delete,
}
/// Gameplay milestones emitted at the point that the native level changes state.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum LevelEvent {
    PreStartMenu,
    PostStartMenu,
    PreLoad,
    PostLoad,
    Start,
    Pause,
    Resume,
    Dead,
    Quit,
    PreReset,
    PostReset,
    PreExit,
    PostExit,
    PreNext,
    PostNext,
    PreEnd,
    EndMenu,
    HighScore,
    CounterActive,
    CounterInactive,
    CheckpointReached,
    CheckpointReady,
    GameOver,
    FinishReached,
}

#[derive(Clone)]
pub enum Command {
    Send(crate::scene::Message),
    CloseMainMenu { menu: u32 },
    ActivateOutput { behavior: u32, slot: usize },
}

/// Pending movement follows the current player across a material change.
/// Mechanism forces instead follow the target of that particular fixture.
#[derive(Clone, Copy, Debug)]
pub enum MovementTarget {
    Player,
    Binding(u32),
}

/// Navigation commands use live scene bindings so a pending force can be
/// applied after the ball has been physicalized, at the original physics phase.
#[derive(Clone, Copy, Debug)]
pub enum Movement {
    Release {
        handle: u32,
    },
    Wake {
        handle: u32,
        target: MovementTarget,
    },
    Push {
        handle: u32,
        target: MovementTarget,
        camera: u32,
        strength: u32,
        direction: [f32; 3],
    },
}
impl Movement {
    pub fn handle(self) -> u32 {
        match self {
            Self::Release { handle } | Self::Wake { handle, .. } | Self::Push { handle, .. } => {
                handle
            }
        }
    }
}
pub struct RuntimeContext<'a> {
    pub resource: &'a str,
    pub scene: &'a RefCell<SceneContext>,
    pub parameters: &'a ParameterGraph,
}
impl RuntimeContext<'_> {
    pub fn global(&self, local: u32) -> Result<u32> {
        self.scene.borrow().resolve(self.resource, local)
    }
    pub fn owner(&self, node: u32) -> Result<u32> {
        self.scene.borrow().behavior_owner(self.resource, node)
    }
    pub fn set_attribute(
        &self,
        target: u32,
        kind: &crate::assets::scene::AttributeType,
        value: Option<&crate::assets::parameter::Value>,
    ) -> Result<()> {
        use crate::{assets::parameter::Value, scene::value::convert};
        let mut scene = self.scene.borrow_mut();
        if let Some(parameter) = scene.object(target)?.attributes.get(&kind.name) {
            if let (Some(parameter), Some(value)) = (*parameter, value) {
                let guid = self.parameters.read(parameter)?.guid;
                self.parameters.write(parameter, convert(value, guid)?)?;
            }
            return Ok(());
        }
        let parameter = if kind.parameter_type == [0, 0] {
            None
        } else {
            let initial = match value {
                Some(value) => convert(value, kind.parameter_type)?,
                None => Value::zero(kind.parameter_type)?,
            };
            let id = scene.create(3, kind.name.clone(), self.resource, true)?;
            self.parameters.insert(id, initial)?;
            Some(id)
        };
        scene
            .object_mut(target)?
            .attributes
            .insert(kind.name.clone(), parameter);
        Ok(())
    }
    /// Append a live input to a building block with a script-owned value.
    /// Registration follows the value-then-input order of the BML hook.
    pub fn append_behavior_input(
        &self,
        script: u32,
        node: u32,
        name: &[u8],
        value: crate::assets::parameter::Value,
    ) -> Result<()> {
        let mut scene = self.scene.borrow_mut();
        let script = scene.resolve(self.resource, script)?;
        let node = scene.resolve(self.resource, node)?;
        if !scene.owns_instruction_data(scene.object(script)?)
            || !scene.owns_instruction_data(scene.object(node)?)
        {
            return Err(Error("behavior parameters require behavior owners".into()));
        }
        let dynamic = scene.object(script)?.dynamic;
        let source = scene.create(45, name.to_vec(), self.resource, dynamic)?;
        let input = scene.create(2, name.to_vec(), self.resource, dynamic)?;
        let guid = value.guid;
        self.parameters.insert(source, value)?;
        self.parameters.insert_direct_input(input, source, guid)?;
        scene.append_behavior_parameter(script, source, false)?;
        scene.append_behavior_parameter(node, input, true)
    }
    pub fn target(&self, c: &BlockContext<'_>) -> Result<Option<u32>> {
        if let Some(id) = c.behavior.target {
            c.target_parameter(id)
        } else {
            self.owner(c.node).map(Some)
        }
    }
    /// World-space point used by proximity tests. Barycenter mode follows
    /// the authored object class and geometry.
    pub fn object_position(&self, id: u32, barycenter: bool) -> Result<[f32; 3]> {
        let scene = self.scene.borrow();
        let object = scene.object(id)?;
        let matrix = scene.matrix(id)?;
        if barycenter {
            if object.class == 40 {
                let bounds = scene.bounding_box(id, false)?;
                return Ok(std::array::from_fn(|i| (bounds[i] + bounds[i + 3]) * 0.5));
            }
            if let Some(mesh) = object.current_mesh {
                let vertices = &scene.mesh(mesh)?.0.positions;
                let mut sum = [0.0; 3];
                for vertex in vertices {
                    for axis in 0..3 {
                        sum[axis] += vertex[axis];
                    }
                }
                if !vertices.is_empty() {
                    let factor = 1.0 / vertices.len() as f32;
                    sum.iter_mut().for_each(|axis| *axis *= factor);
                }
                return Ok(crate::scene::point(matrix, sum));
            }
        }
        Ok([matrix[3][0], matrix[3][1], matrix[3][2]])
    }
}
/// Host callbacks may read parameters before mutably borrowing the scene.
/// No scene borrow is held by the runtime while calling these methods.
pub trait Services {
    /// Subscribe a body to impact speeds, or release an existing subscription.
    fn listen_impacts(
        &mut self,
        _: u32,
        body: Option<(u32, crate::rigid_body::ImpactFilter)>,
    ) -> Result<()> {
        if body.is_some() {
            Err(Error("impact detection requires a physics host".into()))
        } else {
            Ok(())
        }
    }
    /// Register the player ball's three rolling surfaces, each with a contact and release delay.
    fn listen_roll_contacts(&mut self, _: u32, body: Option<u32>, _: [f32; 2]) -> Result<()> {
        if body.is_some() {
            Err(Error("rolling contact requires a physics host".into()))
        } else {
            Ok(())
        }
    }
    /// Material index and whether the ball started or stopped rolling on it.
    fn take_roll_contacts(&mut self, _: u32) -> Vec<(usize, bool)> {
        Vec::new()
    }
    /// Most recent collision gain and its order within the last physics frame.
    fn take_impact(&mut self, _: u32) -> Option<(usize, f32)> {
        None
    }
    fn allow_sound_instance(&mut self) -> bool {
        true
    }
    /// Apply an impulse at a point in world coordinates on a dynamic body.
    fn impulse_at(&mut self, _: u32, _: [f32; 3], _: [f32; 3], _: f32) -> Result<()> {
        Err(Error("impulse requires a physics host".into()))
    }
    /// Create or remove the rigid body of a native mechanism. Geometry channels are local to the resource.
    fn set_physics_globals(&mut self, _gravity: [f32; 3], _time_factor: f32) -> Result<()> {
        Err(Error(
            "physics host required for game time and gravity".into(),
        ))
    }
    fn mechanism_body(
        &mut self,
        _: u32,
        _: Option<&crate::rigid_body::RigidBody>,
        _: &RuntimeContext<'_>,
    ) -> Result<()> {
        Err(Error("mechanism requires a physics host".into()))
    }
    fn mechanism_force(
        &mut self,
        _: crate::rigid_body::AppliedForce,
        enable: bool,
        _: &RuntimeContext<'_>,
    ) -> Result<()> {
        if enable {
            Err(Error("force requires a physics host".into()))
        } else {
            Ok(())
        }
    }
    /// A missing joint definition releases the handle, including a queued creation.
    fn mechanism_joint(
        &mut self,
        _: u32,
        _: u32,
        joint: Option<crate::rigid_body::Joint>,
        _: &RuntimeContext<'_>,
    ) -> Result<()> {
        if joint.is_some() {
            Err(Error("joint requires a physics host".into()))
        } else {
            Ok(())
        }
    }
    fn movement(
        &mut self,
        command: Movement,
        _: &RefCell<SceneContext>,
        _: &ParameterGraph,
    ) -> Result<()> {
        match command {
            Movement::Release { .. } => Ok(()),
            _ => Err(Error("ball navigation requires a physics host".into())),
        }
    }
    /// Cheap check allowing `Runtime::tick` to skip draining empty command queues.
    #[inline]
    fn has_commands(&self) -> bool {
        true
    }
    /// Manager callbacks enqueue graph signals at their actual callback phase.
    fn commands(&mut self) -> Vec<Command> {
        Vec::new()
    }
    /// Called once per loaded resource, before its primitive Load callbacks.
    fn loaded(&mut self, _runtime: &RuntimeContext<'_>) -> Result<()> {
        Ok(())
    }
    /// Called after primitive Load callbacks and insertion into the scene.
    fn after_load(&mut self, _runtime: &RuntimeContext<'_>) -> Result<()> {
        Ok(())
    }
    /// Observe individual signals beyond the events declared in the native asset.
    fn trace_unbound_flow(&self) -> bool {
        true
    }
    /// Return true when the desktop player takes over loading the selected level.
    fn select_menu_level(&mut self, _level: i32) -> bool {
        false
    }
    fn level_event(&mut self, _event: LevelEvent, _runtime: &RuntimeContext<'_>) -> Result<()> {
        Ok(())
    }
    /// Called when execution reaches an output port or connection.
    fn flow(&mut self, _point: FlowPoint, _runtime: &RuntimeContext<'_>) -> Result<()> {
        Ok(())
    }
    fn preprocess(
        &mut self,
        _input: &dyn crate::FrameInput,
        _scene: &RefCell<SceneContext>,
        _parameters: &ParameterGraph,
    ) -> Result<()> {
        Ok(())
    }
    fn postprocess(
        &mut self,
        _input: &dyn crate::FrameInput,
        _scene: &RefCell<SceneContext>,
        _parameters: &ParameterGraph,
    ) -> Result<()> {
        Ok(())
    }
    fn destroyed(
        &mut self,
        _objects: &[u32],
        _scene: &RefCell<SceneContext>,
        _parameters: &ParameterGraph,
    ) -> Result<()> {
        Ok(())
    }
}
pub trait Host: Services {
    fn execute(
        &mut self,
        context: &mut BlockContext<'_>,
        runtime: &RuntimeContext<'_>,
    ) -> Result<BlockResult>;
    /// Optionally handle a primitive delegated to application overrides.
    /// Returning None resumes the normal dispatch.
    fn override_block(
        &mut self,
        _context: &mut BlockContext<'_>,
        _runtime: &RuntimeContext<'_>,
    ) -> Result<Option<BlockResult>> {
        Ok(None)
    }
    fn lifecycle(
        &mut self,
        _event: Lifecycle,
        _context: &mut BlockContext<'_>,
        _runtime: &RuntimeContext<'_>,
    ) -> Result<()> {
        Ok(())
    }
}
pub struct RejectHost;
impl Services for RejectHost {}
impl Host for RejectHost {
    fn execute(&mut self, c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<BlockResult> {
        Err(Error(format!(
            "unsupported host operation {:?} at {}:{}",
            c.effect(),
            r.resource,
            c.node
        )))
    }
}

/// Input sampled once before a game tick. The host preserves its native
/// frame duration and keyboard semantics; this trait does not synthesize edges.
pub trait FrameInput {
    fn delta_millis(&self) -> f32;
    fn key_held(&self, scan_code: u8) -> bool;
    fn held_keys(&self) -> [u64; 4] {
        let mut held = [0; 4];
        for code in 0..=u8::MAX {
            if self.key_held(code) {
                held[usize::from(code / 64)] |= 1 << (code % 64);
            }
        }
        held
    }
    fn mouse_button(&self, _button: usize) -> bool {
        false
    }
    fn mouse_absolute(&self) -> Option<[f32; 2]> {
        None
    }
    fn mouse_relative(&self) -> [f32; 3] {
        [0.0; 3]
    }

    fn validate(&self) -> Result<()> {
        let dt = self.delta_millis();
        if !dt.is_finite() || dt < 0.0 {
            return Err(Error("invalid frame duration".into()));
        }
        Ok(())
    }
}
