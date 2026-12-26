//! Synthetic interface tests. Never use these fixtures as game parity evidence.

use ballance_core::input::*;
use ballance_core::physics::DeltaTime;
use ballance_tas::compat::sr_timer::*;
use ballance_tas::tas::*;

fn dt(value: f32) -> DeltaTime {
    DeltaTime::from_millis(value).unwrap()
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
    assert!(!legacy[1].state.keyboard.is_held(0x1c));
    let r3: Vec<_> = movie
        .inputs(bindings, KeyboardSemantics::TasSupportR3HeldOnly)
        .collect();
    assert!(r3[1].state.keyboard.is_held(0x11));
    assert!(r3[1].state.keyboard.is_held(0x1c));
    assert!(!r3[1].state.keyboard.is_released(0x1c));
    assert!(!r3[1].state.keyboard.is_held(0x39));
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
