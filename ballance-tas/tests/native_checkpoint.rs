use ballance_core::{
    Simulation,
    input::InputFrame,
    physics::DeltaTime,
    runtime::GameplayRuntime,
    tas_support::{BmlCompatibility, sr_timer::SrTimerVersion},
};
use ballance_tas::{
    compat::{advance_to_tas_start, player_hotfix},
    environment::load_for_headless_runtime,
    tas::{KeyBindings, KeyboardSemantics, Recording},
};
use std::{path::Path, time::Duration};

#[test]
fn native_checkpoint_restores_the_same_hs01_frames_and_settlement() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (mut resources, config) =
        load_for_headless_runtime(&assets, b"..", 1, GameplayRuntime::Rules).unwrap();
    player_hotfix::skip_opening(&mut resources).unwrap();
    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 1)
        .unwrap()
        .with_gameplay_runtime(GameplayRuntime::Rules)
        .unwrap();
    let mut simulation = Simulation::with_hooks(resources, config, hooks).unwrap();
    let startup = std::iter::repeat_with(|| {
        ballance_core::tas_support::startup_input(Duration::from_millis(1))
    })
    .take(20_000);
    advance_to_tas_start(&mut simulation, startup, |_| {}).unwrap();

    let movie = Recording::decode(include_bytes!(
        "../../results/level01-HS4741-25276/HS01-4741-25276.tas"
    ))
    .unwrap();
    let mut inputs = movie.inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly);
    for input in inputs.by_ref().take(24_400) {
        simulation.step(&input).unwrap();
    }
    let start = simulation.next_frame();
    let checkpoint = simulation.checkpoint().unwrap();
    // The control rig is live scene state, even in a rendererless search.
    // Compare every local and world transform, including signed zeros.
    let control_pose = |scene: &ballance_host::scene::SceneContext| {
        let bits = |m: ballance_host::scene::Matrix| m.map(|row| row.map(f32::to_bits));
        [
            b"Cam_Target".as_slice(),
            b"Cam_Orient",
            b"Cam_OrientRef",
            b"Cam_Pos",
        ]
        .map(|name| {
            let id = scene.find_global(name, 33).unwrap();
            (
                bits(scene.matrix(id).unwrap()),
                bits(scene.local_matrix(id).unwrap()),
            )
        })
    };
    let original_pose = control_pose(&simulation.runtime_state().scene().borrow());
    let after_finish = InputFrame {
        delta: DeltaTime::from_millis(1000. / 264.).unwrap(),
        state: Default::default(),
    };
    let suffix: Vec<_> = inputs
        .take(25277 - 24_400)
        // Continue through the score page's payout, when the old animation
        // used to decrement gameplay points.
        .chain(std::iter::repeat_n(after_finish, 4350))
        .collect();
    let mut expected = Vec::with_capacity(suffix.len());
    let mut final_score = None;
    for input in &suffix {
        let frame = simulation.step(input).unwrap();
        if frame
            .events
            .iter()
            .any(|event| event.name == "OnPreEndLevel")
        {
            let level = frame.world.as_ref().unwrap().level.as_ref().unwrap();
            final_score = Some(level.score + 200 * level.lives + 100);
        }
        expected.push(serde_json::to_vec(frame).unwrap());
    }
    assert_eq!(final_score, Some(4741));
    let settled = simulation.runtime_state().level_progress().unwrap();
    let result = settled.result.unwrap();
    assert_eq!(result.total(), 4741);
    assert_eq!(
        (settled.score, settled.lives),
        (result.time_points, result.lives)
    );
    let time = simulation.hooks().timer_state();
    simulation.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(simulation.next_frame(), start);
    assert_eq!(
        control_pose(&simulation.runtime_state().scene().borrow()),
        original_pose
    );
    assert!(
        simulation
            .runtime_state()
            .level_progress()
            .unwrap()
            .result
            .is_none()
    );
    for (index, (input, expected)) in suffix.iter().zip(expected).enumerate() {
        simulation.runtime_state_mut().discard_execution_plan();
        let observed = serde_json::to_vec(simulation.step(input).unwrap()).unwrap();
        assert_eq!(observed, expected, "frame {}", start + index as u64);
    }
    assert_eq!(
        simulation.runtime_state().level_progress().unwrap(),
        settled
    );
    assert_eq!(simulation.hooks().timer_state(), time);
}

#[test]
fn hs02_settles_at_5885_with_simulated_crystal_pieces() {
    use ballance_core::simulation::ExtraRewardMode;
    use ballance_core::tas_support::{FrameEventFlags, PlayMinionMode};

    // The old orbit and pickup timing lost 40 points on this recording
    // even though the ball reached the finish on the correct input.
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (bootstrap, _) = ballance_tas::replay::bootstrap_headless(
        &assets,
        2,
        GameplayRuntime::Rules,
        ExtraRewardMode::Simulate,
        PlayMinionMode::Original,
        true,
    )
    .unwrap();
    let mut sim = bootstrap.into_search().unwrap();
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/HS02_97be8c90eee2.tas")).unwrap();
    let mut finish = None;
    for (index, input) in movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .enumerate()
    {
        sim.step_headless(&input).unwrap();
        let flags = sim.hooks().frame_events();
        if flags.contains(FrameEventFlags::FINISH_REACHED) {
            finish = Some(index);
        }
        if flags.contains(FrameEventFlags::PRE_END) {
            break;
        }
    }
    let level = sim.runtime_state().level_progress().unwrap();
    assert_eq!(finish, Some(32503));
    assert_eq!(level.result.unwrap().total(), 5885);
}

#[test]
fn search_tracker_and_rayon_parallel_checkpoints_match_bml_bit_for_bit() {
    use ballance_core::tas_support::FrameEventFlags;
    use rayon::prelude::*;

    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (mut resources, config) =
        load_for_headless_runtime(&assets, b"..", 1, GameplayRuntime::Rules).unwrap();
    player_hotfix::skip_opening(&mut resources).unwrap();
    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 1)
        .unwrap()
        .with_gameplay_runtime(GameplayRuntime::Rules)
        .unwrap();
    let mut bootstrap = Simulation::with_hooks(resources, config, hooks).unwrap();
    let startup = std::iter::repeat_with(|| {
        ballance_core::tas_support::startup_input(Duration::from_millis(1))
    })
    .take(20_000);
    advance_to_tas_start(&mut bootstrap, startup, |_| {}).unwrap();

    // Hand off immediately at the recording anchor before frame 0 (clock reset still pending).
    let mut search_sim = bootstrap.into_search().unwrap();
    let movie = Recording::decode(include_bytes!(
        "../../results/level01-HS4741-25276/HS01-4741-25276.tas"
    ))
    .unwrap();
    let mut inputs = movie.inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly);
    for input in inputs.by_ref().take(24_400) {
        search_sim.step_headless(&input).unwrap();
    }
    let root_checkpoint = search_sim.checkpoint().unwrap();
    let after_finish = InputFrame {
        delta: DeltaTime::from_millis(1000. / 264.).unwrap(),
        state: Default::default(),
    };
    let suffix: Vec<_> = inputs
        .take(25277 - 24_400)
        .chain(std::iter::repeat_n(after_finish, 2850))
        .collect();

    // Evaluate 8 parallel copies concurrently across Rayon worker threads from the single shared checkpoint.
    let results: Vec<_> = (0..8usize)
        .into_par_iter()
        .map_init(
            || (root_checkpoint.clone_simulation().unwrap(), true),
            |(sim, fresh), _| {
                if !std::mem::replace(fresh, false) {
                    sim.restore_checkpoint(&root_checkpoint).unwrap();
                }
                let mut finish_frame = None;
                let mut pre_end_score = None;
                for (offset, input) in suffix.iter().enumerate() {
                    sim.step_headless(input).unwrap();
                    let events = sim.hooks().frame_events();
                    if events.contains(FrameEventFlags::FINISH_REACHED) {
                        finish_frame.get_or_insert(24_400 + offset);
                    }
                    if events.contains(FrameEventFlags::PRE_END) {
                        let obs = sim.sample_gameplay().unwrap();
                        let level = obs.world.as_ref().unwrap().level.as_ref().unwrap();
                        pre_end_score = Some(level.score + 200 * level.lives + 100);
                    }
                }
                let final_obs = sim.sample_gameplay().unwrap();
                (
                    finish_frame,
                    pre_end_score,
                    sim.hooks().timer_state(),
                    sim.hooks().checkpoints(),
                    final_obs.ball,
                )
            },
        )
        .collect();

    let (finish, score, timer, checkpoints, ball) = &results[0];
    assert_eq!(*finish, Some(25_276));
    assert_eq!(*score, Some(4741));
    assert!(ball.is_some());
    for entry in &results[1..] {
        assert_eq!(entry, &results[0]);
    }
    assert_eq!(*checkpoints, results[0].3);
    assert!(timer.sr_api_ms > 0.0);
}

#[test]
fn level12_multibody_random_rl_restore_checkpoint_is_panic_free_and_deterministic() {
    use ballance_core::input::InputState;
    use ballance_tas::tas::KeyBindings;

    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (mut resources, config) =
        load_for_headless_runtime(&assets, b"..", 12, GameplayRuntime::Rules).unwrap();
    player_hotfix::skip_opening(&mut resources).unwrap();
    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 12)
        .unwrap()
        .with_gameplay_runtime(GameplayRuntime::Rules)
        .unwrap();
    let mut bootstrap = Simulation::with_hooks(resources, config, hooks).unwrap();
    let startup = std::iter::repeat_with(|| {
        ballance_core::tas_support::startup_input(Duration::from_millis(1))
    })
    .take(20_000);
    advance_to_tas_start(&mut bootstrap, startup, |_| {}).unwrap();
    let mut sim = bootstrap.into_search().unwrap();

    let tas_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/tas/HS12_02b04d02b259.tas");
    let movie = Recording::decode(&std::fs::read(&tas_path).unwrap()).unwrap();
    let bindings = KeyBindings::default();
    let inputs: Vec<InputFrame> = movie
        .inputs(bindings, KeyboardSemantics::LegacyHeldOnly)
        .collect();
    let prefix = 34_000;
    for input in &inputs[..prefix] {
        sim.step_headless(input).unwrap();
    }

    let snapshot_state = |sim: &Simulation<ballance_core::tas_support::SearchTracker>| -> Vec<u64> {
        let mut out = Vec::new();
        for body in sim.physics_world().bodies() {
            out.push(u64::from(body.id));
            out.extend(body.position.into_iter().map(f64::to_bits));
            out.extend(body.orientation.into_iter().map(f64::to_bits));
            out.extend(body.velocity.into_iter().map(|v| u64::from(v.to_bits())));
            out.extend(
                body.angular_velocity
                    .into_iter()
                    .map(|v| u64::from(v.to_bits())),
            );
            out.push(u64::from(body.sleeping));
        }
        out
    };

    let root = sim.checkpoint().unwrap();
    for input in &inputs[prefix..prefix + 100] {
        sim.step_headless(input).unwrap();
    }
    let expected_after_100 = snapshot_state(&sim);
    sim.restore_checkpoint(&root).unwrap();

    // Deterministic xorshift64 random RL exploration with frequent restore_checkpoint
    // across root and retained child checkpoints.
    let mut rng: u64 = 0x517c_c1b7_2722_0a95;
    let mut next_u64 = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let delta = DeltaTime::from_millis(1000.0 / 264.0).unwrap();
    let mut retained_pool = Vec::new();
    for episode in 0..40usize {
        if episode % 3 == 0 || retained_pool.is_empty() {
            sim.restore_checkpoint(&root).unwrap();
        } else {
            let pick = (next_u64() as usize) % retained_pool.len();
            sim.restore_checkpoint(&retained_pool[pick]).unwrap();
        }
        let mut current = InputState::default();
        for step in 0..150usize {
            if step % 6 == 0 {
                let bits = next_u64();
                current = InputState::default();
                for (bit, scan_code) in bindings.movement.into_iter().enumerate() {
                    current
                        .keyboard
                        .set(scan_code, bits & (1 << bit) != 0, false);
                }
            }
            let frame = InputFrame {
                delta,
                state: current.clone(),
            };
            sim.step_headless(&frame).unwrap();
            if step == 40 || step == 100 {
                let child = sim.checkpoint().unwrap();
                if retained_pool.len() < 24 {
                    retained_pool.push(child);
                } else {
                    let slot = (next_u64() as usize) % retained_pool.len();
                    retained_pool[slot] = child;
                }
            }
        }
    }

    // Verify restoring root after heavy multi-body RL exploration stays 100% bit-exact.
    sim.restore_checkpoint(&root).unwrap();
    for input in &inputs[prefix..prefix + 100] {
        sim.runtime_state_mut().discard_execution_plan();
        sim.step_headless(input).unwrap();
    }
    assert_eq!(snapshot_state(&sim), expected_after_100);
}

#[test]
fn compiled_level_entry_restores_before_unload_and_mid_build() {
    use ballance_core::tas_support::PlayMinionMode;
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (mut sim, _) = ballance_tas::replay::bootstrap_headless(
        &assets,
        1,
        GameplayRuntime::Rules,
        Default::default(),
        PlayMinionMode::Original,
        true,
    )
    .unwrap();
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/SR01_e51759cef1e6.tas")).unwrap();
    let inputs: Vec<_> = movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .take(1000)
        .collect();
    let mut checkpoints = Vec::new();
    let mut expected = Vec::new();
    let mut events = Vec::new();
    #[cfg(feature = "runtime-profile")]
    ballance_host::profiling::start();
    for (index, input) in inputs.iter().enumerate() {
        if matches!(index, 0 | 12 | 60) {
            checkpoints.push((index, sim.checkpoint().unwrap()));
        }
        let frame = sim.step(input).unwrap();
        events.extend(frame.events.iter().map(|event| (index, event.name.clone())));
        expected.push(serde_json::to_vec(frame).unwrap());
    }
    #[cfg(feature = "runtime-profile")]
    {
        let report = serde_json::to_value(ballance_host::profiling::finish()).unwrap();
        for phase in [
            "sample_devices_and_media",
            "remove_destroyed",
            "apply_host_commands",
        ] {
            let item = report["phases"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["phase"] == phase)
                .unwrap();
            assert_eq!(item["calls"], 0, "{phase}");
        }
    }
    for (i, event) in [
        (101, "OnPostLoadLevel"),
        (102, "OnStartLevel"),
        (935, "OnCounterActive"),
    ] {
        assert!(events.contains(&(i, event.into())), "{events:?}");
    }
    {
        let scene = sim.runtime_state().scene().borrow();
        let table = scene.find_global(b"Logic_Scripts", 52).unwrap();
        assert!(scene.tables[&table].rows.is_empty());
        assert!(!scene.objects().any(|o| o.parameter_owner == Some(table)));
        let progress = sim.runtime_state().level_progress().unwrap();
        assert_eq!(progress.score_interval_ms, 500.);
        assert_eq!(progress.initial_score, 1000);
        assert_eq!(progress.initial_lives, 3);
        assert_eq!(progress.life_bonus, 200);
        // The compiler accounts for the legacy allocation order, without live rows.
        for name in [b"PH".as_slice(), b"Checkpoints", b"ResetPoints"] {
            let table = scene.find_global(name, 52).unwrap();
            assert!(scene.tables[&table].rows.is_empty(), "{name:?}");
            assert!(!scene.objects().any(|o| o.parameter_owner == Some(table)));
        }
        // The shared data table exists even when its HUD group and rows are omitted.
        assert!(scene.find_global(b"LifeBalls", 23).is_none());
        let icons = scene.find_global(b"LifeBalls", 52).unwrap();
        assert!(scene.tables[&icons].rows.is_empty());
        for name in [
            b"Sector_01".as_slice(),
            b"P_Box_01",
            b"PC_TwoFlames_01",
            b"SoundPreLoad",
            b"Menu_atmo",
        ] {
            assert!(!scene.objects().any(|o| o.name == name), "{name:?}");
        }
    }
    for (start, checkpoint) in checkpoints {
        sim.restore_checkpoint(&checkpoint).unwrap();
        for (i, input) in inputs.iter().enumerate().skip(start) {
            sim.runtime_state_mut().discard_execution_plan();
            let actual = serde_json::to_vec(sim.step(input).unwrap()).unwrap();
            assert_eq!(actual, expected[i], "restored at {start}, input {i}");
        }
    }
}

#[test]
fn headless_view_motion_and_hud_have_no_effect_on_player_or_life_awards() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (mut resources, mut config) =
        load_for_headless_runtime(&assets, b"..", 1, GameplayRuntime::Rules).unwrap();
    player_hotfix::skip_opening(&mut resources).unwrap();
    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 1)
        .unwrap()
        .with_gameplay_runtime(GameplayRuntime::Rules)
        .unwrap();
    let mut lean =
        Simulation::with_hooks(resources.clone(), config.clone(), hooks.clone()).unwrap();
    config.hud_render_bindings = true;
    config.visual_scripts = true;
    let mut visible = Simulation::with_hooks(resources, config, hooks).unwrap();
    for sim in [&mut lean, &mut visible] {
        let startup = std::iter::repeat_with(|| {
            ballance_core::tas_support::startup_input(Duration::from_millis(1))
        })
        .take(20_000);
        advance_to_tas_start(sim, startup, |_| {}).unwrap();
    }
    let movie = Recording::decode(include_bytes!(
        "../../results/level01-HS4741-25276/HS01-4741-25276.tas"
    ))
    .unwrap();
    for (i, input) in movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .take(4500)
        .enumerate()
    {
        let actual = lean.step(&input).unwrap();
        let expected = visible.step(&input).unwrap();
        assert_eq!(actual.ball, expected.ball, "input {i}");
        assert_eq!(
            actual.world.as_ref().and_then(|w| w.level.as_ref()),
            expected.world.as_ref().and_then(|w| w.level.as_ref()),
            "input {i}"
        );
    }
    for (sim, has_hud) in [(&lean, false), (&visible, true)] {
        assert_eq!(sim.gameplay_runtime_stats().unwrap().energy_life_grants, 1);
        assert_eq!(
            sim.runtime_state()
                .scene()
                .borrow()
                .find_global(b"LifeBalls", 23)
                .is_some(),
            has_hud
        );
    }
}

#[test]
fn native_map_rules_run_once_per_contact_and_survive_rollback() {
    use ballance_core::resources::{GameplayAction, MapRule, MechanismEvent, MechanismTrigger};

    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (mut resources, config) =
        load_for_headless_runtime(&assets, b"..", 1, GameplayRuntime::Rules).unwrap();
    player_hotfix::skip_opening(&mut resources).unwrap();
    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 1)
        .unwrap()
        .with_gameplay_runtime(GameplayRuntime::Rules)
        .unwrap();
    let mut stock =
        Simulation::with_hooks(resources.clone(), config.clone(), hooks.clone()).unwrap();
    let rule = MapRule {
        level: 1,
        sector: Some(1),
        source: None,
        on: MechanismTrigger::CheckpointTouched,
        action: GameplayAction::GrantLife,
    };
    resources.extend_map_rules([rule]).unwrap();
    let mut custom = Simulation::with_hooks(resources, config, hooks).unwrap();
    assert!(!stock.identity().settings.contains_key("map_rules_sha256"));
    assert!(custom.identity().settings.contains_key("map_rules_sha256"));
    assert!(
        stock
            .restore_checkpoint(&custom.checkpoint().unwrap())
            .is_err()
    );

    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/SR01_e51759cef1e6.tas")).unwrap();
    let inputs: Vec<_> = movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .collect();
    let mut runs = Vec::new();
    for (sim, expected_requests) in [(&mut stock, 42), (&mut custom, 44)] {
        let startup = std::iter::repeat_with(|| {
            ballance_core::tas_support::startup_input(Duration::from_millis(1))
        })
        .take(20_000);
        advance_to_tas_start(sim, startup, |_| {}).unwrap();
        let stats = sim.gameplay_runtime_stats().unwrap().clone();
        let mut contacts = Vec::new();
        let mut callbacks = Vec::new();
        let mut lives = Vec::new();
        let mut checkpoint = None;
        let mut handoff = Vec::new();
        for (index, input) in inputs.iter().enumerate().take(20587) {
            let frame = sim.step(input).unwrap();
            for callback in &frame.events {
                if callback.name.contains("Checkpoint") || callback.name == "OnLevelFinish" {
                    callbacks.push((index, callback.name.clone()));
                }
            }
            let state = sim.runtime_state();
            for event in state.mechanism_events() {
                if matches!(
                    event.trigger,
                    MechanismTrigger::CheckpointTouched | MechanismTrigger::FinishBoarded
                ) {
                    contacts.push((index, *event));
                }
            }
            if index == 7815 {
                checkpoint = Some(sim.checkpoint().unwrap());
            }
            if (7816..=7826).contains(&index) {
                handoff.push(state.level_progress().unwrap());
            }
            lives.push(state.level_progress().unwrap().lives);
        }
        assert!(
            sim.runtime_state()
                .scene()
                .borrow()
                .find_global(b"LifeBalls", 23)
                .is_none()
        );
        let end = sim.gameplay_runtime_stats().unwrap();
        assert_eq!(end.signals_sent - stats.signals_sent, expected_requests);
        assert_eq!(
            end.signal_deliveries - stats.signal_deliveries,
            expected_requests
        );
        assert_eq!(end.class_broadcasts, 0);
        let checkpoint_ids: Vec<_> = contacts.iter().map(|(_, e)| e.source.unwrap()).collect();
        assert_eq!(checkpoint_ids[0].0 + 1, checkpoint_ids[1].0);
        assert_eq!(checkpoint_ids[1].0 + 1, checkpoint_ids[2].0);
        assert_eq!(checkpoint_ids[3].0 + 1, checkpoint_ids[0].0);
        sim.restore_checkpoint(&checkpoint.unwrap()).unwrap();
        assert_eq!(
            sim.runtime_state().mechanism_events(),
            &[MechanismEvent {
                level: 1,
                sector: 1,
                source: Some(checkpoint_ids[0]),
                trigger: MechanismTrigger::CheckpointTouched
            }]
        );
        let before = sim.runtime_state().level_progress().unwrap();
        assert_eq!(before.sector, 1);
        for (i, expected) in handoff.into_iter().enumerate() {
            sim.runtime_state_mut().discard_execution_plan();
            sim.step_headless(&inputs[7816 + i]).unwrap();
            let current = sim.runtime_state().level_progress().unwrap();
            assert_eq!(current, expected);
            assert_eq!((current.previous_sector, current.sector), (1, 2));
            assert_ne!(current.respawn, before.respawn);
            if i == 0 {
                assert!(sim.runtime_state().mechanism_events().is_empty());
                assert_eq!(current.lives, lives[7816]);
            }
        }
        use MechanismTrigger::{CheckpointTouched, FinishBoarded};
        assert_eq!(
            contacts,
            [
                (7815, 1, CheckpointTouched),
                (11754, 2, CheckpointTouched),
                (14230, 3, CheckpointTouched),
                (20585, 4, FinishBoarded),
            ]
            .map(|(index, sector, trigger)| (
                index,
                MechanismEvent {
                    level: 1,
                    sector,
                    source: Some(checkpoint_ids[sector as usize - 1]),
                    trigger
                }
            ))
        );
        assert_eq!(
            callbacks,
            [
                (7816, "OnPreCheckpointReached"),
                (7826, "OnPostCheckpointReached"),
                (11755, "OnPreCheckpointReached"),
                (11765, "OnPostCheckpointReached"),
                (14231, "OnPreCheckpointReached"),
                (14239, "OnPostCheckpointReached"),
                (20586, "OnLevelFinish"),
            ]
            .map(|(index, name)| (index, name.to_string()))
        );
        runs.push(lives);
    }
    assert_eq!(runs[0][..=7815], runs[1][..=7815]);
    for (stock, custom) in runs[0][7816..].iter().zip(&runs[1][7816..]) {
        assert_eq!(stock + 1, *custom);
    }
}

#[test]
fn native_level_start_and_finish_do_not_depend_on_controller_names() {
    use ballance_core::tas_support::PlayMinionMode;

    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (mut resources, config) =
        load_for_headless_runtime(&assets, b"..", 1, GameplayRuntime::Rules).unwrap();
    player_hotfix::skip_opening(&mut resources).unwrap();
    for (resource, names) in [
        (
            "Gameplay",
            &[
                "Gameplay_Ingame",
                "Gameplay_SectorManager",
                "Gameplay_Sky",
                "Gameplay_Refresh",
                "Gameplay_Energy",
                "Gameplay_Events",
            ][..],
        ),
        ("Balls", &["Ball_LightningSphere", "Ball_Shadow"][..]),
        ("Sound", &["Sound_Manager", "Music_Manager"][..]),
        ("base", &["Loading_Manager", "Loading_Screen"][..]),
    ] {
        resources
            .prepare(resource, "rename native controllers", |scene| {
                for name in names {
                    let script = scene
                        .objects
                        .iter_mut()
                        .find(|object| object.name == name.as_bytes() && object.class == 8)
                        .unwrap_or_else(|| panic!("missing {resource}/{name}"));
                    script.name = format!("custom_{name}").into_bytes();
                }
                Ok(())
            })
            .unwrap();
    }

    let (mut sim, _) = ballance_tas::replay::bootstrap_headless_loaded(
        resources,
        config,
        1,
        GameplayRuntime::Rules,
        PlayMinionMode::Original,
    )
    .unwrap();
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/SR01_e51759cef1e6.tas")).unwrap();
    let finish = movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .position(|input| {
            sim.step(&input)
                .unwrap()
                .events
                .iter()
                .any(|e| e.name == "OnLevelFinish")
        });
    assert_eq!(finish, Some(20586));
}

#[test]
fn checkpoint_identity_distinguishes_same_named_scene_edits() {
    use ballance_host::assets::table::Cell;
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (base, config) =
        load_for_headless_runtime(&assets, b"..", 1, GameplayRuntime::Rules).unwrap();
    let with_points = |points| {
        let mut pack = base.clone();
        pack.prepare("Gameplay", "adjust score", |scene| {
            let energy = scene.find(b"Energy", 52)?;
            scene.tables.get_mut(&energy).unwrap().rows[0][2] = Cell::Integer(points);
            Ok(())
        })
        .unwrap();
        Simulation::new(pack, config.clone()).unwrap()
    };
    let a = with_points(1000);
    let checkpoint = a.checkpoint().unwrap();
    let mut b = with_points(2000);
    assert_ne!(a.identity(), b.identity());
    assert!(b.restore_checkpoint(&checkpoint).is_err());
    let mut c = with_points(1000);
    assert_eq!(a.identity(), c.identity());
    c.restore_checkpoint(&checkpoint).unwrap();
}

#[test]
fn instant_rewards_settle_on_the_counter_stop_and_survive_the_score_page() {
    use ballance_core::{simulation::ExtraRewardMode, tas_support::PlayMinionMode};
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (mut sim, _) = ballance_tas::replay::bootstrap_headless(
        &assets,
        1,
        GameplayRuntime::Rules,
        ExtraRewardMode::Instant,
        PlayMinionMode::Original,
        true,
    )
    .unwrap();
    let movie = Recording::decode(include_bytes!(
        "../../results/level01-HS4742-24996/HS01-4742-24996.tas"
    ))
    .unwrap();
    let mut stopped = None;
    for (index, input) in movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .enumerate()
    {
        let events = &sim.step(&input).unwrap().events;
        if index >= 24996 && events.iter().any(|e| e.name == "OnCounterInactive") {
            stopped = Some(index);
        }
        let progress = sim.runtime_state().level_progress().unwrap();
        assert_eq!(
            progress.result.map(|result| result.total()),
            stopped.map(|_| 4742),
            "input {index}"
        );
        if let Some(result) = progress.result {
            assert_eq!(
                (progress.score, progress.lives),
                (result.time_points, result.lives)
            );
        }
    }
    assert_eq!(stopped, Some(24999));
}

#[test]
fn repeated_sampling_keeps_bml_events_across_headless_steps_and_snapshots() {
    use ballance_core::{simulation::ExtraRewardMode, tas_support::PlayMinionMode};
    let (mut sim, _) = ballance_tas::replay::bootstrap_headless(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets"),
        1,
        GameplayRuntime::Rules,
        ExtraRewardMode::Simulate,
        PlayMinionMode::Original,
        true,
    )
    .unwrap();
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/HS01_6f53e941c213.tas")).unwrap();
    for (index, input) in movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .take(103)
        .enumerate()
    {
        sim.step_headless(&input).unwrap();
        if index < 101 {
            continue;
        }
        let name = if index == 101 {
            "OnPostLoadLevel"
        } else {
            "OnStartLevel"
        };
        let cp = sim.checkpoint().unwrap();
        let first = sim.sample_gameplay().unwrap();
        assert!(first.events.iter().any(|e| e.name == name));
        assert_eq!(first, sim.sample_gameplay().unwrap());
        sim.restore_checkpoint(&cp).unwrap();
        assert_eq!(first, sim.sample_gameplay().unwrap());
    }
}

#[test]
fn detaching_energy_invalidates_the_owner_index_and_warm_plan_before_rollback() {
    use ballance_core::{simulation::ExtraRewardMode, tas_support::PlayMinionMode};
    let (mut sim, _) = ballance_tas::replay::bootstrap_headless(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets"),
        1,
        GameplayRuntime::Rules,
        ExtraRewardMode::Simulate,
        PlayMinionMode::Original,
        true,
    )
    .unwrap();
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/HS01_6f53e941c213.tas")).unwrap();

    let mut inputs = movie.inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly);
    for input in inputs.by_ref().take(4391) {
        sim.step_headless(&input).unwrap();
    }
    let before = sim.checkpoint().unwrap();
    let (owner, id, epoch) = {
        let runtime = sim.runtime_state();
        let scene = runtime.scene().borrow();
        let id = scene
            .objects()
            .find(|o| o.name == b"Gameplay_Energy" && runtime.is_active(o.id))
            .unwrap()
            .id;
        (
            scene.script_owner(id).unwrap(),
            id,
            scene.activation_layout_epoch(),
        )
    };
    {
        let mut edit = sim.runtime_state_mut().edit_world();
        edit.scene.detach_script(owner, id).unwrap();
        assert_eq!(edit.scene.script_owner(id), None);
        assert_ne!(edit.scene.activation_layout_epoch(), epoch);
    }
    let after = sim.checkpoint().unwrap();
    let mut fresh = after.clone_simulation().unwrap();
    let suffix: Vec<_> = inputs.take(260).collect();
    let mut expected = Vec::new();
    for input in &suffix {
        let observation = sim.step(input).unwrap().clone();
        assert_eq!(observation, *fresh.step(input).unwrap());
        expected.push(observation);
    }
    sim.restore_checkpoint(&before).unwrap();
    assert_eq!(
        sim.runtime_state().scene().borrow().script_owner(id),
        Some(owner)
    );
    sim.step_headless(&suffix[0]).unwrap();
    sim.restore_checkpoint(&after).unwrap();
    for (input, obs) in suffix.iter().zip(expected) {
        assert_eq!(obs, *sim.step(input).unwrap());
    }
}

#[test]
fn one_crystal_can_drive_a_rule_and_a_stateful_mechanism_across_forks() {
    use ballance_core::resources::{
        GameplayAction, MapRule, Mechanism, MechanismContext, MechanismSpec, MechanismTrigger,
        ResourcePack,
    };
    struct Bonus;
    impl Mechanism for Bonus {
        fn activate(ctx: &mut MechanismContext<'_>) {
            ctx.state[0] += 1;
        }
        fn tick(ctx: &mut MechanismContext<'_>) {
            ctx.state[1] += 1;
            if ctx
                .events()
                .any(|e| e.trigger == MechanismTrigger::CrystalHit)
            {
                ctx.state[2] += 1;
                ctx.state[3] = 4;
            }
            if ctx.state[3] > 0 {
                ctx.state[3] -= 1;
                if ctx.state[3] == 0 {
                    ctx.emit(GameplayAction::GrantLife);
                }
            }
        }
        fn deactivate(ctx: &mut MechanismContext<'_>) {
            ctx.state[4] += 1;
        }
    }
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (mut resources, config) =
        load_for_headless_runtime(&assets, b"..", 1, GameplayRuntime::Rules).unwrap();
    player_hotfix::skip_opening(&mut resources).unwrap();
    let boot = |pack: ResourcePack| {
        let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 1)
            .unwrap()
            .with_gameplay_runtime(GameplayRuntime::Rules)
            .unwrap();
        let mut sim = Simulation::with_hooks(pack, config.clone(), hooks).unwrap();
        advance_to_tas_start(
            &mut sim,
            std::iter::repeat_with(|| {
                ballance_core::tas_support::startup_input(Duration::from_millis(1))
            })
            .take(20_000),
            |_| {},
        )
        .unwrap();
        sim
    };
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/HS01_6f53e941c213.tas")).unwrap();
    let inputs: Vec<_> = movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .take(9800)
        .collect();
    let mut stock = boot(resources.clone());
    let mut hits = vec![];
    let mut lives = vec![];
    for (i, input) in inputs.iter().enumerate() {
        stock.step_headless(input).unwrap();
        let state = stock.runtime_state();
        lives.push(state.level_progress().unwrap().lives);
        for event in state.mechanism_events() {
            if event.sector == 1 && event.trigger == MechanismTrigger::CrystalHit {
                hits.push((i, event.source.expect("crystals have a map placement")));
            }
        }
    }
    assert!(hits.len() >= 4, "{hits:?}");
    let (hit, source) = hits[2];
    assert!(hits.iter().filter(|(_, id)| *id == source).count() == 1);
    resources
        .extend_map_rules([MapRule {
            level: 1,
            sector: Some(1),
            source: Some(source),
            on: MechanismTrigger::CrystalHit,
            action: GameplayAction::GrantLife,
        }])
        .unwrap();
    let spec = MechanismSpec {
        key: "bonus".into(),
        version: 1,
        level: 1,
        sector: Some(1),
        source: Some(source),
        initial_state: vec![0; 5],
    };
    let mut other = resources.clone();
    other
        .register_mechanism::<Bonus>(MechanismSpec {
            version: 2,
            ..spec.clone()
        })
        .unwrap();
    resources.register_mechanism::<Bonus>(spec.clone()).unwrap();
    assert!(resources.register_mechanism::<Bonus>(spec).is_err());
    let mut sim = boot(resources);
    assert!(
        boot(other)
            .restore_checkpoint(&sim.checkpoint().unwrap())
            .is_err()
    );
    for (i, input) in inputs[..=hit].iter().enumerate() {
        sim.step_headless(input).unwrap();
        assert_eq!(
            sim.runtime_state().level_progress().unwrap().lives,
            lives[i]
        );
    }
    let state = sim.runtime_state().mechanism_state("bonus").unwrap();
    assert_eq!((state[0], state[2], state[3]), (1, 1, 3));
    let checkpoint = sim.checkpoint().unwrap();
    let mut fork = checkpoint.clone_simulation().unwrap();
    for (i, input) in inputs.iter().enumerate().skip(hit + 1) {
        sim.step_headless(input).unwrap();
        if i == hit + 1 || i == hit + 4 || i == inputs.len() - 1 {
            let grants = if i == hit + 1 { 1 } else { 2 };
            assert_eq!(
                sim.runtime_state().level_progress().unwrap().lives,
                lives[i] + grants,
                "input {i}"
            );
        }
    }
    let expected = sim
        .runtime_state()
        .mechanism_state("bonus")
        .unwrap()
        .to_vec();
    assert_eq!((expected[2], expected[4]), (1, 1));
    assert_ne!(
        fork.runtime_state().mechanism_state("bonus").unwrap(),
        expected
    );
    sim.restore_checkpoint(&checkpoint).unwrap();
    for input in &inputs[hit + 1..] {
        assert_eq!(sim.step(input).unwrap(), fork.step(input).unwrap());
    }
    assert_eq!(
        sim.runtime_state().mechanism_state("bonus").unwrap(),
        expected
    );
}
