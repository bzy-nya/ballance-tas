//! Exercise the GUI's actual Player transport against an original-game oracle.
use ballance_tas::{
    player::Player,
    tas::Recording,
    world_reference::{read_json_member, reference_pack_path},
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

fn reference_pack(pack: &str) -> Option<PathBuf> {
    let default_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/reference");
    let path = reference_pack_path(&default_dir, pack);
    if path.is_file() {
        return Some(path);
    }
    if std::env::var_os("BALLANCE_REQUIRE_REFERENCE_PACKS")
        .is_some_and(|v| !v.is_empty() && v != "0")
    {
        panic!("missing required reference pack: {}", path.display());
    }
    eprintln!("skipping test: missing reference pack {}", path.display());
    None
}

fn assert_bits(actual: &Value, expected: &Value, context: &str) {
    match actual {
        Value::Array(values) => {
            let expected = expected.as_array().expect(context);
            assert_eq!(values.len(), expected.len(), "{context}");
            for (a, b) in values.iter().zip(expected) {
                assert_bits(a, b, context);
            }
        }
        _ => assert_eq!(
            actual.as_f64().expect(context).to_bits(),
            expected.as_f64().expect(context).to_bits(),
            "{context}: {actual} != {expected}"
        ),
    }
}

fn assert_player(player: &Player, cores: &BTreeMap<usize, &Value>, gui: &Value) {
    let index = player.cursor - 1;
    let observation = player.observation().unwrap();
    let body = observation
        .world
        .as_ref()
        .and_then(|w| w.level.as_ref())
        .and_then(|level| level.ball_entity)
        .and_then(|id| {
            player
                .simulation
                .as_ref()
                .unwrap()
                .physics_world()
                .body(id)
                .ok()
        });
    let Some(expected) = cores.get(&index) else {
        assert!(
            body.is_none(),
            "unexpected physical player at input {index}"
        );
        return;
    };
    let body = body.unwrap_or_else(|| panic!("missing physical player at input {index}"));
    let actual = serde_json::to_value(body.integration_state()).unwrap();
    for (field, value) in actual.as_object().unwrap() {
        assert_bits(
            value,
            &expected[field],
            &format!("Player input {index}, core.{field}"),
        );
    }
    let ball = observation.ball.as_ref().unwrap();
    for (field, value) in [("position", ball.position), ("velocity", ball.velocity)] {
        assert_bits(
            &serde_json::json!(value.map(f64::from)),
            &gui["frames"][index + 1][field],
            &format!("Player input {index}, {field}"),
        );
    }
}

fn finish_seek(player: &mut Player) {
    for _ in 0..2000 {
        player.update(0., &Default::default(), Duration::from_millis(30));
        assert!(player.error.is_none(), "{:?}", player.error);
        if !player.starting && player.seek_target.is_none() {
            return;
        }
    }
    panic!("Player did not finish startup/seek");
}

#[test]
fn player_matches_original_hs01_with_variable_startup_timing_and_reconstructs_seeks() {
    const PACK: &str = "HS01_37c3b04d633b-env-A.reference.tar.gz";
    let Some(pack_path) = reference_pack(PACK) else {
        return;
    };
    let gui = read_json_member(&pack_path, "trajectory.json").unwrap();
    let core_data = read_json_member(&pack_path, "cores.json").unwrap();
    let cores = core_data["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["input_index"].as_u64().unwrap() as usize, row))
        .collect::<BTreeMap<_, _>>();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let (pack, config) = ballance_tas::environment::load(&root.join("assets"), b"..").unwrap();
    for resource in pack.entries() {
        assert_eq!(gui["resources"][&resource.path], resource.sha256);
    }
    let recording = include_bytes!("../../fixtures/tas/HS01_37c3b04d633b.tas");
    use sha2::{Digest, Sha256};
    assert_eq!(
        gui["recording"]["sha256"],
        format!("{:x}", Sha256::digest(recording))
    );
    let movie = Recording::decode(recording).unwrap();
    let deltas = movie
        .frames()
        .iter()
        .take(8567)
        .map(|f| f.delta.millis())
        .collect::<Vec<_>>();
    let mut player = Player::new(pack, config)
        .with_replay_skip_opening()
        .unwrap();
    player.movie = Some(movie);
    player.seek(0).unwrap();
    for host_ms in [4.25, 7.5, 14.75].into_iter().cycle().take(2000) {
        if !player.starting {
            break;
        }
        player.update(host_ms, &Default::default(), Duration::from_secs(1));
        assert!(player.error.is_none(), "{:?}", player.error);
    }
    assert!(!player.starting);
    assert_eq!(player.cursor, 0);
    player.playing = true;
    for (index, delta) in deltas.into_iter().enumerate() {
        assert!(delta > 0.);
        player.update(
            f64::from(delta),
            &Default::default(),
            Duration::from_secs(1),
        );
        assert!(player.error.is_none(), "{:?}", player.error);
        assert_eq!(player.cursor, index + 1);
        assert_player(&player, &cores, &gui);
    }
    let last = player.observation().cloned();
    player.seek(4000).unwrap();
    finish_seek(&mut player);
    assert_eq!(player.cursor, 4000);
    assert_player(&player, &cores, &gui);
    player.seek(8567).unwrap();
    finish_seek(&mut player);
    assert_eq!(player.cursor, 8567);
    assert_player(&player, &cores, &gui);
    assert_eq!(player.observation(), last.as_ref());
}

#[test]
fn live_startup_reuses_observed_deltas_when_seeking_back() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (pack, config) = ballance_tas::environment::load(&root, b"..").unwrap();
    let mut player = Player::new(pack, config)
        .with_replay_skip_opening()
        .unwrap();
    player.movie = Some(
        Recording::decode(include_bytes!("../../fixtures/tas/HS01_37c3b04d633b.tas")).unwrap(),
    );
    player.seek(10).unwrap();
    let mut supplied = 0;
    while player.starting {
        let host_ms = if supplied % 2 == 0 { 12.5 } else { 19.75 };
        player.update(host_ms, &Default::default(), Duration::from_secs(1));
        assert!(player.error.is_none(), "{:?}", player.error);
        supplied += 1;
        assert!(supplied < 1000, "TASSupport did not reach the anchor");
    }
    finish_seek(&mut player);
    let startup_frames = player.startup_frames;
    let expected = player.observation().cloned();
    assert_eq!(startup_frames, supplied);
    assert_eq!(player.cursor, 10);

    player.seek(0).unwrap();
    // No host time is needed to reconstruct previously executed startup ticks.
    finish_seek(&mut player);
    assert_eq!(player.startup_frames, startup_frames);
    assert_eq!(player.cursor, 0);
    player.seek(10).unwrap();
    finish_seek(&mut player);
    assert_eq!(player.observation(), expected.as_ref());
}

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
    const PACK: &str = "SR04_315944aed766-env-A.reference.tar.gz";
    let Some(pack_path) = reference_pack(PACK) else {
        return;
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let reference = read_json_member(&pack_path, "trajectory.json").unwrap();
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
