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
    let after_finish = InputFrame {
        delta: DeltaTime::from_millis(1000. / 264.).unwrap(),
        state: Default::default(),
    };
    let suffix: Vec<_> = inputs
        .take(25277 - 24_400)
        .chain(std::iter::repeat_n(after_finish, 2850))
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
    let time = simulation.hooks().timer_state();
    simulation.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(simulation.next_frame(), start);
    for (index, (input, expected)) in suffix.iter().zip(expected).enumerate() {
        let observed = serde_json::to_vec(simulation.step(input).unwrap()).unwrap();
        assert_eq!(observed, expected, "frame {}", start + index as u64);
    }
    assert_eq!(simulation.hooks().timer_state(), time);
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
                let mut last_input = suffix[0].clone();
                for (offset, input) in suffix.iter().enumerate() {
                    sim.step_headless(input).unwrap();
                    last_input = input.clone();
                    let events = sim.hooks().frame_events();
                    if events.contains(FrameEventFlags::FINISH_REACHED) {
                        finish_frame.get_or_insert(24_400 + offset);
                    }
                    if events.contains(FrameEventFlags::PRE_END) {
                        let obs = sim.sample_gameplay(&last_input).unwrap();
                        let level = obs.world.as_ref().unwrap().level.as_ref().unwrap();
                        pre_end_score = Some(level.score + 200 * level.lives + 100);
                    }
                }
                let final_obs = sim.sample_gameplay(&last_input).unwrap().clone();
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
        sim.step_headless(input).unwrap();
    }
    assert_eq!(snapshot_state(&sim), expected_after_100);
}
