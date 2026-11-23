use serde::{Deserialize, Serialize};

use crate::Result;
use crate::input::InputFrame;
use crate::observation::{GameEvent, Observation, SamplePhase};
use crate::runtime::RuntimeIdentity;

mod body;
mod controllers;
pub use body::BodyParameters;
pub use controllers::ForceController;
mod numerics;
mod rotation;
pub use rotation::RotationProgress;
pub mod level;
pub mod world;

pub use world::PhysicsProgress;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResetMode {
    /// Recreate process-global engine/physics state. Returning success for an
    /// ordinary level restart here violates the backend contract.
    FreshRuntime,
    ReloadLevel,
    RestartLevel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResetRequest {
    pub level: String,
    pub mode: ResetMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObservationDetail {
    BallKinematics,
    ObservableWorld,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capture {
    pub phase: SamplePhase,
    pub detail: ObservationDetail,
}

pub struct StepRequest<'a> {
    pub frame: u64,
    pub input: &'a InputFrame,
    /// Optional virtual/reference clock for external time queries. None means
    /// unspecified, not zero. Interpretation must be recorded in the profile.
    pub external_clock_ns: Option<u64>,
    pub capture: Option<Capture>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunStatus {
    Running,
    Dead,
    Finished,
}

#[derive(Debug, Clone)]
pub struct StepOutput {
    pub status: RunStatus,
    pub observation: Option<Observation>,
    pub events: Vec<GameEvent>,
}

/// One implementation advances both behavior graphs AND physics, in original
/// callback order. `step` executes exactly one full engine tick using the given
/// f32 duration, including during game pause/menu states. It never sleeps,
/// renders, guesses a physics substep count, or changes the timestep for speed.
///
/// The caller owns thread scheduling and consumes the returned observations.
pub trait Backend {
    fn identity(&self) -> &RuntimeIdentity;
    fn reset(&mut self, request: &ResetRequest) -> Result<()>;
    fn step(&mut self, request: StepRequest<'_>) -> Result<StepOutput>;
}
