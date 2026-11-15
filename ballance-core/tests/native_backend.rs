//! Differential checks against independently executed upstream IVP, plus the
//! native subset's lifecycle/error boundary. Not original-level parity tests.

use ballance_core::backend::*;
use ballance_core::input::{InputFrame, InputState, JoystickState};
use ballance_core::observation::{BallState, SamplePhase};
use ballance_core::replay::{Pacing, Session};
use ballance_core::runtime::RuntimeIdentity;
use ballance_core::utility::DeltaTime;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::ops::ControlFlow;

fn identity() -> RuntimeIdentity {
    RuntimeIdentity {
        profile: "upstream-ivp-free-flight-subset".into(),
        components: vec![],
        assets: BTreeMap::new(),
        settings: BTreeMap::new(),
        floating_point_environment: "x87 PC64 nearest-even".into(),
    }
}

fn input(delta: f32) -> InputFrame {
    InputFrame {
        delta: DeltaTime::from_millis(delta).unwrap(),
        state: InputState::default(),
    }
}

fn reset(backend: &mut NativeBackend, name: &str) {
    backend
        .reset(&ResetRequest {
            level: name.into(),
            mode: ResetMode::FreshRuntime,
        })
        .unwrap();
}

fn capture(phase: SamplePhase) -> Capture {
    Capture {
        phase,
        detail: ObservationDetail::BallKinematics,
    }
}

#[derive(Deserialize)]
struct Reference {
    ivp_commit: String,
    x87_emulation: bool,
    cases: Vec<ReferenceCase>,
}

#[derive(Deserialize)]
struct ReferenceCase {
    scene: FreeFlightScene,
    frames: Vec<ReferenceFrame>,
}

#[derive(Deserialize)]
struct ReferenceFrame {
    delta_bits: u32,
    pre_position_bits: [u32; 3],
    pre_velocity_bits: [u32; 3],
    position_bits: [u32; 3],
    velocity_bits: [u32; 3],
    physics_time_bits: u64,
    last_psi_bits: u64,
    psi_steps: u64,
    average_bits: u32,
    physics_delta_bits: u32,
}

#[test]
fn native_matches_independent_ivp_at_both_observation_phases() {
    let reference: Reference =
        serde_json::from_str(include_str!("../../fixtures/physics/free-flight.json")).unwrap();
    assert_eq!(
        reference.ivp_commit,
        "c13d9697c7d7b7800c3c1e9bcb7057d2e53c8bd2"
    );
    assert!(reference.x87_emulation);
    assert_eq!(
        reference
            .cases
            .iter()
            .map(|c| c.frames.len())
            .sum::<usize>(),
        668
    );
    for case in reference.cases {
        for phase in [SamplePhase::PostInput, SamplePhase::PostLogic] {
            let mut backend = NativeBackend::new(identity(), case.scene.clone()).unwrap();
            reset(&mut backend, &case.scene.name);
            for (index, expected) in case.frames.iter().enumerate() {
                let input = input(f32::from_bits(expected.delta_bits));
                let output = backend
                    .step(StepRequest {
                        frame: index as u64,
                        input: &input,
                        capture: Some(capture(phase)),
                        external_clock_ns: None,
                    })
                    .unwrap();
                let observed = output.observation.unwrap();
                let ball = observed.ball.unwrap();
                let clock = backend.physics_progress().unwrap();
                let context = format!("{} {phase:?} frame {index}", case.scene.name);
                let (position, velocity) = if phase == SamplePhase::PostInput {
                    (expected.pre_position_bits, expected.pre_velocity_bits)
                } else {
                    (expected.position_bits, expected.velocity_bits)
                };
                assert_eq!(
                    ball.position.map(f32::to_bits),
                    position,
                    "{context} position"
                );
                assert_eq!(
                    ball.velocity.map(f32::to_bits),
                    velocity,
                    "{context} velocity"
                );
                assert_eq!(ball.angular_velocity.unwrap(), [0.0; 3], "{context} spin");
                assert_eq!(
                    clock.time_seconds.to_bits(),
                    expected.physics_time_bits,
                    "{context} clock"
                );
                assert_eq!(
                    clock.last_psi_seconds.to_bits(),
                    expected.last_psi_bits,
                    "{context} PSI clock"
                );
                assert_eq!(clock.psi_steps, expected.psi_steps, "{context} PSI count");
                assert_eq!(
                    clock.averaged_delta_ms.to_bits(),
                    expected.average_bits,
                    "{context} average"
                );
                assert_eq!(
                    clock.last_physics_delta_seconds.to_bits(),
                    expected.physics_delta_bits,
                    "{context} physics dt"
                );
                assert_eq!(observed.frame, index as u64);
                assert_eq!(observed.delta.millis().to_bits(), expected.delta_bits);
                assert_eq!(observed.phase, phase);
                assert_eq!(output.status, RunStatus::Running);
            }
        }
    }
}

fn run(pacing: Pacing, sampling: Option<Capture>) -> (BallState, PhysicsProgress) {
    let mut session =
        Session::new(NativeBackend::new(identity(), FreeFlightScene::default()).unwrap());
    session
        .reset(&ResetRequest {
            level: "free-flight".into(),
            mode: ResetMode::FreshRuntime,
        })
        .unwrap();
    let inputs = [0.0, 1.0, 4.0, 33.0, 0.5, 7.0].map(input);
    session
        .replay(inputs, pacing, sampling, |_| ControlFlow::Continue(()))
        .unwrap();
    let progress = session.backend().physics_progress().unwrap();
    // Observe the state reached by the previous run without conflating it
    // with the physics advanced by this extra tick.
    let ball = session
        .step(&input(0.0), Some(capture(SamplePhase::PostInput)), None)
        .unwrap()
        .observation
        .unwrap()
        .ball
        .unwrap();
    (ball, progress)
}

#[test]
fn pacing_and_capture_do_not_change_native_motion() {
    let expected = run(Pacing::Unlimited, Some(capture(SamplePhase::PostLogic)));
    assert_eq!(
        run(Pacing::RealTime, Some(capture(SamplePhase::PostLogic))),
        expected
    );
    assert_eq!(
        run(Pacing::Unlimited, Some(capture(SamplePhase::PostInput))),
        expected
    );
    assert_eq!(run(Pacing::Unlimited, None), expected);
}

#[test]
fn fresh_reset_reproduces_motion_and_other_reset_modes_are_not_aliased() {
    let mut backend = NativeBackend::new(identity(), FreeFlightScene::default()).unwrap();
    let input = input(30.0);
    let step = |backend: &mut NativeBackend| {
        backend.step(StepRequest {
            frame: 0,
            input: &input,
            capture: Some(capture(SamplePhase::PostLogic)),
            external_clock_ns: None,
        })
    };
    assert!(step(&mut backend).is_err());
    reset(&mut backend, "free-flight");
    let first = step(&mut backend).unwrap().observation;
    reset(&mut backend, "free-flight");
    assert_eq!(step(&mut backend).unwrap().observation, first);
    for (level, mode) in [
        ("free-flight", ResetMode::ReloadLevel),
        ("free-flight", ResetMode::RestartLevel),
        ("Level_01", ResetMode::FreshRuntime),
    ] {
        assert!(
            backend
                .reset(&ResetRequest {
                    level: level.into(),
                    mode
                })
                .is_err()
        );
        assert!(step(&mut backend).is_err());
    }
}

#[test]
fn unsupported_inputs_capture_and_clock_fail_explicitly_and_invalidate_backend() {
    let mut backend = NativeBackend::new(identity(), FreeFlightScene::default()).unwrap();
    for kind in 0..7 {
        reset(&mut backend, "free-flight");
        let mut input = input(4.0);
        let mut frame = 0;
        let mut sampling = None;
        let mut clock = None;
        match kind {
            0 => input.state.keyboard.set(0xc8, true, false),
            1 => input.state.mouse.relative_motion = [1.0, 0.0],
            2 => input.state.joysticks.push(JoystickState {
                device: 0,
                axes: [0.0; 6],
                sliders: [0.0; 2],
                buttons: vec![],
                pov: None,
            }),
            3 => clock = Some(0),
            4 => {
                sampling = Some(Capture {
                    phase: SamplePhase::PostLogic,
                    detail: ObservationDetail::ObservableWorld,
                })
            }
            5 => frame = 1,
            6 => input.delta = DeltaTime::from_millis(1.0e9).unwrap(),
            _ => unreachable!(),
        }
        assert!(
            backend
                .step(StepRequest {
                    frame,
                    input: &input,
                    capture: sampling,
                    external_clock_ns: clock
                })
                .is_err()
        );
        assert!(backend.physics_progress().is_none());
        assert!(
            backend
                .step(StepRequest {
                    frame: 0,
                    input: &input,
                    capture: None,
                    external_clock_ns: None
                })
                .is_err()
        );
    }
}

#[test]
fn unsupported_dynamics_and_invalid_scenes_are_rejected() {
    for velocity in [[0.0; 3], [1.0, 0.0, 0.0]] {
        assert!(
            NativeBackend::new(
                identity(),
                FreeFlightScene {
                    velocity,
                    ..FreeFlightScene::default()
                }
            )
            .is_err()
        );
    }
    assert!(
        NativeBackend::new(
            identity(),
            FreeFlightScene {
                position: [f64::NAN, 0.0, 0.0],
                ..FreeFlightScene::default()
            }
        )
        .is_err()
    );
    assert!(
        NativeBackend::new(
            identity(),
            FreeFlightScene {
                psi_seconds: 0.001,
                ..FreeFlightScene::default()
            }
        )
        .is_err()
    );
    for (velocity, gravity) in [
        ([2.0, 0.0, 0.0], [-100.0, 0.0, 0.0]),
        ([1999.0, 0.0, 0.0], [1000.0, 0.0, 0.0]),
    ] {
        let mut backend = NativeBackend::new(
            identity(),
            FreeFlightScene {
                velocity,
                gravity,
                ..FreeFlightScene::default()
            },
        )
        .unwrap();
        reset(&mut backend, "free-flight");
        assert!(
            backend
                .step(StepRequest {
                    frame: 0,
                    input: &input(4.0),
                    capture: None,
                    external_clock_ns: None
                })
                .is_err()
        );
        assert!(backend.physics_progress().is_none());
    }
}
