//! Simulation reuses this observation storage and lends it to consumers.
//! Clone explicitly to retain past frames. These are not restorable snapshots.
//! Entity IDs belong to the loaded scene and must survive observation order.

use serde::{Deserialize, Serialize};

use crate::input::InputState;
use crate::physics::DeltaTime;

mod collect;
pub(crate) use collect::ObservationCache;

pub type EntityId = u32;
pub type Vec3 = [f32; 3];
/// CK matrix values in the backend's documented native order. Do not transpose
/// or convert coordinates before validation; consumers handle conversion.
pub type Matrix4 = [f32; 16];

/// Controls how much data the simulation collects after advancing a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationMode {
    Full,
    /// Collect ball and level state plus ordered events. Omit the input copy
    /// and leave the array of observed dynamic bodies empty.
    Gameplay,
    /// Collect ball and level state, ordered events, and active ball contacts
    /// and impacts without allocating partner name strings or scanning all
    /// dynamic bodies.
    Telemetry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SamplePhase {
    /// After input sampling, before graph and physics processing.
    PostInput,
    /// After the entire CKContext Process call, including physics postprocess.
    PostLogic,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BallState {
    pub position: Vec3,
    pub velocity: Vec3,
    pub angular_velocity: Option<Vec3>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodyState {
    pub id: EntityId,
    pub world_matrix: Matrix4,
    pub velocity: Vec3,
    pub angular_velocity: Vec3,
    pub physicalized: bool,
    pub sleeping: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LevelPhase {
    Menu,
    Loading,
    Playing,
    Paused,
    Dead,
    Finished,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LevelState {
    pub name: String,
    /// None when no selected game extension exposes a phase callback.
    pub phase: Option<LevelPhase>,
    pub sector: i32,
    pub score: i32,
    pub lives: i32,
    pub ball_entity: Option<EntityId>,
    pub ball_kind: Option<String>,
}

/// Observed game camera values for behavior and trace comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraState {
    pub world_matrix: Matrix4,
    pub projection_matrix: Matrix4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContactFeature {
    Face,
    Edge,
    Vertex,
    Polyhedron,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BallContact {
    pub partner: EntityId,
    pub partner_name: String,
    pub feature: ContactFeature,
    pub point: Vec3,
    /// Unit surface normal oriented from the contact surface toward the ball.
    pub normal: Vec3,
    pub penetration: f32,
    pub normal_impulse: f32,
    pub friction_impulse: Vec3,
    pub friction: f32,
    pub elasticity: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BallImpact {
    pub partner: EntityId,
    pub partner_name: String,
    pub point: Vec3,
    /// Unit impact normal oriented from the struck surface toward the ball.
    pub normal: Vec3,
    pub relative_velocity: Vec3,
    pub normal_speed: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldState {
    /// Absent until the authored game data arrays are available.
    pub level: Option<LevelState>,
    /// Dynamic bodies sorted by stable entity ID. Empty in gameplay-only samples.
    pub bodies: Vec<BodyState>,
    pub camera: Option<CameraState>,
    /// Active persistent contacts involving the player ball. Empty in gameplay-only samples.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ball_contacts: Vec<BallContact>,
    /// Discrete impacts resolved on this input frame involving the player ball.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ball_impacts: Vec<BallImpact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameEvent {
    pub name: String,
    /// Original callback data; ordering within the observation is significant.
    pub data: String,
}

/// Output committed exactly once per completed input, including headless inputs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameOutput {
    pub phase: Option<LevelPhase>,
    pub events: Vec<GameEvent>,
}
impl FrameOutput {
    pub(crate) fn project(&self, out: &mut Observation) {
        if let Some(level) = out.world.as_mut().and_then(|w| w.level.as_mut()) {
            level.phase = self.phase;
        }
        out.events.clone_from(&self.events);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    /// Zero-based index of the input frame being processed, not render count.
    pub frame: u64,
    pub phase: SamplePhase,
    pub delta: DeltaTime,
    pub ball: Option<BallState>,
    /// Absent for imported ball-only validation dumps.
    pub world: Option<WorldState>,
    /// Absent in gameplay-only samples and reference dumps without input.
    pub input: Option<InputState>,
    pub events: Vec<GameEvent>,
}
