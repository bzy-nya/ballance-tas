//! Synthetic interface tests. Never use these fixtures as game parity evidence.

use ballance_core::backend::*;
use ballance_core::input::*;
use ballance_core::observation::*;
use ballance_core::runtime::*;
use ballance_core::utility::DeltaTime;
use ballance_core::{Error, Result};
use ballance_tas::compat::sr_timer::*;
use ballance_tas::replay::*;
use ballance_tas::tas::*;
use std::collections::BTreeMap;
use std::ops::ControlFlow;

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

#[test]
fn rejects_bad_time_and_invalid_serialized_time() {
    for value in [f32::NAN, f32::INFINITY, -1.0] {
        assert!(DeltaTime::from_millis(value).is_err());
    }
    for hz in [0.0, -1.0, f32::INFINITY] {
        assert!(DeltaTime::from_hz(hz).is_err());
    }
    assert!(serde_json::from_str::<DeltaTime>("-1.0").is_err());
    assert_eq!(dt(-0.0).millis().to_bits(), (-0.0f32).to_bits());
}

#[test]
fn input_devices_roundtrip_and_reject_nonfinite_or_duplicate_devices() {
    let mut input = InputState::default();
    input.mouse.absolute_position = Some([100.0, 200.0]);
    input.mouse.relative_motion = [1.0, -2.0];
    input.joysticks.push(JoystickState {
        device: 0,
        axes: [0.1; 6],
        sliders: [-0.5, 0.5],
        buttons: vec![
            ButtonState {
                held: true,
                released: true
            };
            64
        ],
        pov: Some(90.0),
    });
    input.validate().unwrap();
    let restored: InputState =
        serde_json::from_slice(&serde_json::to_vec(&input).unwrap()).unwrap();
    assert_eq!(input, restored);
    input.joysticks.push(input.joysticks[0].clone());
    assert!(input.validate().is_err());
    input.joysticks.pop();
    input.joysticks[0].pov = Some(f32::NAN);
    assert!(input.validate().is_err());
}

#[test]
fn movie_roundtrip_preserves_reserved_bits_and_rejects_corruption() {
    let movie = Recording::new(vec![TasFrame {
        delta: dt(7.5757575),
        keys: Buttons(u32::MAX),
    }])
    .unwrap();
    let bytes = movie.encode().unwrap();
    let result = Recording::decode(&bytes).unwrap();
    assert_eq!(result.frames()[0].keys.0, u32::MAX);
    assert_eq!(
        result.frames()[0].delta.millis().to_bits(),
        movie.frames()[0].delta.millis().to_bits()
    );
    let mut trailing = bytes.clone();
    trailing.push(1);
    assert!(Recording::decode(&trailing).is_err());
    assert!(Recording::decode(&bytes[..bytes.len() - 1]).is_err());
    let mut corrupt = bytes.clone();
    *corrupt.last_mut().unwrap() ^= 1;
    assert!(Recording::decode(&corrupt).is_err());
    assert!(Recording::decode(&[0xff; 4]).is_err());
    assert!(Recording::decode(&[]).is_err());
    assert!(Recording::new(vec![]).is_err());
}

#[test]
fn input_lookahead_and_legacy_enter_are_versioned() {
    let keys = Buttons(Button::Up as u32 | Button::Enter as u32);
    let movie = Recording::new(vec![
        TasFrame {
            delta: dt(4.0),
            keys
        };
        2
    ])
    .unwrap();
    let bindings = KeyBindings {
        movement: [0x11, 0x1f, 0x1e, 0x20, 0x2a, 0x39],
    };
    let modern: Vec<_> = movie
        .inputs(bindings, KeyboardSemantics::LookAheadRelease)
        .collect();
    assert!(modern[0].state.keyboard.is_held(0x11));
    assert!(!modern[0].state.keyboard.is_released(0x11));
    assert!(modern[1].state.keyboard.is_released(0x11));
    assert!(!modern[1].state.keyboard.is_held(0x1c)); // Enter is not injected.
    let legacy: Vec<_> = movie
        .inputs(bindings, KeyboardSemantics::LegacyHeldOnly)
        .collect();
    assert!(!legacy[1].state.keyboard.is_released(0x11));
}

#[test]
fn sr_callbacks_preserve_historical_reset_and_last_event_wins() {
    let mut old = SrTimer::new(SrTimerVersion::BmlPlus034);
    let mut new = SrTimer::new(SrTimerVersion::BmlPlusA6300084);
    for timer in [&mut old, &mut new] {
        timer.on_hud_process(dt(4.0));
        assert_eq!(timer.api_millis(), 0.0);
        timer.event(TimerEvent::CounterActive);
        timer.on_hud_process(dt(4.0));
        assert_eq!(timer.api_millis(), 4.0);
        timer.event(TimerEvent::CounterInactive);
        timer.on_hud_process(dt(4.0));
        assert_eq!(timer.api_millis(), 4.0);
        timer.event(TimerEvent::UnpauseLevel); // Do not implement an invented AND gate.
        timer.on_hud_process(dt(4.0));
        assert_eq!(timer.api_millis(), 8.0);
        timer.event(TimerEvent::LevelStart);
        assert_eq!(timer.api_millis(), 0.0);
    }
    assert!(old.is_running());
    assert!(!new.is_running());

    for timer in [&mut old, &mut new] {
        timer.event(TimerEvent::CounterActive);
        for _ in 0..10 {
            timer.on_hud_process(dt(0.1));
        }
    }
    assert_eq!(old.api_millis().to_bits(), 0x3f80_0001);
    assert_eq!(new.api_millis().to_bits(), 0x3f80_0000);
    assert_eq!(new.accumulated_millis(), 1.000_000_014_901_161_2);
}

/// A spy for scheduler tests, not a physics implementation.
struct InputSpy {
    identity: RuntimeIdentity,
    inputs: Vec<(u64, InputFrame)>,
    fail: bool,
}
impl Backend for InputSpy {
    fn identity(&self) -> &RuntimeIdentity {
        &self.identity
    }
    fn reset(&mut self, _: &ResetRequest) -> Result<()> {
        self.inputs.clear();
        self.fail = false;
        Ok(())
    }
    fn step(&mut self, request: StepRequest<'_>) -> Result<StepOutput> {
        self.inputs.push((request.frame, request.input.clone()));
        if self.fail {
            return Err(Error("synthetic failure".into()));
        }
        Ok(StepOutput {
            status: RunStatus::Running,
            observation: None,
            events: vec![],
        })
    }
}

fn session() -> Session<InputSpy> {
    let mut session = Session::new(InputSpy {
        identity: identity(),
        inputs: vec![],
        fail: false,
    });
    session
        .reset(&ResetRequest {
            level: "synthetic".into(),
            mode: ResetMode::FreshRuntime,
        })
        .unwrap();
    session
}

#[test]
fn realtime_and_unlimited_deliver_identical_variable_duration_input_sequences() {
    let mut inputs = vec![];
    for (index, delta) in [1.0, 2.0, 0.5].into_iter().enumerate() {
        let mut state = InputState::default();
        state.keyboard.set(index as u8, true, false);
        inputs.push(InputFrame {
            delta: dt(delta),
            state,
        });
    }
    let mut a = session();
    let mut b = session();
    let slow = a
        .replay(inputs.clone(), Pacing::RealTime, None, |_| {
            ControlFlow::Continue(())
        })
        .unwrap();
    let fast = b
        .replay(inputs, Pacing::Unlimited, None, |_| {
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(a.backend().inputs, b.backend().inputs);
    assert_eq!(slow.simulation_ms, 3.5);
    assert_eq!(fast.simulation_ms, 3.5);
    assert_eq!(slow.processed_frames, 3);
    assert_eq!(fast.processed_frames, 3);
}

#[test]
fn cancellation_continues_at_next_frame_and_capture_failures_require_reset() {
    let input = InputFrame {
        delta: dt(1.0),
        state: InputState::default(),
    };
    let mut session = session();
    let report = session
        .replay(vec![input.clone(); 10], Pacing::Unlimited, None, |_| {
            ControlFlow::Break(())
        })
        .unwrap();
    assert!(report.interrupted);
    assert_eq!(session.next_frame(), 1);
    session.step(&input, None, None).unwrap();
    assert_eq!(session.next_frame(), 2);
    let capture = Capture {
        phase: SamplePhase::PostInput,
        detail: ObservationDetail::BallKinematics,
    };
    assert!(session.step(&input, Some(capture), None).is_err());
    assert!(session.step(&input, None, None).is_err());
    session
        .reset(&ResetRequest {
            level: "synthetic".into(),
            mode: ResetMode::FreshRuntime,
        })
        .unwrap();
    assert_eq!(session.next_frame(), 0);
    session.step(&input, None, None).unwrap();
}
