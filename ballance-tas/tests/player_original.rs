//! The GUI player's startup and scheduling must preserve original TAS states.
use ballance_tas::{player::Player, tas::Recording};
use std::{path::Path, time::Duration};
mod support;

#[test]
fn sr04_and_sr10_start_only_the_placed_flame_emitters() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let (pack, config) = ballance_tas::environment::load(&root.join("assets"), b"..").unwrap();
    for (level, bytes) in [
        (
            4,
            include_bytes!("../../fixtures/tas/SR04_315944aed766.tas").as_slice(),
        ),
        (
            10,
            include_bytes!("../../fixtures/tas/SR10_911644d21ff8.tas").as_slice(),
        ),
    ] {
        let mut player = Player::new(pack.clone(), config.clone())
            .with_replay_skip_opening()
            .unwrap();
        player.level = level;
        player.movie = Some(Recording::decode(bytes).unwrap());
        player.seek(1100).unwrap();
        while player.starting || player.seek_target.is_some() {
            player.update(11.25, &Default::default(), Duration::from_secs(1));
            assert!(player.error.is_none(), "{:?}", player.error);
        }
        let sim = player.simulation.as_ref().unwrap();
        let shared = sim.runtime_state().scene();
        let scene = shared.borrow();
        let active_flames: Vec<_> = scene
            .emitters
            .values()
            .filter(|e| e.visible && !e.particles.is_empty())
            .map(|e| scene.object(e.owner).unwrap().resource.as_str())
            .filter(|resource| resource.contains("Flames"))
            .collect();
        assert_eq!(active_flames, ["PS_FourFlames"; 4], "level {level}");
        let copied_checkpoint = scene
            .resources
            .keys()
            .find(|key| key.starts_with("PC_TwoFlames#copy"))
            .unwrap();
        for object in scene
            .objects()
            .filter(|o| &o.resource == copied_checkpoint && o.class == 8)
        {
            if object.name.starts_with(b"PC_TwoFlames_SmallFlame") {
                assert_eq!(
                    object.activity & 8,
                    0,
                    "the copied checkpoint template's flame script must remain inactive"
                );
            }
        }
        assert!(player.observation().unwrap().ball.is_some());
    }
}

#[test]
fn gui_player_matches_original_sr04_through_input_8652() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let reference = support::reference_json("trajectory.json");
    let (pack, config) = ballance_tas::environment::load(&root.join("assets"), b"..").unwrap();
    let original_base = pack.original_resource("base").unwrap();
    let mut player = Player::new(pack, config)
        .with_replay_skip_opening()
        .unwrap();
    player.level = 4;
    player.movie = Some(
        Recording::decode(include_bytes!("../../fixtures/tas/SR04_315944aed766.tas")).unwrap(),
    );
    player.restart(false).unwrap();
    while player.starting {
        player.update(11.25, &Default::default(), Duration::from_secs(1));
        assert!(player.error.is_none(), "{:?}", player.error);
    }
    assert_eq!(player.cursor, 0);
    let startup_frames = player.startup_frames;
    assert!(startup_frames > 0);
    let preparation = "resource_preparations:base.cmo";
    let identity = player.simulation.as_ref().unwrap().identity();
    assert!(identity.settings[preparation].contains("SkipOpening"));

    for index in 0..=8652 {
        player.step_once().unwrap();
        player.update(0., &Default::default(), Duration::from_secs(1));
        assert!(player.error.is_none(), "{:?}", player.error);
        assert_eq!(player.cursor, index + 1);
        let observation = player.observation().unwrap();
        if index < 907 {
            assert!(
                observation.ball.is_none(),
                "premature ball at input {index}"
            );
            continue;
        }
        let ball = observation.ball.as_ref().expect("original ball is present");
        for (field, actual) in [("position", ball.position), ("velocity", ball.velocity)] {
            let expected: [f64; 3] =
                serde_json::from_value(reference["frames"][index + 1][field].clone()).unwrap();
            assert_eq!(
                actual.map(|v| f64::from(v).to_bits()),
                expected.map(f64::to_bits),
                "GUI player, input {index}, {field}"
            );
        }
    }
    // A backwards seek reconstructs the same startup, rather than running the
    // intro or applying its graph transformation again on a mutated pack.
    player.seek(908).unwrap();
    while player.starting || player.seek_target.is_some() {
        player.update(0., &Default::default(), Duration::from_secs(1));
        assert!(player.error.is_none(), "{:?}", player.error);
    }
    assert_eq!(player.startup_frames, startup_frames);
    let expected: [f64; 3] =
        serde_json::from_value(reference["frames"][908]["position"].clone()).unwrap();
    assert_eq!(
        player
            .observation()
            .unwrap()
            .ball
            .as_ref()
            .unwrap()
            .position
            .map(f64::from),
        expected
    );
    assert_eq!(
        player.pack.original_resource("base").unwrap().graph,
        original_base.graph
    );
}
