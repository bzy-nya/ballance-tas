//! Caller-side playback policy, hotfix, and flow coverage tests (not original-game parity evidence).
use ballance_core::{
    Simulation, SimulationConfig, input::InputFrame, observation::LevelPhase, physics::DeltaTime,
    resources::ResourcePack,
};
use ballance_tas::{
    compat::{
        BmlCompatibility, advance_to_tas_start, player_hotfix::skip_opening,
        sr_timer::SrTimerVersion,
    },
    replay::{Pacing, play},
};
use std::{ops::ControlFlow, path::Path};
use virtools_runtime::query::Query;
fn resources() -> ResourcePack {
    ResourcePack::decode([(
        "test.nmo".into(),
        include_bytes!("../../fixtures/assets/two-nodes.nmo").to_vec(),
    )])
    .unwrap()
}
fn config() -> SimulationConfig {
    SimulationConfig {
        entry_resource: "test".into(),
        ..Default::default()
    }
}
fn input(ms: f32) -> InputFrame {
    InputFrame {
        delta: DeltaTime::from_millis(ms).unwrap(),
        state: Default::default(),
    }
}
#[test]
fn pacing_preserves_every_observation_and_original_variable_dt() {
    let inputs: Vec<_> = [0.0, 0.5, 1.5, 0.25].into_iter().map(input).collect();
    let mut runs = vec![];
    for pacing in [Pacing::Unlimited, Pacing::RealTime] {
        let mut simulation = Simulation::new(resources(), config()).unwrap();
        let mut observations = vec![];
        let report = play(&mut simulation, inputs.clone(), pacing, |o| {
            observations.push(o.clone());
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(report.processed_frames, 4);
        assert_eq!(report.simulation_ms, 2.25);
        assert_eq!(simulation.next_frame(), 4);
        runs.push(observations);
    }
    assert_eq!(runs[0], runs[1]);
}
#[test]
fn compatibility_construction_consumes_no_frames_and_startup_is_explicit_and_bounded() {
    let plugin = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlusA6300084, 4).unwrap();
    let mut simulation = Simulation::with_hooks(resources(), config(), plugin).unwrap();
    assert_eq!(simulation.next_frame(), 0);
    let inputs: Vec<_> = [1.0, 4.0, 7.0].into_iter().map(input).collect();
    let mut observations = vec![];
    let error = advance_to_tas_start(&mut simulation, inputs.clone(), |o| {
        observations.push(o.clone())
    })
    .unwrap_err();
    assert!(error.0.contains("3 caller-provided startup frames"));
    assert_eq!(simulation.next_frame(), 3);
    assert_eq!(observations.len(), 3);
    for (observed, input) in observations.iter().zip(inputs) {
        assert_eq!(
            observed.delta.millis().to_bits(),
            input.delta.millis().to_bits()
        );
    }
    assert_eq!(simulation.hooks().timer_state().sr_api_ms, 0.0);
    assert!(!simulation.hooks().ready());
    assert_eq!(simulation.step(&input(3.0)).unwrap().frame, 3);
}
#[test]
fn startup_without_explicit_opt_in_rejects_before_consuming_input() {
    let plugin = BmlCompatibility::new(SrTimerVersion::BmlPlusA6300084);
    let mut simulation = Simulation::with_hooks(resources(), config(), plugin).unwrap();
    assert!(
        advance_to_tas_start(&mut simulation, [input(4.0)], |_| panic!(
            "no tick expected"
        ))
        .is_err()
    );
    assert_eq!(simulation.next_frame(), 0);
}

#[test]
fn caller_environment_mounts_actual_database_bytes_and_identity_pins_them() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (resources, config) = ballance_tas::environment::load(&root, b"..").unwrap();
    assert_eq!(
        &*config.system.files.get(b"..\\Database.tdb").unwrap(),
        include_bytes!("../../assets/Database.tdb")
    );
    let simulation = Simulation::new(resources, config).unwrap();
    assert_eq!(
        simulation.identity().settings["guest_file:../database.tdb"],
        "5b59add9a9f8190729d6694f68c9a07b5b1361758b9b9c4bf8f7895743d8f5df"
    );
    assert_eq!(simulation.next_frame(), 0);
}

#[test]
fn player_skip_opening_changes_only_the_two_authored_destinations() {
    let original =
        ResourcePack::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets")).unwrap();
    let mut prepared = original.clone();
    let before = original.original_resource("base").unwrap();
    skip_opening(&mut prepared).unwrap();
    let after = prepared.original_resource("base").unwrap();
    let q = Query::new(&after);
    let root = q.script(b"Default Level").unwrap();
    let node = |name: &[u8]| {
        q.unique(
            q.behavior(root)
                .unwrap()
                .children
                .iter()
                .copied()
                .filter(|id| q.name(*id).unwrap() == name),
            "child",
        )
        .unwrap()
    };
    let sync = node(b"Synch to Screen");
    let loading = node(b"Main Loading");
    let preload = node(b"Preload Sound");
    let end = node(b"Intro Ende");
    assert_eq!(
        q.next(root, q.behavior(sync).unwrap().output_ports[0])
            .unwrap(),
        loading
    );
    assert_eq!(
        q.next(root, q.behavior(preload).unwrap().output_ports[0])
            .unwrap(),
        q.next(root, q.behavior(end).unwrap().output_ports[0])
            .unwrap()
    );
    let changed: Vec<_> = before
        .graph
        .links
        .iter()
        .filter(|(id, link)| **link != after.graph.links[id])
        .collect();
    assert_eq!(changed.len(), 2);
    for (id, link) in changed {
        let next = &after.graph.links[id];
        assert_eq!(link.source_port, next.source_port);
        assert_eq!(link.initial_delay, next.initial_delay);
        assert_eq!(link.current_delay, next.current_delay);
    }
    assert_eq!(before.graph.behaviors, after.graph.behaviors);
    assert_eq!(
        before.graph,
        original.original_resource("base").unwrap().graph
    );
}

#[test]
fn recorded_inputs_can_run_to_an_authored_terminal_event() {
    // A flow regression, not an acceptance claim for this recording: reaching
    // a real checkpoint/finish OR the authored game-over is a completed path.
    let (pack, config) = ballance_tas::environment::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets"),
        b"..",
    )
    .unwrap();
    let mut s = Simulation::with_hooks(
        pack,
        config,
        BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlusA6300084, 4).unwrap(),
    )
    .unwrap();
    let frame = InputFrame {
        delta: DeltaTime::from_hz(264.0).unwrap(),
        state: Default::default(),
    };
    for _ in 0..6000 {
        s.step(&frame).unwrap();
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
