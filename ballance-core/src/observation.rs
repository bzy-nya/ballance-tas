//! Per-frame observations and their component data. These are owned values,
//! independent of the engine and renderer, not complete restorable snapshots.
//! Entity IDs belong to the loaded scene and must survive observation order.

use serde::{Deserialize, Serialize};

use crate::input::InputState;
use crate::utility::DeltaTime;

pub type EntityId = u32;
pub type Vec3 = [f32; 3];
/// CK matrix values in the backend's documented native order. Do not transpose
/// or convert coordinates before validation; consumers handle conversion.
pub type Matrix4 = [f32; 16];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SamplePhase {
    /// BallanceTAS ValidationService's post-input-manager callback.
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
    pub phase: LevelPhase,
    pub sector: i32,
    pub score: i32,
    pub lives: i32,
    pub ball_entity: Option<EntityId>,
    pub ball_kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimerState {
    pub sr_api_ms: f32,
    pub sr_accumulated_ms: f64,
    pub sr_running: bool,
    /// Optional reference/virtual external-clock reading, NOT host benchmark
    /// duration. A wall-clock timer cannot be inferred from input frame sums.
    pub external_elapsed_ms: Option<f64>,
}

/// Observed game camera values for behavior and trace comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraState {
    pub world_matrix: Matrix4,
    pub projection_matrix: Matrix4,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldState {
    pub level: LevelState,
    pub timers: TimerState,
    /// Sorted by stable entity ID. Must include all observed dynamic bodies.
    pub bodies: Vec<BodyState>,
    pub camera: Option<CameraState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameEvent {
    pub name: String,
    /// Original callback data; ordering within the observation is significant.
    pub data: String,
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
    /// Absent if the reference format did not capture actual sampled inputs.
    pub input: Option<InputState>,
    pub events: Vec<GameEvent>,
}
