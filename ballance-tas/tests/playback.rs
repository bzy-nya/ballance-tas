//! Caller-side policy tests using synthetic resources, not game trajectories.
use ballance_core::{
    Simulation, SimulationConfig, input::InputFrame, physics::DeltaTime, resources::ResourcePack,
};
use ballance_tas::{
    compat::{BmlCompatibility, advance_to_tas_start, sr_timer::SrTimerVersion},
    replay::{Pacing, play},
};
use std::ops::ControlFlow;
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
