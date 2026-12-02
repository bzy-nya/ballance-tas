//! Synthetic validation tests; these are not game parity evidence.

use crate::validation::*;
use ballance_core::input::InputState;
use ballance_core::observation::*;
use ballance_core::physics::DeltaTime;
use ballance_core::runtime::*;
use ballance_tas::{compat::TimerState, replay::ObservationDetail, tas::KeyBindings};
use std::collections::BTreeMap;

fn dt(value: f32) -> DeltaTime {
    DeltaTime::from_millis(value).unwrap()
}

fn identity() -> RuntimeIdentity {
    RuntimeIdentity {
        profile: "synthetic-test-only".into(),
        components: vec![ComponentIdentity {
            name: "synthetic".into(),
            revision: "test".into(),
            sha256: "0".repeat(64),
        }],
        assets: BTreeMap::from([("synthetic-scene".into(), "0".repeat(64))]),
        settings: BTreeMap::new(),
        floating_point_environment: "synthetic-rust".into(),
    }
}

fn trace() -> Trace {
    Trace {
        metadata: TraceMetadata {
            schema_version: 2,
            runtime: identity(),
            recording_sha256: "1".repeat(64),
            phase: SamplePhase::PostInput,
            detail: ObservationDetail::BallKinematics,
            input_coverage: InputCoverage::LegacyKeys {
                bindings: KeyBindings::default(),
            },
            includes_events: true,
            includes_timers: false,
        },
        timers: None,
        samples: (0..3)
            .map(|frame| Observation {
                frame,
                phase: SamplePhase::PostInput,
                delta: dt(1000.0 / 264.0),
                ball: Some(BallState {
                    position: [frame as f32, 0.0, 0.0],
                    velocity: [0.0; 3],
                    angular_velocity: Some([0.0; 3]),
                }),
                world: None,
                input: Some(InputState::default()),
                events: vec![],
            })
            .collect(),
    }
}

#[test]
fn comparison_detects_first_frame_and_field_including_signed_zero() {
    let reference = trace();
    let mut actual = reference.clone();
    actual.samples[1].ball.as_mut().unwrap().position[1] = -0.0;
    let report = compare(&reference, &actual, FloatComparison::ExactBits).unwrap();
    assert!(!report.matches);
    assert_eq!(report.differing_frames, 1);
    let difference = report.first_difference.unwrap();
    assert_eq!(difference.frame, 1);
    assert_eq!(
        difference.input_start_ms,
        f64::from(reference.samples[0].delta.millis())
    );
    assert_eq!(difference.field, "ball.position[1]");
    assert!(
        compare(
            &reference,
            &actual,
            FloatComparison::Tolerance {
                absolute: 0.0,
                relative: 0.0
            }
        )
        .unwrap()
        .matches
    );
}

#[test]
fn dump_coverage_does_not_claim_unobserved_mouse_or_keyboard_channels() {
    let reference = trace();
    let mut actual = reference.clone();
    actual.samples[0].input.as_mut().unwrap().mouse.wheel = 1.0;
    actual.samples[0]
        .input
        .as_mut()
        .unwrap()
        .keyboard
        .set(0x1e, true, false);
    assert!(
        compare(&reference, &actual, FloatComparison::ExactBits)
            .unwrap()
            .matches
    );
    let mut reference = reference;
    reference.metadata.input_coverage = InputCoverage::AllDevices;
    actual.metadata.input_coverage = InputCoverage::AllDevices;
    assert!(
        !compare(&reference, &actual, FloatComparison::ExactBits)
            .unwrap()
            .matches
    );
}

#[test]
fn unpinned_trace_is_an_error_and_not_a_passing_baseline() {
    let mut trace = trace();
    trace.metadata.runtime.components[0].sha256.clear();
    assert!(trace.validate().is_err());
    assert!(compare(&trace, &trace, FloatComparison::ExactBits).is_err());
}

#[test]
fn comparison_rejects_missing_frames_wrong_phase_environment_and_nan() {
    let reference = trace();
    let mut actual = reference.clone();
    actual.samples.pop();
    assert_eq!(
        compare(&reference, &actual, FloatComparison::ExactBits)
            .unwrap()
            .first_difference
            .unwrap()
            .frame,
        2
    );
    actual.samples.clear();
    assert!(compare(&reference, &actual, FloatComparison::ExactBits).is_err());
    let mut actual = reference.clone();
    actual.metadata.phase = SamplePhase::PostLogic;
    assert!(compare(&reference, &actual, FloatComparison::ExactBits).is_err());
    let mut actual = reference.clone();
    actual.metadata.runtime.profile = "other-runtime".into();
    assert!(compare(&reference, &actual, FloatComparison::ExactBits).is_err());
    let mut actual = reference.clone();
    actual.samples[0].ball.as_mut().unwrap().velocity[0] = f32::NAN;
    assert!(compare(&reference, &actual, FloatComparison::ExactBits).is_err());
    assert!(actual.to_json().is_err());
    let mut actual = reference.clone();
    actual.samples[1].frame = 2;
    assert!(actual.validate().is_err());
    assert!(
        compare(
            &reference,
            &reference,
            FloatComparison::Tolerance {
                absolute: -1.0,
                relative: 0.0
            }
        )
        .is_err()
    );
}

#[test]
fn timing_inputs_events_and_dynamic_bodies_are_compared() {
    let mut reference = trace();
    reference.metadata.detail = ObservationDetail::ObservableWorld;
    reference.metadata.includes_timers = true;
    reference.timers = Some(vec![
        TimerState {
            sr_api_ms: 4.0,
            sr_accumulated_ms: 4.000000000000001,
            sr_running: true,
            external_elapsed_ms: None
        };
        reference.samples.len()
    ]);
    for sample in &mut reference.samples {
        sample.world = Some(WorldState {
            level: Some(LevelState {
                name: "synthetic".into(),
                phase: Some(LevelPhase::Playing),
                sector: 1,
                score: 999,
                lives: 3,
                ball_entity: Some(1),
                ball_kind: Some("wood".into()),
            }),
            bodies: vec![BodyState {
                id: 1,
                world_matrix: [0.0; 16],
                velocity: [0.0; 3],
                angular_velocity: [0.0; 3],
                physicalized: true,
                sleeping: false,
            }],
            camera: None,
            ball_contacts: Vec::new(),
            ball_impacts: Vec::new(),
        });
    }
    let restored = Trace::from_json(&reference.to_json().unwrap()).unwrap();
    assert!(
        compare(&reference, &restored, FloatComparison::ExactBits)
            .unwrap()
            .matches
    );
    for field in ["body", "timer", "event", "input", "delta"] {
        let mut actual = reference.clone();
        let sample = &mut actual.samples[1];
        match field {
            "body" => sample.world.as_mut().unwrap().bodies[0].velocity[0] = 0.1,
            "timer" => actual.timers.as_mut().unwrap()[1].sr_api_ms = 4.1,
            "event" => sample.events.push(GameEvent {
                name: "finish".into(),
                data: "".into(),
            }),
            "input" => sample.input.as_mut().unwrap().keyboard.set(1, true, false),
            "delta" => sample.delta = dt(8.0),
            _ => unreachable!(),
        }
        let report = compare(&reference, &actual, FloatComparison::ExactBits).unwrap();
        assert!(!report.matches, "{field}");
        assert_eq!(report.first_difference.unwrap().frame, 1);
    }
}

#[test]
fn imports_real_dump_format_but_rejects_incomplete_physics() {
    let metadata = trace().metadata;
    let source = "# synthetic test, not real game evidence\n0 | 3.78787875 | U+SP+- | (1,2,3) | (4,5,6) | 8.77496439 | (0,0,-0)\n\tEVENT: start_level (data: 1)\n";
    let imported = import_ballance_dump(source, metadata.clone()).unwrap();
    let sample = &imported.samples[0];
    assert_eq!(
        sample.delta.millis().to_bits(),
        (1000.0f32 / 264.0).to_bits()
    );
    assert!(sample.input.as_ref().unwrap().keyboard.is_released(0x39));
    assert_eq!(
        sample.ball.as_ref().unwrap().angular_velocity.unwrap()[2].to_bits(),
        (-0.0f32).to_bits()
    );
    assert_eq!(sample.events[0].name, "start_level");
    let roundtrip = Trace::from_json(&imported.to_json().unwrap()).unwrap();
    assert!(
        compare(&imported, &roundtrip, FloatComparison::ExactBits)
            .unwrap()
            .matches
    );
    for bad in [
        "",
        "0 | 4 | IDLE",
        "0 | 4 | IDLE | (1,2) | (0,0,0) | 0",
        "0 | 4 | UNKNOWN+ | (0,0,0) | (0,0,0) | 0",
    ] {
        assert!(import_ballance_dump(bad, metadata.clone()).is_err());
    }
}
