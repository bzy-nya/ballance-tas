//! Execute the native free-flight subset; this does not replay a game level.

use ballance_core::Result;
use ballance_core::backend::*;
use ballance_core::input::{InputFrame, InputState};
use ballance_core::observation::SamplePhase;
use ballance_core::replay::{Pacing, Session};
use ballance_core::runtime::RuntimeIdentity;
use ballance_core::utility::DeltaTime;
use std::collections::BTreeMap;
use std::ops::ControlFlow;

fn main() -> Result<()> {
    // This demo does not write a reference Trace. Real comparisons must supply
    // the actual component and resource hashes of their target environment.
    let identity = RuntimeIdentity {
        profile: "native-free-flight-demo".into(),
        components: vec![],
        assets: BTreeMap::new(),
        settings: BTreeMap::new(),
        floating_point_environment: "x87 PC64 nearest-even".into(),
    };
    let mut session = Session::new(NativeBackend::new(identity, FreeFlightScene::default())?);
    session.reset(&ResetRequest {
        level: "free-flight".into(),
        mode: ResetMode::FreshRuntime,
    })?;
    let input = InputFrame {
        delta: DeltaTime::from_hz(264.0)?,
        state: InputState::default(),
    };
    let mut last_ball = None;
    let report = session.replay(
        std::iter::repeat_n(input, 2640),
        Pacing::Unlimited,
        Some(Capture {
            phase: SamplePhase::PostLogic,
            detail: ObservationDetail::BallKinematics,
        }),
        |output| {
            last_ball = output.observation.as_ref().and_then(|o| o.ball.clone());
            ControlFlow::Continue(())
        },
    )?;
    let clock = session
        .backend()
        .physics_progress()
        .expect("successful replay");
    println!(
        "{}",
        serde_json::json!({
            "implementation": "native-free-flight-subset",
            "frames": report.processed_frames,
            "input_time_ms": report.simulation_ms,
            "physics_time_seconds": clock.time_seconds,
            "psi_steps": clock.psi_steps,
            "host_elapsed_ms": report.host_elapsed.as_secs_f64() * 1000.0,
            "ball": last_ball,
        })
    );
    Ok(())
}
