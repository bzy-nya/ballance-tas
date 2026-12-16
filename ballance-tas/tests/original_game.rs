//! The oracle is a captured original game process, independent of rebuilt IVP.
use ballance_core::{
    Simulation,
    input::InputFrame,
    runtime::GameplayRuntime,
    simulation::{ExtraRewardMode, ParticleMode},
    tas_support::BmlCompatibility,
};
use ballance_tas::{
    compat::player_hotfix,
    tas::{KeyBindings, Recording},
    world_reference::{read_json_member, reference_pack_path},
};
use std::path::{Path, PathBuf};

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

fn reference_json(pack: &str, name: &str) -> Option<serde_json::Value> {
    let path = reference_pack(pack)?;
    Some(
        read_json_member(&path, name)
            .unwrap_or_else(|e| panic!("failed reading {name} from {}: {e}", path.display())),
    )
}

fn assert_numeric_bits(actual: &serde_json::Value, expected: &serde_json::Value, context: &str) {
    if let Some(values) = actual.as_array() {
        let expected = expected.as_array().expect(context);
        assert_eq!(values.len(), expected.len(), "{context}");
        for (index, (a, b)) in values.iter().zip(expected).enumerate() {
            assert_numeric_bits(a, b, &format!("{context}[{index}]"));
        }
    } else {
        assert_eq!(
            actual.as_f64().expect(context).to_bits(),
            expected.as_f64().expect(context).to_bits(),
            "{context}: {actual} != {expected}"
        );
    }
}

#[test]
fn original_reference_pack_covers_the_complete_world_run() {
    let Some(manifest) =
        reference_json("SR04_315944aed766-env-A.reference.tar.gz", "manifest.json")
    else {
        return;
    };
    assert_eq!(manifest["schema"], "ballance-original-reference-pack-v1");
    assert_eq!(manifest["complete_world"], true);
    assert_eq!(manifest["same_gui_trajectory_as_prior_full_run"], true);
    let audit = &manifest["audit"];
    assert_eq!(audit["complete"], true);
    assert_eq!(audit["display_frames"], 33_750);
    assert_eq!(audit["display_frames_contiguous"], true);
    assert!(audit["process_frames"].as_u64().unwrap() >= 33_750);
    assert!(audit["peak_physical_objects"].as_u64().unwrap() > 1);
    assert!(audit["peak_contact_synapses"].as_u64().unwrap() > 0);
    assert_eq!(audit["callbacks"]["PostCheckpointReached"], 4);
    assert_eq!(audit["callbacks"]["LevelFinish"], 1);
    assert!(audit["errors"].as_array().unwrap().is_empty());
}

fn assert_original_prefix(
    pack: &str,
    recording: &[u8],
    level: u8,
    last_input: usize,
) -> Option<(Vec<usize>, Option<usize>)> {
    assert_original_prefix_with_runtime(
        pack,
        recording,
        level,
        last_input,
        (
            GameplayRuntime::Virtools,
            ParticleMode::Full,
            ExtraRewardMode::Simulate,
        ),
        ballance_tas::replay::startup_inputs().take(20_000),
        |_| {},
    )
}

fn assert_original_prefix_with_runtime(
    pack: &str,
    recording: &[u8],
    level: u8,
    last_input: usize,
    (runtime, particle_mode, extra_rewards): (GameplayRuntime, ParticleMode, ExtraRewardMode),
    startup_inputs: impl IntoIterator<Item = InputFrame>,
    mut sample: impl FnMut(&Simulation<BmlCompatibility>),
) -> Option<(Vec<usize>, Option<usize>)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let pack_path = reference_pack(pack)?;
    let reference = read_json_member(&pack_path, "trajectory.json").unwrap();
    use sha2::{Digest, Sha256};
    assert_eq!(
        reference["recording"]["sha256"],
        format!("{:x}", Sha256::digest(recording))
    );
    let load = if runtime == GameplayRuntime::Rules && particle_mode == ParticleMode::Skip {
        ballance_tas::environment::load_for_headless_runtime
    } else {
        ballance_tas::environment::load_for_runtime
    };
    let (mut resources, mut config) = load(&root.join("assets"), b"..", level, runtime).unwrap();
    config.particles = particle_mode;
    config.extra_rewards = extra_rewards;
    let native_archive = runtime == GameplayRuntime::Rules;
    assert_eq!(resources.native_sha256().is_some(), native_archive);
    if runtime == GameplayRuntime::Virtools {
        let manifest = read_json_member(&pack_path, "manifest.json").unwrap();
        ballance_tas::environment::apply_reference_environment(
            &mut resources,
            &mut config,
            manifest["environment"].as_str(),
        )
        .unwrap();
    }
    if native_archive {
        for resource in resources.entries() {
            assert!(resource.native().is_ok());
            assert!(resource.original().is_err());
        }
    }
    for resource in resources.entries() {
        assert_eq!(
            reference["resources"][&resource.path], resource.sha256,
            "original-game reference resource changed: {}",
            resource.path
        );
    }
    player_hotfix::skip_opening(&mut resources).unwrap();
    let hooks = ballance_tas::compat::BmlCompatibility::with_tas_startup(
        ballance_tas::compat::sr_timer::SrTimerVersion::BmlPlus034,
        level,
    )
    .unwrap()
    .with_gameplay_runtime(runtime)
    .unwrap();
    let mut simulation = Simulation::with_hooks(resources, config, hooks).unwrap();
    assert_eq!(
        simulation.gameplay_runtime_stats().is_some(),
        runtime != GameplayRuntime::Virtools
    );
    ballance_tas::compat::advance_to_tas_start(&mut simulation, startup_inputs, |_| {})
        .unwrap_or_else(|error| panic!("{runtime:?} / {particle_mode:?}: {error}"));
    let movie = Recording::decode(recording).unwrap();
    let cores = read_json_member(&pack_path, "cores.json").unwrap();
    let cores: std::collections::BTreeMap<_, _> = cores["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["input_index"].as_u64().unwrap() as usize, r.clone()))
        .collect();
    let mut compared = 0;
    let samples = reference["frames"].as_array().unwrap();
    let last_sampled_input = samples.len() - 2;
    let mut checkpoint_frames = Vec::new();
    let mut finish_frame = None;
    // This test runs the real Rust physics world, never an external driver.
    // Physical-player absence during loading or a material change is part of
    // the oracle too; the replay range is an explicit caller-side limit.
    for (index, input) in movie
        .inputs(
            KeyBindings::default(),
            ballance_tas::tas::KeyboardSemantics::LegacyHeldOnly,
        )
        .take(last_input + 1)
        .enumerate()
    {
        let observation = simulation.step(&input).unwrap().clone();
        sample(&simulation);
        assert!(
            !observation
                .events
                .iter()
                .any(|event| event.name == "OnGameOver")
        );
        if observation
            .events
            .iter()
            .any(|event| event.name == "OnPostCheckpointReached")
        {
            checkpoint_frames.push(index);
        }
        if observation
            .events
            .iter()
            .any(|event| event.name == "OnLevelFinish")
        {
            assert!(finish_frame.replace(index).is_none());
        }
        // The terminal script can run at the next cursor without a new
        // original physics or GUI sample.
        if index > last_sampled_input {
            assert_eq!(index, last_input);
            assert_eq!(finish_frame, Some(index));
            break;
        }
        let core = observation
            .world
            .as_ref()
            .and_then(|w| w.level.as_ref())
            .and_then(|level| level.ball_entity)
            .and_then(|id| simulation.physics_world().body(id).ok());
        let Some(expected_core) = cores.get(&index) else {
            assert!(
                core.is_none(),
                "unexpected physical player at input {index}"
            );
            continue;
        };
        let core = core.unwrap_or_else(|| panic!("missing physical player at input {index}"));
        let ball = observation.ball.as_ref().expect("original ball is present");
        let expected = &samples[index + 1];
        for (key, actual) in [("position", ball.position), ("velocity", ball.velocity)] {
            let expected: [f64; 3] = serde_json::from_value(expected[key].clone()).unwrap();
            assert_eq!(
                actual.map(|v| f64::from(v).to_bits()),
                expected.map(f64::to_bits),
                "original game, input {index}, {key}"
            );
        }
        let state = core.integration_state();
        let actual = serde_json::to_value(state).unwrap();
        {
            let expected = expected_core;
            for (key, value) in actual.as_object().unwrap() {
                assert_numeric_bits(
                    value,
                    &expected[key],
                    &format!("original core, input {index}, {key}"),
                );
            }
        }
        let angular: [f64; 3] =
            serde_json::from_value(expected["angular_velocity_core"].clone()).unwrap();
        let observed = std::array::from_fn(|axis| {
            f64::from(state.angular_velocity_core[axis] + state.angular_velocity_change_core[axis])
        });
        assert_eq!(
            observed.map(f64::to_bits),
            angular.map(f64::to_bits),
            "original angular velocity, input {index}"
        );
        compared += 1;
    }
    assert_eq!(
        compared,
        cores.range(..=last_input.min(last_sampled_input)).count()
    );
    if runtime == GameplayRuntime::Rules {
        let identity = &simulation.identity().settings;
        assert_eq!(identity["control_flow"], "native");
        assert_eq!(identity["scheduler"], "state_machines");
        assert_eq!(
            identity.get("sound_effects").map(String::as_str),
            (particle_mode == ParticleMode::Skip).then_some("skip")
        );
        assert_eq!(
            identity.get("wave_audio").map(String::as_str),
            (particle_mode == ParticleMode::Skip).then_some("skip")
        );
        assert_eq!(
            identity.get("sound_manager").map(String::as_str),
            (particle_mode == ParticleMode::Skip).then_some("skip")
        );
        assert_eq!(
            identity.get("visual_scripts").map(String::as_str),
            (particle_mode == ParticleMode::Skip).then_some("skip")
        );
        assert!(identity.contains_key("native_scene_sha256"));
        if finish_frame.is_some() {
            assert_eq!(simulation.hooks().checkpoints(), 3);
        }
        let session = simulation.runtime_state();
        let scene = session.scene();
        let scene = scene.borrow();
        // BML allocates these locals when binding the ball fade. Their allocation
        // order also determines dispatch order for equal-priority mechanism owners.
        for name in [b"Time".as_slice(), b"Reset", b"False"] {
            assert!(scene.objects().any(|o| o.resource == "Gameplay"
                && o.local == u32::MAX
                && o.class == 45
                && o.name == name));
        }
        // BML creates presentation-only copies in the scene without executors.
        let scripted_instances: std::collections::BTreeSet<_> = scene
            .objects()
            .filter(|object| {
                object.class == 8
                    && scene.resources[&object.resource]
                        .source
                        .operands(object.local)
                        .is_some()
            })
            .map(|object| &object.resource)
            .collect();
        for instance in scripted_instances {
            session
                .executor(instance)
                .unwrap_or_else(|error| panic!("{instance}: {error}"));
        }
        let stats = simulation.gameplay_runtime_stats().unwrap();
        assert!(stats.key_polls > 0 && stats.delay_polls > 0 && stats.proximity_samples > 0);
        if level == 1 && finish_frame.is_some() {
            assert!(stats.depth_scan_polls > 0 && stats.ball_scan_polls > 0);
            assert!(stats.bound_key_polls > 0);
        }
    }
    Some((checkpoint_frames, finish_frame))
}

#[test]
fn rust_sr04_matches_original_prefix_and_reaches_the_first_checkpoint() {
    let Some((checkpoints, _)) = assert_original_prefix(
        "SR04_315944aed766-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/SR04_315944aed766.tas"),
        4,
        12046,
    ) else {
        return;
    };
    assert_eq!(checkpoints, [10217]);
}

#[test]
fn rust_hs01_matches_original_static_edges_and_collision_retries() {
    for (pack, recording) in [
        (
            "HS01_37c3b04d633b-env-A.reference.tar.gz",
            include_bytes!("../../fixtures/tas/HS01_37c3b04d633b.tas").as_slice(),
        ),
        (
            "HS01_fabfcbf78bb8-env-A.reference.tar.gz",
            include_bytes!("../../fixtures/tas/HS01_fabfcbf78bb8.tas").as_slice(),
        ),
    ] {
        let _ = assert_original_prefix(pack, recording, 1, 2999);
    }
}

#[test]
fn rust_hs01_matches_original_impacts_pause_resume_and_rail_feature_walks() {
    let Some((checkpoints, _)) = assert_original_prefix(
        "HS01_37c3b04d633b-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/HS01_37c3b04d633b.tas"),
        1,
        14861,
    ) else {
        return;
    };
    assert_eq!(checkpoints, [8579, 13902]);
}

#[test]
fn rust_hs04_matches_the_complete_original_replay() {
    let pack = "HS04_994dbbab450e-env-A.reference.tar.gz";
    let Some(manifest) = reference_json(pack, "manifest.json") else {
        return;
    };
    let callback = manifest["audit"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["event"] == "LevelFinish" && event["phase"] == "before")
        .unwrap();
    let cursor = callback["display_frame"].as_u64().unwrap() as usize;
    assert_eq!(cursor, 39792);
    assert_eq!(manifest["audit"]["tas_max_cursor"], cursor);
    let Some((checkpoints, finish)) = assert_original_prefix(
        pack,
        include_bytes!("../../fixtures/tas/HS04_994dbbab450e.tas"),
        4,
        cursor,
    ) else {
        return;
    };
    assert_eq!(checkpoints, [10840, 17483, 24976, 33177]);
    assert_eq!(finish, Some(cursor));
}

#[test]
fn rust_hs11_matches_original_through_the_bridge_and_pusher_contacts() {
    let _ = assert_original_prefix(
        "HS11_bb8a8b4452b4-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/HS11_bb8a8b4452b4.tas"),
        11,
        9127,
    );
}

#[test]
fn rust_sr10_matches_original_through_the_pusher_and_rail_contacts() {
    let _ = assert_original_prefix(
        "SR10_911644d21ff8-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/SR10_911644d21ff8.tas"),
        10,
        6795,
    );
}

#[test]
fn rust_sr03_matches_original_through_the_stone_contact_reentry_and_fall() {
    let _ = assert_original_prefix(
        "SR03_b5a3100f60ef-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/SR03_b5a3100f60ef.tas"),
        3,
        18907,
    );
}

#[test]
fn rust_hs12_matches_original_through_the_bridge_contacts() {
    let _ = assert_original_prefix(
        "HS12_02b04d02b259-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/HS12_02b04d02b259.tas"),
        12,
        33499,
    );
}

#[test]
fn rust_sr01_matches_original_through_the_box_impact_system() {
    let _ = assert_original_prefix(
        "SR01_e95c0bdd1044-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/SR01_e95c0bdd1044.tas"),
        1,
        3936,
    );
}

#[test]
fn rust_hs01_and_hs10_match_original_through_convex_edge_impacts() {
    for (pack, recording, level, last_input) in [
        (
            "HS01_6f53e941c213-env-A.reference.tar.gz",
            include_bytes!("../../fixtures/tas/HS01_6f53e941c213.tas").as_slice(),
            1,
            11196,
        ),
        (
            "HS01_fabfcbf78bb8-env-A.reference.tar.gz",
            include_bytes!("../../fixtures/tas/HS01_fabfcbf78bb8.tas").as_slice(),
            1,
            12230,
        ),
        (
            "HS10_965387af7a79-env-A.reference.tar.gz",
            include_bytes!("../../fixtures/tas/HS10_965387af7a79.tas").as_slice(),
            10,
            2853,
        ),
    ] {
        let _ = assert_original_prefix(pack, recording, level, last_input);
    }
}

// The native map contains final objects only. Placement markers have no live instances.
const SR01_MAP_OBJECTS: u64 = 225;

#[test]
fn rust_sr01_level_assembly_uses_the_live_sound_list_with_opening() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/SR01_e51759cef1e6.tas")).unwrap();
    let mut original = Vec::new();
    for runtime in [GameplayRuntime::Virtools, GameplayRuntime::Rules] {
        let (resources, config) =
            ballance_tas::environment::load_for_headless_runtime(&assets, b"..", 1, runtime)
                .unwrap();
        let hooks = BmlCompatibility::with_tas_startup(
            ballance_tas::compat::sr_timer::SrTimerVersion::BmlPlus034,
            1,
        )
        .unwrap()
        .with_gameplay_runtime(runtime)
        .unwrap();
        let mut simulation = Simulation::with_hooks(resources, config, hooks).unwrap();
        let startup = std::iter::repeat_with(|| {
            ballance_core::tas_support::startup_input(std::time::Duration::from_millis(1))
        })
        .take(20_000);
        ballance_tas::compat::advance_to_tas_start(&mut simulation, startup, |_| {}).unwrap();
        let mut callbacks = Vec::new();
        for (frame, input) in movie
            .inputs(
                KeyBindings::default(),
                ballance_tas::tas::KeyboardSemantics::LegacyHeldOnly,
            )
            .take(150)
            .enumerate()
        {
            for event in &simulation.step(&input).unwrap().events {
                if matches!(event.name.as_str(), "OnPostLoadLevel" | "OnStartLevel") {
                    callbacks.push((frame, event.name.clone()));
                }
            }
        }
        if runtime == GameplayRuntime::Virtools {
            assert_eq!(callbacks.len(), 2);
            original = callbacks;
        } else {
            assert_eq!(callbacks, original);
            assert_eq!(
                simulation
                    .gameplay_runtime_stats()
                    .unwrap()
                    .map_objects_loaded,
                SR01_MAP_OBJECTS
            );
        }
    }
}

#[test]
fn rust_sr01_matches_the_complete_original_replay() {
    use sha2::{Digest, Sha256};
    let mut world_digests = Vec::new();
    let mut reference_energy = Vec::new();
    let mut reference_hud = Vec::new();
    let mut reference_build = Vec::new();
    let pack = "SR01_e51759cef1e6-env-A.reference.tar.gz";
    let Some(manifest) = reference_json(pack, "manifest.json") else {
        return;
    };
    let reference_counter: Vec<_> = manifest["audit"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| {
            let name = match entry["event"].as_str()? {
                "CounterActive" => "OnCounterActive",
                "CounterInactive" => "OnCounterInactive",
                _ => return None,
            };
            (entry["phase"] == "before")
                .then(|| (entry["display_frame"].as_u64().unwrap() as usize, name))
        })
        .collect();
    assert!(!reference_counter.is_empty());
    let mut particle_digests = Vec::new();
    for (runtime, particle_mode) in [
        (GameplayRuntime::Virtools, ParticleMode::Full),
        (GameplayRuntime::Rules, ParticleMode::Full),
        (GameplayRuntime::Rules, ParticleMode::Headless),
        (GameplayRuntime::Rules, ParticleMode::Skip),
    ] {
        let mut digest = Sha256::new();
        let mut counter = Vec::new();
        let mut build = Vec::new();
        let mut cursor = 0;
        let mut particles = Sha256::new();
        let mut compact_samples = 0;
        let mut batched_particles = false;
        let mut saw_hud_binding = false;
        let mut score_hud_node = None;
        let mut music_manager = None;
        let mut saw_music_manager = false;
        let mut sound_manager = None;
        let mut saw_sound_manager = false;
        // Compare the backends with the same startup clock, independent of
        // how much wall time each build spends loading the menu.
        let inputs = std::iter::repeat_with(|| {
            ballance_core::tas_support::startup_input(std::time::Duration::from_millis(1))
        })
        .take(20_000);
        let Some((checkpoints, finish)) =
            assert_original_prefix_with_runtime(
                pack,
                include_bytes!("../../fixtures/tas/SR01_e51759cef1e6.tas"),
                1,
                20586,
                (runtime, particle_mode, ExtraRewardMode::Simulate),
                inputs,
                |simulation| {
                    let world = simulation.physics_world();
                    digest.update(world.progress().time_seconds.to_bits().to_le_bytes());
                    digest.update(world.progress().psi_steps.to_le_bytes());
                    let scene = simulation.runtime_state().scene();
                    let scene = scene.borrow();
                    if runtime == GameplayRuntime::Virtools
                        && score_hud_node.is_none()
                        && let Some(gameplay) =
                            scene.resources.get("Gameplay").map(|entry| &entry.source)
                    {
                        let energy = gameplay.find(b"Gameplay_Energy", 8).unwrap();
                        use ballance_host::binding::Effect;
                        score_hud_node = [Effect::Ui2TextV1, Effect::Ui2TextV2]
                            .into_iter()
                            .find_map(|effect| {
                                gameplay
                                    .actions(effect, Some(energy))
                                    .next()
                                    .map(|(id, _)| id)
                            });
                        assert!(score_hud_node.is_some());
                    }
                    let hud = if runtime == GameplayRuntime::Virtools {
                        score_hud_node.and_then(|score| {
                            scene.render_bindings.iter().find(|((resource, node), _)| {
                                resource == "Gameplay" && *node == score
                            })
                        })
                    } else {
                        scene
                            .render_bindings
                            .iter()
                            .find(|((resource, _), binding)| {
                                resource == "Gameplay"
                                    && binding.proportional_text.is_some()
                                    && scene
                                        .object(binding.target)
                                        .is_ok_and(|o| o.name == b"Interface_Points_digits")
                            })
                    }
                    .map(|(_, binding)| {
                        simulation
                            .runtime_state()
                            .parameter(binding.inputs[1])
                            .unwrap()
                            .string()
                            .unwrap()
                            .to_vec()
                    });
                    let mut bodies: Vec<_> = world
                        .bodies()
                        .map(|body| (&scene.object(body.id).unwrap().name, body))
                        .collect();
                    // The two startup paths can allocate different scene IDs.
                    bodies.sort_unstable_by_key(|(name, _)| *name);
                    assert!(bodies.windows(2).all(|pair| pair[0].0 != pair[1].0));
                    digest.update(bodies.len().to_le_bytes());
                    for (name, body) in bodies {
                        digest.update(name.len().to_le_bytes());
                        digest.update(name);
                        digest.update([body.fixed as u8, body.sleeping as u8]);
                        digest.update(serde_json::to_vec(&body.integration_state()).unwrap());
                    }
                    let energy_table = simulation
                        .observation()
                        .and_then(|frame| frame.world.as_ref()?.level.as_ref())
                        .map(|level| (level.score, level.lives));
                    let clock = simulation.runtime_state().score_timer();
                    let energy = (
                        energy_table,
                        clock.running,
                        clock.elapsed_ms.to_bits(),
                        simulation.hooks().timer_state(),
                    );
                    if runtime == GameplayRuntime::Virtools {
                        reference_energy.push(energy);
                        reference_hud.push(hud);
                    } else {
                        assert_eq!(
                            energy, reference_energy[cursor],
                            "score, lives and clocks at SR01 input {cursor} ({particle_mode:?})"
                        );
                        if particle_mode == ParticleMode::Skip {
                            assert!(hud.is_none());
                        } else {
                            assert_eq!(
                                hud, reference_hud[cursor],
                                "HUD score at SR01 input {cursor}"
                            );
                        }
                    }
                    for event in &simulation.observation().unwrap().events {
                        if matches!(event.name.as_str(), "OnPostLoadLevel" | "OnStartLevel") {
                            build.push((cursor, event.name.clone()));
                        }
                        if matches!(event.name.as_str(), "OnCounterActive" | "OnCounterInactive") {
                            counter.push((cursor, event.name.clone()));
                        }
                    }
                    cursor += 1;

                    if runtime == GameplayRuntime::Rules {
                        if cursor == 20_587 {
                            let stats = simulation.gameplay_runtime_stats().unwrap();
                            assert!(
                                stats.energy_polls > 0 && stats.energy_deductions > 0,
                                "{stats:?}"
                            );
                            assert!(stats.energy_frames > 20_000, "{stats:?}");
                            assert_eq!(stats.map_objects_loaded, SR01_MAP_OBJECTS, "{stats:?}");
                        }
                        saw_hud_binding |=
                            scene
                                .render_bindings
                                .iter()
                                .any(|((resource, node), binding)| {
                                    binding.proportional_text.is_some()
                                        || matches!(
                                            scene.resources[resource].source.effect(*node),
                                            Some(
                                                ballance_host::binding::Effect::Ui2TextV1
                                                    | ballance_host::binding::Effect::Ui2TextV2
                                            )
                                        )
                                });
                        if music_manager.is_none() && scene.resources.contains_key("Sound") {
                            music_manager = Some(scene.find("Sound", b"Music_Manager", 8).unwrap());
                            sound_manager = Some(scene.find("Sound", b"Sound_Manager", 8).unwrap());
                        }
                        if let Some(script) = music_manager {
                            saw_music_manager |= simulation.runtime_state().is_active(script);
                        }
                        if let Some(script) = sound_manager {
                            saw_sound_manager |= simulation.runtime_state().is_active(script);
                        }
                        if particle_mode == ParticleMode::Skip {
                            assert!(scene.emitters.is_empty());
                            assert!(scene.sounds.values().all(|sound| !sound.playing));
                            return;
                        }
                        particles.update(scene.system.random_state.to_le_bytes());
                        particles.update((scene.emitters.len() as u64).to_le_bytes());
                        for (&id, emitter) in &scene.emitters {
                            particles.update(id.to_le_bytes());
                            particles.update(emitter.emission_time.to_bits().to_le_bytes());
                            particles.update([
                                emitter.active as u8,
                                emitter.frozen as u8,
                                emitter.visible as u8,
                            ]);
                            particles.update((emitter.particle_count() as u64).to_le_bytes());
                            for life in emitter.particle_lifetimes() {
                                particles.update(life.to_bits().to_le_bytes());
                            }
                            compact_samples += emitter.particle_count() - emitter.particles.len();
                            batched_particles |=
                                emitter.particle_births.is_some() && emitter.particle_count() > 0;
                        }
                    }
                },
            )
        else {
            return;
        };
        assert_eq!(checkpoints, [7826, 11765, 14239], "{runtime:?}");
        assert_eq!(finish, Some(20586), "{runtime:?}");
        if runtime == GameplayRuntime::Virtools {
            assert_eq!(build.len(), 2);
            reference_build = build;
        } else {
            assert_eq!(
                build, reference_build,
                "original load callbacks ({particle_mode:?})"
            );
        }
        assert_eq!(
            counter
                .iter()
                .map(|(i, event)| (*i, event.as_str()))
                .collect::<Vec<_>>(),
            reference_counter,
            "original counter callbacks ({runtime:?})"
        );
        world_digests.push(digest.finalize());
        if runtime == GameplayRuntime::Rules {
            assert_eq!(saw_hud_binding, particle_mode != ParticleMode::Skip);
            assert!(music_manager.is_some());
            assert_eq!(saw_music_manager, particle_mode != ParticleMode::Skip);
            assert!(sound_manager.is_some());
            assert!(saw_sound_manager);
        }
        if runtime == GameplayRuntime::Rules && particle_mode != ParticleMode::Skip {
            assert_eq!(compact_samples > 0, particle_mode == ParticleMode::Headless);
            assert_eq!(batched_particles, particle_mode == ParticleMode::Headless);
            particle_digests.push(particles.finalize());
        }
    }
    assert_eq!(
        particle_digests[0], particle_digests[1],
        "particle lifetimes, emitter state and scene RNG"
    );
    assert!(reference_hud.iter().flatten().count() > 20_000);
    for digest in &world_digests[1..] {
        assert_eq!(&world_digests[0], digest, "sampled physical world");
    }
}

#[test]
fn rust_sr01_energy_preserves_pause_and_resume_order() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/SR01_e51759cef1e6.tas")).unwrap();
    let mut samples = Vec::new();
    let mut expected_events = Vec::new();
    for runtime in [GameplayRuntime::Virtools, GameplayRuntime::Rules] {
        let (mut resources, config) =
            ballance_tas::environment::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
        player_hotfix::skip_opening(&mut resources).unwrap();
        let hooks = BmlCompatibility::with_tas_startup(
            ballance_tas::compat::sr_timer::SrTimerVersion::BmlPlus034,
            1,
        )
        .unwrap()
        .with_gameplay_runtime(runtime)
        .unwrap();
        let mut simulation = Simulation::with_hooks(resources, config, hooks).unwrap();
        let startup = std::iter::repeat_with(|| {
            ballance_core::tas_support::startup_input(std::time::Duration::from_millis(1))
        })
        .take(20_000);
        ballance_tas::compat::advance_to_tas_start(&mut simulation, startup, |_| {}).unwrap();
        let mut pause_events = Vec::new();
        for (index, mut input) in movie
            .inputs(
                KeyBindings::default(),
                ballance_tas::tas::KeyboardSemantics::LegacyHeldOnly,
            )
            .take(2_400)
            .enumerate()
        {
            // Gameplay_Events opens Menu_Pause on Escape. The same key
            // selects its return branch after the pause menu has appeared.
            if matches!(index, 1_200 | 2_100) {
                input.state.keyboard.set(0x01, true, false);
            }
            let observation = simulation.step(&input).unwrap();
            for event in &observation.events {
                if matches!(event.name.as_str(), "OnPauseLevel" | "OnUnpauseLevel") {
                    pause_events.push((index, event.name.clone()));
                }
            }
            let score = observation
                .world
                .as_ref()
                .and_then(|world| world.level.as_ref())
                .map(|level| level.score);
            let clock = simulation.runtime_state().score_timer();
            let sample = (
                score,
                clock.running,
                clock.elapsed_ms.to_bits(),
                simulation.hooks().timer_state(),
            );
            if runtime == GameplayRuntime::Virtools {
                samples.push(sample);
            } else {
                assert_eq!(sample, samples[index], "SR01 pause replay input {index}");
            }
        }
        assert_eq!(
            pause_events
                .iter()
                .map(|(_, event)| event.as_str())
                .collect::<Vec<_>>(),
            ["OnPauseLevel", "OnUnpauseLevel"],
            "{runtime:?}: {pause_events:?}"
        );
        let paused = &samples[pause_events[0].0 + 2..pause_events[1].0];
        assert!(
            !paused.is_empty()
                && paused
                    .iter()
                    .all(|state| !state.1 && state.2 == paused[0].2)
        );
        assert!(samples[pause_events[1].0 + 2].1);
        if runtime == GameplayRuntime::Virtools {
            expected_events = pause_events;
        } else {
            assert_eq!(pause_events, expected_events);
        }
    }
}

#[test]
fn rust_sr01_extra_points_match_the_original_script_per_frame() {
    let mut expected = Vec::new();
    for (runtime, particles) in [
        (GameplayRuntime::Virtools, ParticleMode::Full),
        (GameplayRuntime::Rules, ParticleMode::Skip),
    ] {
        let mut index = 0;
        let startup = std::iter::repeat_with(|| {
            ballance_core::tas_support::startup_input(std::time::Duration::from_millis(1))
        })
        .take(20_000);
        let _ = assert_original_prefix_with_runtime(
            "SR01_59dda22bfd52-env-A.reference.tar.gz",
            include_bytes!("../../fixtures/tas/SR01_59dda22bfd52.tas"),
            1,
            8_000,
            (runtime, particles, ExtraRewardMode::Simulate),
            startup,
            |simulation| {
                let score = simulation
                    .observation()
                    .and_then(|frame| frame.world.as_ref()?.level.as_ref())
                    .map(|level| level.score);
                if runtime == GameplayRuntime::Virtools {
                    expected.push(score);
                } else {
                    assert_eq!(score, expected[index], "SR01 reward input {index}");
                    if index == 8_000 {
                        let stats = simulation.gameplay_runtime_stats().unwrap();
                        assert!(stats.energy_point_awards >= 3, "{stats:?}");
                    }
                }
                index += 1;
            },
        );
    }
}

#[test]
fn rust_sr01_reward_satellite_pickup_matches_virtools() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/SR01_59dda22bfd52.tas")).unwrap();
    let mut original = Vec::new();
    for runtime in [GameplayRuntime::Virtools, GameplayRuntime::Rules] {
        let (mut resources, config) =
            ballance_tas::environment::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
        player_hotfix::skip_opening(&mut resources).unwrap();
        let hooks = BmlCompatibility::with_tas_startup(
            ballance_tas::compat::sr_timer::SrTimerVersion::BmlPlus034,
            1,
        )
        .unwrap()
        .with_gameplay_runtime(runtime)
        .unwrap();
        let mut simulation = Simulation::with_hooks(resources, config, hooks).unwrap();
        let startup = std::iter::repeat_with(|| {
            ballance_core::tas_support::startup_input(std::time::Duration::from_millis(1))
        })
        .take(20_000);
        ballance_tas::compat::advance_to_tas_start(&mut simulation, startup, |_| {}).unwrap();
        let mut selected = None;
        let mut trace = Vec::new();
        let mut before_pickup = None;
        let mut pickup_gain = None;
        for (index, input) in movie
            .inputs(
                KeyBindings::default(),
                ballance_tas::tas::KeyboardSemantics::LegacyHeldOnly,
            )
            .take(7_400)
            .enumerate()
        {
            if index == 7_360 {
                // Place a live piece within the original pickup threshold.
                let (player, satellite) = selected.unwrap();
                let mut edit = simulation.runtime_state_mut().edit_world();
                let scene = &mut edit.scene;
                let mut matrix = scene.matrix(satellite).unwrap();
                matrix[3] = scene.matrix(player).unwrap()[3];
                scene.set_matrix(satellite, matrix, true).unwrap();
            }
            let observation = simulation.step(&input).unwrap();
            let score = observation
                .world
                .as_ref()
                .and_then(|world| world.level.as_ref())
                .map(|level| level.score);
            if index == 7_039 {
                let player = observation
                    .world
                    .as_ref()
                    .unwrap()
                    .level
                    .as_ref()
                    .unwrap()
                    .ball_entity
                    .expect("active player ball");
                let scene = simulation.runtime_state().scene();
                let scene = scene.borrow();
                let player_position = scene.matrix(player).unwrap()[3];
                selected = scene
                    .resources
                    .keys()
                    .filter(|key| key.starts_with("P_Extra_Point"))
                    .filter_map(|key| {
                        // A triggered crystal hides its core while its pieces scatter.
                        let center = scene.find(key, b"P_Extra_Point_Ball0", 37).ok()?;
                        let piece = scene.find(key, b"P_Extra_Point_Ball1", 37).ok()?;
                        if !scene.object(center).unwrap().hidden
                            || scene.object(piece).unwrap().hidden
                        {
                            return None;
                        }
                        let center_position = scene.matrix(center).unwrap()[3];
                        let distance = (0..3)
                            .map(|i| (center_position[i] - player_position[i]).powi(2))
                            .sum::<f32>();
                        Some((distance, piece))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, piece)| (player, piece));
                assert!(
                    selected.is_some(),
                    "visible pieces around the first collected crystal"
                );
            }
            if let Some((_, satellite)) = selected {
                let score = score.unwrap();
                let scene = simulation.runtime_state().scene();
                let scene = scene.borrow();
                let pose = scene.matrix(satellite).unwrap()[3].map(f32::to_bits);
                let hidden = scene.object(satellite).unwrap().hidden;
                trace.push((score, pose, hidden));
                if index == 7_359 {
                    assert!(!hidden);
                    before_pickup = Some(score);
                }
                if index == 7_360 {
                    assert!(hidden);
                    pickup_gain = Some(score - before_pickup.unwrap());
                }
            }
        }
        assert_eq!(pickup_gain, Some(20), "{runtime:?}");
        if runtime == GameplayRuntime::Virtools {
            original = trace;
        } else {
            assert_eq!(trace.len(), original.len());
            for (frame, (actual, expected)) in trace.iter().zip(&original).enumerate() {
                assert_eq!(actual, expected, "reward frame {}", 7_039 + frame);
            }
            let stats = simulation.gameplay_runtime_stats().unwrap();
            assert_eq!(stats.reward_piece_hits, 1, "{stats:?}");
            assert!(
                stats.reward_direct_frames > 1_000 && stats.reward_position_updates > 0,
                "{stats:?}"
            );
        }
    }
}

#[test]
fn rust_sr01_instant_extra_rewards_award_all_pieces_once() {
    let mut last_score = 0;
    let mut gains = Vec::new();
    let mut frame = 0;
    let Some((checkpoints, finish)) = assert_original_prefix_with_runtime(
        "SR01_59dda22bfd52-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/SR01_59dda22bfd52.tas"),
        1,
        19440,
        (
            GameplayRuntime::Rules,
            ParticleMode::Skip,
            ExtraRewardMode::Instant,
        ),
        ballance_tas::replay::startup_inputs().take(20_000),
        |simulation| {
            if let Some(level) = simulation
                .observation()
                .and_then(|frame| frame.world.as_ref()?.level.as_ref())
            {
                let gain = level.score - last_score;
                if gain > 0 {
                    gains.push((frame, gain));
                }
                last_score = level.score;
            }
            if frame == 19_440 {
                assert_eq!(
                    simulation
                        .gameplay_runtime_stats()
                        .unwrap()
                        .energy_point_awards,
                    6
                );
            }
            frame += 1;
        },
    ) else {
        return;
    };
    assert_eq!(checkpoints, [7559, 11240, 13550]);
    assert_eq!(finish, Some(19440));
    assert_eq!(
        gains,
        [
            (103, 1000),
            (7039, 100),
            (7040, 120),
            (7094, 100),
            (7095, 120),
            (7154, 100),
            (7155, 120)
        ]
    );
    assert_eq!(last_score, 1507);
}

#[test]
fn rust_sr01_energy_life_gain_and_loss_follow_the_original_graph() {
    use virtools_runtime::assets::{
        parameter::{Parameter, Value},
        table::Cell,
    };
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/SR01_e51759cef1e6.tas")).unwrap();
    let mut expected = Vec::new();

    for runtime in [GameplayRuntime::Virtools, GameplayRuntime::Rules] {
        let (mut resources, config) =
            ballance_tas::environment::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
        player_hotfix::skip_opening(&mut resources).unwrap();
        // Enable Gameplay_Events' authored "2" key for a single Life_Up.
        resources
            .prepare("base", "test: enable the original extra-life key", |base| {
                let settings = &base.tables[&base.find(b"GameSettings", 52)?];
                let column = settings
                    .columns
                    .iter()
                    .position(|c| c.name == b"Godmode?")
                    .unwrap();
                let Cell::Parameter(Some(parameter)) = settings.rows[0][column] else {
                    unreachable!()
                };
                let Parameter::Data { value, .. } =
                    base.parameters.entries.get_mut(&parameter).unwrap()
                else {
                    unreachable!()
                };
                *value = Value::truth(true);
                Ok(())
            })
            .unwrap();
        let hooks = BmlCompatibility::with_tas_startup(
            ballance_tas::compat::sr_timer::SrTimerVersion::BmlPlus034,
            1,
        )
        .unwrap()
        .with_gameplay_runtime(runtime)
        .unwrap();
        let mut simulation = Simulation::with_hooks(resources, config, hooks).unwrap();
        let startup = std::iter::repeat_with(|| {
            ballance_core::tas_support::startup_input(std::time::Duration::from_millis(1))
        })
        .take(20_000);
        ballance_tas::compat::advance_to_tas_start(&mut simulation, startup, |_| {}).unwrap();
        let mut highest = 0;
        let mut fell = false;
        let mut trace = Vec::new();
        let mut original_box_pose = None;
        let mut saw_delayed_icon_removal = false;
        for (index, mut input) in movie
            .inputs(
                KeyBindings::default(),
                ballance_tas::tas::KeyboardSemantics::LegacyHeldOnly,
            )
            .take(3_000)
            .enumerate()
        {
            if index == 1_100 {
                input.state.keyboard.set(0x03, true, false);
            }
            if index == 1_500 {
                // Bring one authored fall detector to the ball for this test.
                let ball = simulation
                    .observation()
                    .unwrap()
                    .world
                    .as_ref()
                    .unwrap()
                    .level
                    .as_ref()
                    .unwrap()
                    .ball_entity
                    .unwrap();
                let mut edit = simulation.runtime_state_mut().edit_world();
                let scene = &mut edit.scene;
                let group = scene.find_global(b"DepthTestCubes", 23).unwrap();
                let cube = scene.object(group).unwrap().group[0];
                let position = scene.matrix(ball).unwrap()[3];
                let bounds = scene.bounding_box(cube, false).unwrap();
                let mut matrix = scene.matrix(cube).unwrap();
                original_box_pose = Some((cube, matrix));
                for axis in 0..3 {
                    matrix[3][axis] += position[axis] - (bounds[axis] + bounds[axis + 3]) * 0.5;
                }
                scene.set_matrix(cube, matrix, false).unwrap();
            } else if index == 1_510 {
                let (cube, matrix) = original_box_pose.take().unwrap();
                simulation
                    .runtime_state_mut()
                    .edit_world()
                    .scene
                    .set_matrix(cube, matrix, false)
                    .unwrap();
            }
            let observation = simulation.step(&input).unwrap();
            let tally = observation
                .world
                .as_ref()
                .and_then(|w| w.level.as_ref())
                .map(|level| (level.score, level.lives));
            let events = observation
                .events
                .iter()
                .map(|event| event.name.clone())
                .collect::<Vec<_>>();
            let scene = simulation.runtime_state().scene();
            let scene = scene.borrow();
            let icon_count = scene
                .find("Gameplay", b"LifeBalls", 52)
                .ok()
                .map(|id| scene.tables[&id].rows.len());
            trace.push((tally, icon_count, events));
            if let Some((_, lives)) = tally {
                fell |= highest == 4 && lives == 3;
                highest = highest.max(lives);
            }
            saw_delayed_icon_removal |= fell && icon_count == Some(4);
        }
        assert_eq!(highest, 4, "{runtime:?}");
        assert!(
            fell,
            "{runtime:?}: the player must lose a life after entering the fall detector"
        );
        assert!(saw_delayed_icon_removal && trace.last().unwrap().1 == Some(3));
        if runtime == GameplayRuntime::Virtools {
            expected = trace;
        } else {
            assert_eq!(trace.len(), expected.len());
            for (input, (actual, expected)) in trace.iter().zip(&expected).enumerate() {
                assert_eq!(actual, expected, "SR01 life test input {input}");
            }
            let stats = simulation.gameplay_runtime_stats().unwrap();
            assert_eq!(stats.energy_life_grants, 1);
            assert_eq!(stats.energy_life_losses, 1);
        }
    }
}

#[test]
fn rust_sr06_matches_the_complete_original_replay() {
    let Some((checkpoints, finish)) = assert_original_prefix(
        "SR06_4fea61c62138-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/SR06_4fea61c62138.tas"),
        6,
        13204,
    ) else {
        return;
    };
    assert_eq!(checkpoints, [3229, 7768, 10026, 10710]);
    assert_eq!(finish, Some(13204));
}

#[test]
fn rust_sr06_matches_original_through_finish_after_platform_retries() {
    let Some((checkpoints, finish)) = assert_original_prefix(
        "SR06_39a90b80d6f0-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/SR06_39a90b80d6f0.tas"),
        6,
        24621,
    ) else {
        return;
    };
    assert_eq!(checkpoints, [6170, 14785, 18859, 20041]);
    assert_eq!(finish, Some(24621));
}

#[test]
fn rust_sr06_matches_original_through_finish_after_the_box_unit_merge() {
    let Some((checkpoints, finish)) = assert_original_prefix(
        "SR06_64bd42d6f6c8-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/SR06_64bd42d6f6c8.tas"),
        6,
        13262,
    ) else {
        return;
    };
    assert_eq!(checkpoints, [3229, 7768, 10010, 10859]);
    assert_eq!(finish, Some(13262));
}

#[test]
fn rust_hs06_matches_original_through_finish_after_the_box_impacts() {
    let Some((checkpoints, finish)) = assert_original_prefix(
        "HS06_b91636fd0040-env-A.reference.tar.gz",
        include_bytes!("../../fixtures/tas/HS06_b91636fd0040.tas"),
        6,
        41491,
    ) else {
        return;
    };
    assert_eq!(checkpoints, [9379, 20566, 27310, 36157]);
    assert_eq!(finish, Some(41491));
}

#[test]
fn original_core_capture_agrees_with_the_independent_gui_capture() {
    const PACK: &str = "SR04_315944aed766-env-A.reference.tar.gz";
    let Some(pack_path) = reference_pack(PACK) else {
        return;
    };
    let gui = read_json_member(&pack_path, "trajectory.json").unwrap();
    let core = read_json_member(&pack_path, "cores.json").unwrap();
    assert_eq!(core["schema"], "original-ivp-core-v1");
    assert_eq!(core["resources"], gui["resources"]);
    assert_eq!(core["recording"], gui["recording"]);
    let frames = core["frames"].as_array().unwrap();
    assert!(frames.len() > 30_000);
    for frame in frames {
        let display = frame["display_frame"].as_u64().unwrap() as usize;
        assert_eq!(frame["input_index"], display - 1);
        for (raw, pending, observed) in [
            ("velocity", "velocity_change", "velocity"),
            (
                "angular_velocity_core",
                "angular_velocity_change_core",
                "angular_velocity_core",
            ),
        ] {
            let raw: [f32; 3] = serde_json::from_value(frame[raw].clone()).unwrap();
            let pending: [f32; 3] = serde_json::from_value(frame[pending].clone()).unwrap();
            let expected: [f64; 3] =
                serde_json::from_value(gui["frames"][display][observed].clone()).unwrap();
            assert_eq!(
                std::array::from_fn::<_, 3, _>(
                    |axis| f64::from(raw[axis] + pending[axis]).to_bits()
                ),
                expected.map(f64::to_bits),
                "original core/GUI, display #{display}, {observed}"
            );
        }
    }
}
