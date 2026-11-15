//! First native execution subset: one fast, undamped, non-rotating free body.
//! See docs/native-backend.md for source references and compatibility limits.

use super::numerics::{add_scaled_double, add_scaled_single};
use super::{
    Backend, ObservationDetail, ResetMode, ResetRequest, RunStatus, StepOutput, StepRequest,
};
use crate::input::InputState;
use crate::observation::{BallState, Observation, SamplePhase};
use crate::runtime::RuntimeIdentity;
use crate::utility::DeltaTime;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

const TIME_EPSILON: f64 = 1.0e-6_f32 as f64;
const MAX_PSI_PER_TICK: u64 = 4096;

/// Explicit physics scene, not an original Ballance level or behavior graph.
/// There is no collision geometry, damping, spin, input force, or game timer.
/// Speeds must stay above 1 and at most 2000 units/second: IVP's fast,
/// unclipped range.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FreeFlightScene {
    pub name: String,
    pub position: [f64; 3],
    pub velocity: [f32; 3],
    /// CK/IVP gravity controller stores its vector as f32.
    pub gravity: [f32; 3],
    pub psi_seconds: f64,
    /// CKIpionManager's cached delta before the first frame. Supply the target
    /// startup value explicitly when comparing a TAS-initialized environment.
    pub initial_average_delta: DeltaTime,
}

impl Default for FreeFlightScene {
    fn default() -> Self {
        Self {
            name: "free-flight".into(),
            position: [0.0, 5.0, 0.0],
            // Keep the body fast even while its vertical speed crosses zero.
            velocity: [2.0, 0.0, 0.0],
            gravity: [0.0, -9.81, 0.0],
            psi_seconds: 1.0 / 66.0,
            initial_average_delta: DeltaTime::from_millis(0.0).expect("finite duration"),
        }
    }
}

/// Read-only diagnostics of the physics clock, independent of input time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhysicsProgress {
    pub time_seconds: f64,
    pub last_psi_seconds: f64,
    pub psi_steps: u64,
    pub averaged_delta_ms: f32,
    pub last_physics_delta_seconds: f32,
}

#[derive(Debug, Clone, Copy)]
struct State {
    next_frame: u64,
    clock: PhysicsProgress,
    /// IVP's event queue stores time relative to the current PSI base as f32.
    next_event_offset: f32,
    position_at_psi: [f64; 3],
    interpolation_velocity: [f32; 3],
    velocity: [f32; 3],
}

/// Pure Rust backend for an explicitly limited IVP free-flight scene.
///
/// Unsupported operations fail instead of silently approximating a game level.
/// Only FreshRuntime resets, neutral input and BallKinematics capture are
/// supported. Any failed reset/step requires another successful reset.
pub struct NativeBackend {
    identity: RuntimeIdentity,
    scene: FreeFlightScene,
    state: Option<State>,
}

impl NativeBackend {
    pub fn new(identity: RuntimeIdentity, scene: FreeFlightScene) -> Result<Self> {
        if scene.name.is_empty()
            || scene.position.iter().any(|v| !(*v as f32).is_finite())
            || scene.gravity.iter().any(|v| !v.is_finite())
            || !(f64::from(1.0_f32 / 200.0)..=f64::from(1.0_f32 / 10.0))
                .contains(&scene.psi_seconds)
        {
            return Err(Error("invalid free-flight scene or PSI interval".into()));
        }
        check_speed(scene.velocity)?;
        Ok(Self {
            identity,
            scene,
            state: None,
        })
    }

    pub fn physics_progress(&self) -> Option<PhysicsProgress> {
        self.state.map(|state| state.clock)
    }

    fn ball(&self, state: &State) -> Result<BallState> {
        let elapsed = state.clock.time_seconds - state.clock.last_psi_seconds;
        let position = std::array::from_fn(|axis| {
            add_scaled_double(
                state.position_at_psi[axis],
                state.interpolation_velocity[axis],
                elapsed,
            ) as f32
        });
        if position.iter().any(|v| !v.is_finite()) {
            return Err(Error(
                "free-flight position exceeds observation range".into(),
            ));
        }
        Ok(BallState {
            position,
            velocity: state.velocity,
            angular_velocity: Some([0.0; 3]),
        })
    }

    fn advance(&self, state: &mut State, delta: DeltaTime) -> Result<()> {
        // The original manager retains the unrounded average for conversion
        // to physics seconds, then stores both outputs independently as f32.
        let average =
            (f64::from(state.clock.averaged_delta_ms) * 3.0 + f64::from(delta.millis())) * 0.25;
        state.clock.averaged_delta_ms = average as f32;
        let physics_delta = (average * f64::from(0.001_f32)) as f32;
        state.clock.last_physics_delta_seconds = physics_delta;
        if !physics_delta.is_finite() {
            return Err(Error("physics delta exceeds supported range".into()));
        }
        // IVP drops these durations instead of accumulating them for later.
        if f64::from(physics_delta) <= TIME_EPSILON {
            return Ok(());
        }
        let target = state.clock.time_seconds + f64::from(physics_delta);
        if !target.is_finite() || target <= state.clock.time_seconds {
            return Err(Error("physics clock cannot advance".into()));
        }
        let mut tick_steps = 0;
        // Strict comparison is intentional: an event exactly at target waits
        // for the next call. The initial queue contains a PSI at time zero.
        while f64::from(state.next_event_offset) < target - state.clock.last_psi_seconds {
            if tick_steps == MAX_PSI_PER_TICK {
                return Err(Error("free-flight PSI work limit exceeded".into()));
            }
            let event_time = state.clock.last_psi_seconds + f64::from(state.next_event_offset);
            let elapsed = event_time - state.clock.last_psi_seconds;
            for axis in 0..3 {
                state.position_at_psi[axis] = add_scaled_double(
                    state.position_at_psi[axis],
                    state.interpolation_velocity[axis],
                    elapsed,
                );
                state.velocity[axis] = add_scaled_single(
                    state.velocity[axis],
                    self.scene.gravity[axis],
                    self.scene.psi_seconds,
                );
            }
            check_speed(state.velocity)?;
            state.interpolation_velocity = state.velocity;
            state.clock.last_psi_seconds = event_time;
            state.clock.psi_steps = state
                .clock
                .psi_steps
                .checked_add(1)
                .ok_or_else(|| Error("PSI counter overflow".into()))?;
            let next_event = event_time + self.scene.psi_seconds;
            state.next_event_offset = (next_event - event_time) as f32;
            if state.next_event_offset <= 0.0 {
                return Err(Error("physics event clock cannot advance".into()));
            }
            tick_steps += 1;
        }
        state.clock.time_seconds = target;
        Ok(())
    }
}

impl Backend for NativeBackend {
    fn identity(&self) -> &RuntimeIdentity {
        &self.identity
    }

    fn reset(&mut self, request: &ResetRequest) -> Result<()> {
        self.state = None;
        if request.mode != ResetMode::FreshRuntime || request.level != self.scene.name {
            return Err(Error(
                "native subset requires FreshRuntime and the configured free-flight scene".into(),
            ));
        }
        self.state = Some(State {
            next_frame: 0,
            clock: PhysicsProgress {
                time_seconds: 0.0,
                last_psi_seconds: 0.0,
                psi_steps: 0,
                averaged_delta_ms: self.scene.initial_average_delta.millis(),
                last_physics_delta_seconds: 0.0,
            },
            next_event_offset: 0.0,
            position_at_psi: self.scene.position,
            interpolation_velocity: [0.0; 3],
            velocity: self.scene.velocity,
        });
        Ok(())
    }

    fn step(&mut self, request: StepRequest<'_>) -> Result<StepOutput> {
        let mut state = self
            .state
            .take()
            .ok_or_else(|| Error("native backend requires a successful reset".into()))?;
        request.input.state.validate()?;
        if request.frame != state.next_frame {
            return Err(Error("non-contiguous native input frame".into()));
        }
        if request.input.state != InputState::default() || request.external_clock_ns.is_some() {
            return Err(Error(
                "native free-flight subset supports neutral input without external clocks".into(),
            ));
        }
        if request
            .capture
            .is_some_and(|capture| capture.detail != ObservationDetail::BallKinematics)
        {
            return Err(Error(
                "native subset cannot capture an observable game world".into(),
            ));
        }
        state.next_frame = state
            .next_frame
            .checked_add(1)
            .ok_or_else(|| Error("native frame counter overflow".into()))?;
        let before = request
            .capture
            .filter(|capture| capture.phase == SamplePhase::PostInput)
            .map(|_| self.ball(&state))
            .transpose()?;
        self.advance(&mut state, request.input.delta)?;
        // Check finite output even when capture is disabled.
        let after = self.ball(&state)?;
        let observation = request.capture.map(|capture| Observation {
            frame: request.frame,
            phase: capture.phase,
            delta: request.input.delta,
            ball: Some(before.unwrap_or(after)),
            world: None,
            input: Some(request.input.state.clone()),
            events: vec![],
        });
        self.state = Some(state);
        Ok(StepOutput {
            status: RunStatus::Running,
            observation,
            events: vec![],
        })
    }
}

fn check_speed(velocity: [f32; 3]) -> Result<()> {
    let square = velocity
        .into_iter()
        .map(|v| f64::from(v).powi(2))
        .sum::<f64>();
    if !square.is_finite() || square <= 1.0 || square > 2000.0 * 2000.0 {
        return Err(Error(
            "native free-flight subset does not implement slow-body/sleep or speed clipping".into(),
        ));
    }
    Ok(())
}
