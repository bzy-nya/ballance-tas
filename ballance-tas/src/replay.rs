//! Replay backend contract and frame pacing.

use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use ballance_core::input::InputFrame;
use ballance_core::observation::{GameEvent, Observation, SamplePhase};
use ballance_core::runtime::RuntimeIdentity;
use ballance_core::{Error, Result};
use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pacing {
    /// Pace to the sum of input durations. No dropped ticks when behind.
    RealTime,
    /// Execute the same ticks and input durations without waiting.
    Unlimited,
}

#[derive(Debug, Clone)]
pub struct ReplayReport {
    pub processed_frames: u64,
    pub simulation_ms: f64,
    pub host_elapsed: Duration,
    pub interrupted: bool,
}

/// Small-step interface for GUI event loops or optimizer batches. Reset is
/// explicit; beginning another replay does not silently reload the level.
pub struct Session<B> {
    backend: B,
    next_frame: u64,
    ready: bool,
}

impl<B: Backend> Session<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            next_frame: 0,
            ready: false,
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn reset(&mut self, request: &ResetRequest) -> Result<()> {
        self.ready = false;
        self.backend.reset(request)?;
        self.next_frame = 0;
        self.ready = true;
        Ok(())
    }

    pub fn next_frame(&self) -> u64 {
        self.next_frame
    }

    pub fn step(
        &mut self,
        input: &InputFrame,
        capture: Option<Capture>,
        external_clock_ns: Option<u64>,
    ) -> Result<StepOutput> {
        if !self.ready {
            return Err(Error(
                "session requires a successful reset before stepping".into(),
            ));
        }
        input.state.validate()?;
        let next = self
            .next_frame
            .checked_add(1)
            .ok_or_else(|| Error("frame index overflow".into()))?;
        // A backend can fail after partially advancing. Require reset after
        // any backend/capture failure rather than reusing ambiguous state.
        self.ready = false;
        let output = self.backend.step(StepRequest {
            frame: self.next_frame,
            input,
            capture,
            external_clock_ns,
        })?;
        self.next_frame = next;
        if let Some(spec) = capture {
            let observation = output
                .observation
                .as_ref()
                .ok_or_else(|| Error("backend omitted requested observation".into()))?;
            if observation.frame != next - 1
                || observation.phase != spec.phase
                || observation.delta.millis().to_bits() != input.delta.millis().to_bits()
                || (spec.detail == ObservationDetail::ObservableWorld
                    && observation.world.is_none())
                || (spec.detail == ObservationDetail::BallKinematics && observation.ball.is_none())
            {
                return Err(Error(
                    "backend observation violates capture contract".into(),
                ));
            }
        }
        self.ready = true;
        Ok(output)
    }

    /// Blocking convenience driver; use from a worker thread for interactive
    /// applications. The sink sees EVERY tick even if GUI rendering is sparse.
    /// Return Break to cancel at a frame boundary. Dead/Finished are delivered
    /// as outputs and do not implicitly discard the remaining movie inputs.
    pub fn replay(
        &mut self,
        inputs: impl IntoIterator<Item = InputFrame>,
        pacing: Pacing,
        capture: Option<Capture>,
        mut sink: impl FnMut(&StepOutput) -> ControlFlow<()>,
    ) -> Result<ReplayReport> {
        drive(inputs, pacing, |input| {
            let output = self.step(input, capture, None)?;
            Ok(sink(&output))
        })
    }
}

/// Caller-side real-time or unthrottled playback of the shared simulation.
/// Startup frames, plugin selection and movie decoding remain explicit.
pub fn play<H: ballance_core::simulation::SimulationHooks>(
    simulation: &mut ballance_core::Simulation<H>,
    inputs: impl IntoIterator<Item = InputFrame>,
    pacing: Pacing,
    mut sink: impl FnMut(&ballance_core::observation::Observation) -> ControlFlow<()>,
) -> Result<ReplayReport> {
    drive(inputs, pacing, |input| Ok(sink(simulation.step(input)?)))
}

fn drive(
    inputs: impl IntoIterator<Item = InputFrame>,
    pacing: Pacing,
    mut consume: impl FnMut(&InputFrame) -> Result<ControlFlow<()>>,
) -> Result<ReplayReport> {
    let start = Instant::now();
    let mut report = ReplayReport {
        processed_frames: 0,
        simulation_ms: 0.0,
        host_elapsed: Duration::ZERO,
        interrupted: false,
    };
    for input in inputs {
        let next_ms = report.simulation_ms + f64::from(input.delta.millis());
        let target = Duration::try_from_secs_f64(next_ms / 1000.0)
            .map_err(|_| Error("replay duration exceeds host clock range".into()))?;
        let control = consume(&input)?;
        report.processed_frames += 1;
        report.simulation_ms = next_ms;
        if control.is_break() {
            report.interrupted = true;
            break;
        }
        if pacing == Pacing::RealTime {
            // Relative elapsed arithmetic avoids Instant overflow and does
            // not accumulate the scheduler's oversleep from each tick.
            if let Some(wait) = target.checked_sub(start.elapsed()) {
                std::thread::sleep(wait);
            }
        }
    }
    report.host_elapsed = start.elapsed();
    Ok(report)
}

/// The replay tools accept one optional PlayMinion policy as a trailing flag.
pub fn play_minion_option(arg: Option<&str>) -> crate::compat::PlayMinionMode {
    use crate::compat::PlayMinionMode;
    match arg {
        Some("--suppress-sound-instances") => PlayMinionMode::Intercept,
        Some("--rewrite-play-minion") => PlayMinionMode::Rewrite,
        _ => PlayMinionMode::Original,
    }
}

/// Select the Level_01 gameplay adapter with a trailing opt-in flag.
pub fn split_gameplay_runtime(
    args: &[String],
) -> (&[String], ballance_core::runtime::GameplayRuntime) {
    use ballance_core::runtime::GameplayRuntime;
    match args.split_last() {
        Some((flag, rest)) if flag == "--ballance-runtime" => (rest, GameplayRuntime::Rules),
        #[cfg(feature = "virtools")]
        _ => (args, GameplayRuntime::Virtools),
        #[cfg(not(feature = "virtools"))]
        _ => (args, GameplayRuntime::Rules),
    }
}

/// Remove the optional immediate reward policy from a headless replay command.
pub fn split_extra_reward_mode(
    args: &[String],
) -> (&[String], ballance_core::simulation::ExtraRewardMode) {
    use ballance_core::simulation::ExtraRewardMode;
    match args.split_last() {
        Some((flag, rest)) if flag == "--instant-extra-rewards" => (rest, ExtraRewardMode::Instant),
        _ => (args, ExtraRewardMode::Simulate),
    }
}

/// Startup ticks for a headless player. The clock starts when the first tick is
/// requested, so loading resources does not become part of the first delta.
pub fn startup_inputs() -> impl Iterator<Item = InputFrame> {
    let mut previous = None;
    std::iter::from_fn(move || {
        let now = Instant::now();
        let elapsed = previous
            .replace(now)
            .map_or(Duration::ZERO, |last| now - last);
        Some(ballance_core::tas_support::startup_input(elapsed))
    })
}
