use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use crate::backend::{Backend, Capture, ResetRequest, StepOutput, StepRequest};
use crate::input::InputFrame;
use crate::{Error, Result};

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
                || (spec.detail == crate::backend::ObservationDetail::ObservableWorld
                    && observation.world.is_none())
                || (spec.detail == crate::backend::ObservationDetail::BallKinematics
                    && observation.ball.is_none())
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
            let output = self.step(&input, capture, None)?;
            report.processed_frames += 1;
            report.simulation_ms = next_ms;
            if sink(&output).is_break() {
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
}
