//! Main Session path, real installed resources and device inputs. These tests
//! prove flow coverage, independently of original-game trajectory parity.
use ballance_core::{
    Simulation, SimulationConfig, input::InputFrame, observation::LevelPhase,
    resources::ResourcePack, utility::DeltaTime,
};
use ballance_tas::compat::{BmlCompatibility, sr_timer::SrTimerVersion};
use std::{path::Path, sync::OnceLock};
fn environment() -> (ResourcePack, SimulationConfig) {
    static ENV: OnceLock<(ResourcePack, SimulationConfig)> = OnceLock::new();
    ENV.get_or_init(|| {
        ballance_tas::environment::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets"),
            b"..",
        )
        .unwrap()
    })
    .clone()
}

#[test]
fn recorded_inputs_can_run_to_an_authored_terminal_event() {
    // A flow regression, not an acceptance claim for this recording: reaching
    // a real checkpoint/finish OR the authored game-over is a completed path.
    let (pack, config) = environment();
    let mut s = Simulation::with_hooks(
        pack,
        config,
        BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlusA6300084, 4).unwrap(),
    )
    .unwrap();
    let input = InputFrame {
        delta: DeltaTime::from_hz(264.0).unwrap(),
        state: Default::default(),
    };
    for _ in 0..6000 {
        s.step(&input).unwrap();
        if s.hooks().ready() {
            break;
        }
    }
    assert!(s.hooks().ready());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/tas/SR04_315944aed766.tas");
    let movie = ballance_tas::tas::Recording::decode(&std::fs::read(path).unwrap()).unwrap();
    let mut completed = false;
    let mut played = false;
    let mut inactive = false;
    let mut births = 0;
    for input in movie.inputs(
        Default::default(),
        ballance_tas::tas::KeyboardSemantics::LookAheadRelease,
    ) {
        s.step(&input)
            .map(|_| ())
            .unwrap_or_else(|e| panic!("frame {}: {e}", s.next_frame()));
        let o = s.observation().unwrap();
        played |= o.ball.is_some();
        for event in &o.events {
            match event.name.as_str() {
                "OnCounterActive" => births += 1,
                "OnCounterInactive" => inactive = true,
                "OnPostCheckpointReached" | "OnLevelFinish" | "OnGameOver" => completed = true,
                _ => (),
            }
        }
        if completed {
            break;
        }
    }
    assert!(played);
    assert!(
        completed,
        "recording exhausted without an authored terminal event"
    );
    if s.hooks().phase() == Some(LevelPhase::Dead) {
        assert!(inactive);
        assert!(births > 1, "death path must respawn before game-over");
    }
}
