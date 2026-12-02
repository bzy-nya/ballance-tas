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
        "../../results/tas-search/level01/HS01-4741.tas"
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
        "../../results/tas-search/level01/HS01-4741.tas"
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
fn native_and_virtools_match_every_hs01_input_through_settlement() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let movie = Recording::decode(include_bytes!(
        "../../results/tas-search/level01/HS01-4741.tas"
    ))
    .unwrap();
    let (finish, settlement) = compare_recording(&assets, 1, &movie, 0);
    assert_eq!(finish, Some(25_276));
    let (score, lives) = settlement.expect("first level settlement");
    assert_eq!(score + 200 * lives + 100, 4741);
}

#[test]
fn native_map_assembly_matches_every_stock_level_before_play() {
    use ballance_host::assets::parameter::{StoredValue, Value};
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let input = InputFrame {
        delta: DeltaTime::from_hz(120.).unwrap(),
        state: Default::default(),
    };
    for level in 1..=13 {
        let start = |runtime| {
            let (mut pack, config) =
                load_for_headless_runtime(&assets, b"..", level, runtime).unwrap();
            player_hotfix::skip_opening(&mut pack).unwrap();
            let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, level)
                .unwrap()
                .with_gameplay_runtime(runtime)
                .unwrap();
            let mut sim = Simulation::with_hooks(pack, config, hooks).unwrap();
            for _ in 0..10_000 {
                if sim
                    .step(&input)
                    .unwrap()
                    .events
                    .iter()
                    .any(|e| e.name == "OnStartLevel")
                {
                    return sim;
                }
            }
            panic!("{runtime:?} did not start level {level}");
        };
        let original = start(GameplayRuntime::Virtools);
        let native = start(GameplayRuntime::Rules);
        assert_eq!(
            native.next_frame(),
            original.next_frame(),
            "start of level {level}"
        );
        for name in ["PH", "PH_Groups", "Checkpoints", "ResetPoints"] {
            let rows = |s: &Simulation<BmlCompatibility>| {
                let params = s.runtime_state().parameters();
                let scene = s.runtime_state().scene();
                let scene = scene.borrow();
                let id = scene.find_global(name.as_bytes(), 52).unwrap();
                let table = &scene.tables[&id];
                (0..table.rows.len())
                    .map(|row| {
                        (0..table.columns.len())
                            .map(|col| {
                                table
                                    .cell_value(row as i32, col as i32, &params)
                                    .unwrap()
                                    .map(|value| {
                                        if let StoredValue::Object(Some(id)) = value.stored {
                                            return Value::text(&scene.object(id).unwrap().name);
                                        }
                                        value
                                    })
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            };
            let (a, b) = (rows(&original), rows(&native));
            assert_eq!(a.len(), b.len(), "level {level} {name} rows");
            for (index, (a, b)) in a.iter().zip(b).enumerate() {
                assert_eq!(*a, b, "level {level} {name} row {index}");
            }
        }
    }
}

#[test]
#[ignore = "replays level 12 through the UFO finale"]
fn final_level_matches_virtools_after_the_recording_ends() {
    use ballance_tas::tas::{Buttons, TasFrame};
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/HS12_02b04d02b259.tas")).unwrap();
    let mut frames = movie.frames().to_vec();
    frames.extend(std::iter::repeat_n(
        TasFrame {
            keys: Buttons(0),
            delta: DeltaTime::from_millis(16.).unwrap(),
        },
        2400,
    ));
    let (finish, score) = compare_recording(
        &assets,
        12,
        &Recording::new(frames).unwrap(),
        movie.frames().len() - 60,
    );
    assert!(finish.is_some() && score.is_some());
}

#[test]
fn retail_ball_fragments_match_through_scatter_wind_and_reset() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let input = InputFrame {
        delta: DeltaTime::from_millis(16.).unwrap(),
        state: Default::default(),
    };
    let start = |runtime| {
        let (mut resources, config) =
            ballance_tas::environment::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
        player_hotfix::skip_opening(&mut resources).unwrap();
        let hooks = BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlus034, 1)
            .unwrap()
            .with_gameplay_runtime(runtime)
            .unwrap();
        let mut sim = Simulation::with_hooks(resources, config, hooks).unwrap();
        for _ in 0..1500 {
            if sim
                .step(&input)
                .unwrap()
                .events
                .iter()
                .any(|e| e.name == "OnStartLevel")
            {
                for _ in 0..20 {
                    sim.step(&input).unwrap();
                }
                return sim;
            }
        }
        panic!("level did not start");
    };
    let (mut original, mut native) = (
        start(GameplayRuntime::Virtools),
        start(GameplayRuntime::Rules),
    );
    for (family, expected_pieces) in [("Paper", 18), ("Stone", 17), ("Wood", 16)] {
        let group = format!("Ball_{family}_Pieces");
        let members = {
            let shared = original.runtime_state().scene();
            let scene = shared.borrow();
            let group = scene.find("Balls", group.as_bytes(), 23).unwrap();
            scene.object(group).unwrap().group.clone()
        };
        assert_eq!(members.len(), expected_pieces, "{family} fragments");
        let mut saw_fade = false;
        let mut saw_shadow = false;
        for frame in 0..290 {
            if frame == 4 {
                for sim in [&mut original, &mut native] {
                    let id = sim
                        .runtime_state()
                        .scene()
                        .borrow()
                        .find("Balls", b"Ball_LightningSphere", 8)
                        .unwrap();
                    sim.set_script_active(id, true, true).unwrap();
                }
            }
            if matches!(frame, 20 | 25 | 27) {
                for sim in [&mut original, &mut native] {
                    let shadow = sim
                        .runtime_state()
                        .scene()
                        .borrow()
                        .find("Balls", b"Ball_Shadow", 8)
                        .unwrap();
                    sim.set_script_active(shadow, frame != 25, frame != 25)
                        .unwrap();
                }
            }
            let action = match frame {
                0 => Some(format!("Ball_Explosion_{family}")),
                70 => Some(format!("Ball_ResetPieces_{family}")),
                _ => None,
            };
            if let Some(action) = action {
                for sim in [&mut original, &mut native] {
                    let id = sim
                        .runtime_state()
                        .scene()
                        .borrow()
                        .find("Balls", action.as_bytes(), 8)
                        .unwrap();
                    sim.set_script_active(id, true, true).unwrap();
                }
            }
            let events = original.step(&input).unwrap().events.clone();
            assert_eq!(events, native.step(&input).unwrap().events);
            compare_bodies(&original, &native, frame);
            compare_presentation(&original, &native, frame);
            if frame == 2 || frame == 289 {
                assert_eq!(
                    members
                        .iter()
                        .filter(|&&id| original.physics_world().body(id).is_ok())
                        .count(),
                    if frame == 2 { expected_pieces } else { 0 },
                    "{family} bodies at frame {frame}"
                );
            }
            let (a, b) = (
                original.runtime_state().scene().borrow(),
                native.runtime_state().scene().borrow(),
            );
            let shadow = |scene: &ballance_host::scene::SceneContext| {
                scene
                    .objects()
                    .filter(|o| o.resource == "Balls" && o.name == b"TT_SimpleShadow Material")
                    .map(|o| o.properties.clone())
                    .collect::<Vec<_>>()
            };
            let shadow_materials = shadow(&a);
            saw_shadow |= !shadow_materials.is_empty();
            assert_eq!(shadow_materials, shadow(&b), "ball shadow at {frame}");
            for (local, &id) in a.resources["Balls"].mapping.iter().enumerate() {
                let Ok(first) = a.object(id) else {
                    continue;
                };
                if !matches!(first.class, 30 | 33 | 39 | 41) {
                    continue;
                }
                let second = b.object(b.resolve("Balls", local as u32).unwrap()).unwrap();
                assert_eq!(
                    (first.hidden, first.matrix),
                    (second.hidden, second.matrix),
                    "{family} {} at {frame}",
                    String::from_utf8_lossy(&first.name)
                );
                let diffuse = first.properties.get("diffuse");
                assert_eq!(
                    diffuse,
                    second.properties.get("diffuse"),
                    "{family} {} color at {frame}",
                    String::from_utf8_lossy(&first.name)
                );
                if first.name.starts_with(b"Ball_Lightning") {
                    for property in [
                        "light_color",
                        "perspective_correction",
                        "texture_address_mode",
                    ] {
                        assert_eq!(
                            first.properties.get(property),
                            second.properties.get(property),
                            "{property} at {frame}"
                        );
                    }
                    let texture_local =
                        |s: &ballance_host::scene::SceneContext,
                         o: &ballance_host::scene::ContextObject| {
                            o.properties
                                .get("texture")
                                .and_then(|v| v.object_id().ok()?)
                                .and_then(|id| s.object(id).ok())
                                .map(|o| o.local)
                        };
                    assert_eq!(
                        texture_local(&a, first),
                        texture_local(&b, second),
                        "lightning texture at {frame}"
                    );
                }
                if frame > 70
                    && let Some(alpha) = diffuse
                        .and_then(|v| v.float_values().ok())
                        .and_then(|c| c.get(3).copied())
                {
                    saw_fade |= alpha > 0. && alpha < 1.;
                }
            }
        }
        assert!(saw_shadow, "the ball cast a shadow");
        assert!(saw_fade, "{family} materials faded before reset");
    }
}

#[test]
fn opening_matches_virtools_until_the_main_menu() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let start = |runtime| {
        let (pack, config) =
            ballance_tas::environment::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
        let hooks = BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlus034, 1)
            .unwrap()
            .with_gameplay_runtime(runtime)
            .unwrap();
        Simulation::with_hooks(pack, config, hooks).unwrap()
    };
    let (mut original, mut native) = (
        start(GameplayRuntime::Virtools),
        start(GameplayRuntime::Rules),
    );
    let mut saw_intro = false;
    let mut saw_movie = false;
    for index in 0..3_000 {
        let input = ballance_core::tas_support::startup_input(Duration::from_millis(
            [17, 14, 19][index % 3],
        ));
        let original_events = original.step(&input).unwrap().events.clone();
        assert_eq!(
            original_events,
            native.step(&input).unwrap().events,
            "opening events at {index}"
        );
        let a = original.runtime_state().scene();
        let b = native.runtime_state().scene();
        let (a, b) = (a.borrow(), b.borrow());
        compare_loading(&a, &b, index);
        assert_eq!(
            a.resources.contains_key("Intro"),
            b.resources.contains_key("Intro"),
            "intro load at {index}"
        );
        if let Some(scene) = a.resources.get("Intro") {
            saw_intro = true;
            for (&id, local) in scene.mapping.iter().zip(0_u32..) {
                let Ok(first) = a.object(id) else { continue };
                if !matches!(first.class, 13 | 27 | 30 | 31 | 55) {
                    continue;
                }
                let mapped = b.resolve("Intro", local).unwrap();
                let second = b.object(mapped).unwrap();
                assert_eq!(
                    (&first.name, first.hidden, &first.properties),
                    (&second.name, second.hidden, &second.properties),
                    "intro object {} at {index}",
                    String::from_utf8_lossy(&first.name)
                );
                saw_movie |= first.properties.contains_key("movie_file")
                    && first
                        .properties
                        .get("current_slot")
                        .is_some_and(|v| v.as_int().is_ok_and(|n| n > 0));
            }
        }
        drop((a, b));
        compare_presentation(&original, &native, index);
        if original_events.iter().any(|e| e.name == "OnPostStartMenu") {
            assert!(saw_intro && saw_movie, "intro and animated logo played");
            return;
        }
    }
    panic!("opening did not reach the main menu");
}

fn compare_loading(
    a: &ballance_host::scene::SceneContext,
    b: &ballance_host::scene::SceneContext,
    frame: usize,
) {
    for class in [27, 30] {
        let bar = |scene: &ballance_host::scene::SceneContext| {
            let id = scene.find_global(b"Ladebalken", class)?;
            let obj = scene.object(id).ok()?;
            Some((obj.hidden, obj.properties.clone()))
        };
        assert_eq!(bar(a), bar(b), "loading indicator class {class} at {frame}");
    }
    let registry = |scene: &ballance_host::scene::SceneContext| {
        let id = scene.find_global(b"RegisterNMO", 52)?;
        Some(scene.tables.get(&id)?.rows.clone())
    };
    assert_eq!(registry(a), registry(b), "loaded groups at {frame}");
    assert_eq!(a.fonts.len(), b.fonts.len(), "font count at {frame}");
    for (first, second) in a.fonts.iter().zip(&b.fonts) {
        assert_eq!(
            (&first.name, first.texture, &first.properties),
            (&second.name, second.texture, &second.properties),
            "registered font {} at {frame}",
            String::from_utf8_lossy(&first.name)
        );
    }
    for name in [
        b"Menu_HighscoreArrays".as_slice(),
        b"Keyboard",
        b"Keyboard_Strings",
        b"Menu_Start_ShowHide",
    ] {
        let table = |s: &ballance_host::scene::SceneContext| {
            s.find("Menu", name, 52)
                .ok()
                .and_then(|id| s.tables.get(&id))
                .map(|t| t.rows.clone())
        };
        assert_eq!(
            table(a),
            table(b),
            "menu table {} at {frame}",
            String::from_utf8_lossy(name)
        );
    }
}

fn compare_menu(
    a: &ballance_host::scene::SceneContext,
    b: &ballance_host::scene::SceneContext,
    frame: usize,
) {
    for name in [
        b"M_Main_But_1".as_slice(),
        b"M_Main_But_2",
        b"M_Main_But_3",
        b"M_Main_But_4",
        b"M_Main_But_5",
        b"M_Options_But_1",
        b"M_Options_But_2",
        b"M_Options_But_3",
        b"M_Options_But_Back",
        b"M_Options_Title",
        b"M_Pause_But_1",
        b"M_Pause_But_2",
        b"M_Pause_But_3",
        b"M_Pause_But_4",
        b"M_Pause_But_Back",
        b"M_End_But_1",
        b"M_End_But_2",
        b"M_End_But_3",
        b"M_End_But_4",
        b"M_End_But_5",
        b"M_Dead_But_1",
        b"M_Dead_But_2",
        b"M_YesNo_But_Yes",
        b"M_YesNo_But_No",
    ] {
        let view = |s: &ballance_host::scene::SceneContext| {
            let id = s.find_global(name, 27)?;
            let o = s.object(id).ok()?;
            let text = s
                .render_bindings
                .values()
                .filter(|v| v.target == id)
                .map(|v| {
                    (
                        v.inputs.clone(),
                        v.outputs.clone(),
                        v.proportional_text,
                        v.immediate,
                    )
                })
                .collect::<Vec<_>>();
            Some((o.hidden, o.properties.clone(), text))
        };
        assert_eq!(
            view(a),
            view(b),
            "{} at frame {frame}",
            String::from_utf8_lossy(name)
        );
    }
    for name in [
        b"Menu_Main_ShowHide".as_slice(),
        b"Menu_ScriptParameters",
        b"Menu_Options_ShowHide",
        b"Menu_Pause_ShowHide",
        b"Menu_End_ShowHide",
    ] {
        let rows = |s: &ballance_host::scene::SceneContext| {
            s.find_global(name, 52)
                .and_then(|id| s.tables.get(&id))
                .map(|t| t.rows.clone())
        };
        assert_eq!(
            rows(a),
            rows(b),
            "{} at frame {frame}",
            String::from_utf8_lossy(name)
        );
    }
}

fn manual_menu(level: u8, runtime: GameplayRuntime) -> Simulation<BmlCompatibility> {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (mut pack, config) =
        ballance_tas::environment::load_for_runtime(&assets, b"..", level, runtime).unwrap();
    player_hotfix::skip_opening(&mut pack).unwrap();
    let hooks = BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlus034, level)
        .unwrap()
        .with_manual_menu()
        .with_gameplay_runtime(runtime)
        .unwrap();
    Simulation::with_hooks(pack, config, hooks).unwrap()
}

fn menu_button(s: &ballance_host::scene::SceneContext, name: &[u8]) -> Option<[f32; 2]> {
    let id = s.find_global(name, 27)?;
    let [l, t, r, b] = s.rect_2d(id).ok()?;
    let pos = [(l + r) * 0.5, (t + b) * 0.5];
    (s.pick_2d(pos).ok()? == Some(id)).then_some(pos)
}

#[test]
fn debug_display_and_exit_shortcut() {
    use ballance_host::assets::parameter::Value;
    let input = |key| {
        let mut frame = InputFrame {
            delta: DeltaTime::from_hz(60.).unwrap(),
            state: Default::default(),
        };
        if let Some(key) = key {
            frame.state.keyboard.set(key, true, false);
        }
        frame
    };
    for runtime in [GameplayRuntime::Virtools, GameplayRuntime::Rules] {
        let mut game = manual_menu(1, runtime);
        for _ in 0..600 {
            game.step(&input(None)).unwrap();
        }
        let (debug, settings) = {
            let scene = game.runtime_state().scene().borrow();
            (
                scene.find_global(b"Debug_Info", 8).unwrap(),
                scene.find_global(b"GameSettings", 52).unwrap(),
            )
        };
        for enabled in [false, true] {
            {
                let state = game.runtime_state();
                state
                    .scene()
                    .borrow_mut()
                    .tables
                    .get_mut(&settings)
                    .unwrap()
                    .set_cell(0, 7, &Value::truth(enabled), state.parameters())
                    .unwrap();
            }
            game.set_script_active(debug, true, true).unwrap();
            game.step(&input(None)).unwrap();
            game.step(&input(Some(0x58))).unwrap();
            assert_eq!(
                game.runtime_state().scene().borrow().exit_requested(),
                enabled,
                "{runtime:?} F12"
            );
            if runtime == GameplayRuntime::Rules && !enabled {
                for (key, prefix) in [(0x3b, b"FPS:".as_slice()), (0x3c, b"Textures:")] {
                    for pressed in [true, false] {
                        game.step(&input(None)).unwrap();
                        game.step(&input(Some(key))).unwrap();
                        game.step(&input(Some(key))).unwrap();
                        let visible = game.runtime_state().scene().borrow().objects().any(|o| {
                            !o.hidden
                                && o.class == 29
                                && o.properties
                                    .get("text")
                                    .and_then(|v| v.string().ok())
                                    .is_some_and(|t| t.starts_with(prefix))
                        });
                        assert_eq!(visible, pressed);
                    }
                }
            }
        }
    }
}

/// Exercise mouse focus, keyboard wrapping, cancellation and confirmation on both backends.
#[test]
fn main_menu_inputs_and_exit_dialog_match_virtools() {
    let start = |runtime| manual_menu(1, runtime);
    let (mut original, mut native) = (
        start(GameplayRuntime::Virtools),
        start(GameplayRuntime::Rules),
    );
    let mut start_frame = None;
    let mut dialogs = 0;
    let mut dialog_shown = false;
    for frame in 0..2400 {
        let mut input = InputFrame {
            delta: DeltaTime::from_hz(120.).unwrap(),
            state: Default::default(),
        };
        let age = start_frame.map(|f| frame - f).unwrap_or_default();
        {
            let s = original.runtime_state().scene().borrow();
            let cursor = |name: &[u8]| {
                let id = s.find_global(name, 27)?;
                let [l, t, r, b] = s.rect_2d(id).ok()?;
                let pos = [(l + r) * 0.5, (t + b) * 0.5];
                (s.pick_2d(pos).ok()? == Some(id)).then_some(pos)
            };
            if start_frame.is_none() && cursor(b"M_Main_But_1").is_some() {
                start_frame = Some(frame);
            }
            if let Some(key) = match age {
                4 | 9 => Some(200),
                6 | 11 => Some(208),
                26 | 44 | 60 => Some(1),
                19 => Some(28),
                _ => None,
            } {
                input.state.keyboard.set(key, true, false);
            }
            if (15..20).contains(&age) {
                input.state.mouse.absolute_position = cursor(b"M_Main_But_3");
            }
            if age == 72 && dialogs == 1 {
                input.state.mouse.absolute_position = cursor(b"M_Main_But_5");
                input.state.mouse.buttons = 1;
            }
            let visible = cursor(b"M_YesNo_But_Yes").is_some();
            if visible && !dialog_shown {
                dialogs += 1;
            }
            dialog_shown = visible;
            if age > 82 && dialogs >= 2 && visible {
                input.state.mouse.absolute_position = cursor(b"M_YesNo_But_Yes");
                input.state.mouse.buttons = u32::from(age % 4 == 0);
            }
        }
        let events = original.step(&input).unwrap().events.clone();
        assert_eq!(
            events,
            native.step(&input).unwrap().events,
            "menu callbacks at {frame}, input {age}"
        );
        let (a, b) = (
            original.runtime_state().scene().borrow(),
            native.runtime_state().scene().borrow(),
        );
        compare_menu(&a, &b, frame);
        if events.iter().any(|e| e.name == "OnExitGame") {
            assert_eq!(dialogs, 2);
            return;
        }
    }
    panic!("expected to cancel then confirm exit, dialogs={dialogs}");
}

/// Open the pause menu during play, visit Options, resume, and exercise the
/// end- and game-over screens for both the first and last retail level.
#[test]
fn pause_and_end_menus_match_virtools() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    for level in [1, 13] {
        let start = |runtime| {
            let (mut pack, config) =
                ballance_tas::environment::load_for_runtime(&assets, b"..", level, runtime)
                    .unwrap();
            player_hotfix::skip_opening(&mut pack).unwrap();
            let hooks = BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlus034, level)
                .unwrap()
                .with_gameplay_runtime(runtime)
                .unwrap();
            Simulation::with_hooks(pack, config, hooks).unwrap()
        };
        let (mut orig, mut native) = (
            start(GameplayRuntime::Virtools),
            start(GameplayRuntime::Rules),
        );
        let mut anchor = None;
        let mut visited = [false; 4];
        for frame in 0..4000 {
            let mut input = InputFrame {
                delta: DeltaTime::from_hz(120.).unwrap(),
                state: Default::default(),
            };
            let age = anchor.map(|f| frame - f).unwrap_or_default();
            if [50, 80, 90].contains(&age) {
                input.state.keyboard.set(1, true, false);
            }
            if age == 60 {
                let scene = orig.runtime_state().scene();
                let s = scene.borrow();
                let id = s.find_global(b"M_Pause_But_3", 27).unwrap();
                let [x1, y1, x2, y2] = s.rect_2d(id).unwrap();
                input.state.mouse.absolute_position = Some([(x1 + x2) * 0.5, (y1 + y2) * 0.5]);
                input.state.mouse.buttons = 1;
            }
            if age == 160 || age == 180 {
                let target = if age == 160 {
                    b"Menu_End".as_slice()
                } else {
                    b"Menu_Dead"
                };
                for sim in [&mut orig, &mut native] {
                    let scene = sim.runtime_state().scene();
                    let id = scene.borrow().find_global(target, 8).unwrap();
                    sim.set_script_active(id, true, true).unwrap();
                }
            }
            let events = orig.step(&input).unwrap().events.clone();
            assert_eq!(
                events,
                native.step(&input).unwrap().events,
                "level {level}, frame {frame}, input {age}"
            );
            let a = orig.runtime_state().scene();
            let b = native.runtime_state().scene();
            let (a, b) = (a.borrow(), b.borrow());
            compare_menu(&a, &b, frame);
            if events.iter().any(|e| e.name == "OnCounterActive") && anchor.is_none() {
                anchor = Some(frame);
            }
            for (v, name) in visited.iter_mut().zip([
                b"M_Pause_But_1".as_slice(),
                b"M_Options_But_1",
                b"M_End_But_1",
                b"M_Dead_But_1",
            ]) {
                *v |= a
                    .find_global(name, 27)
                    .is_some_and(|id| a.visible_2d(id).unwrap());
            }
            if age == 200 {
                break;
            }
        }
        assert_eq!(
            visited, [true; 4],
            "pause, options, end and game-over visited on level {level}"
        );
    }
}

/// Finishing and losing a last life arm independent transitions, even on one tick.
#[test]
fn overlapping_finish_and_game_over_match_virtools() {
    use ballance_core::{
        Result,
        observation::Observation,
        resources::ResourcePack,
        simulation::{FrameContext, SimulationHooks},
    };
    use ballance_host::{
        action::FlowPoint,
        host::{Command, LevelEvent, RuntimeContext},
        scene::{Message, Recipient},
    };
    struct Endings {
        bml: BmlCompatibility,
        queue: Vec<Command>,
        age: Option<u32>,
        gap: u32,
    }
    impl SimulationHooks for Endings {
        fn prepare_resources(&mut self, p: &mut ResourcePack) -> Result<()> {
            self.bml.prepare_resources(p)
        }
        fn after_load(&mut self, r: &RuntimeContext<'_>) -> Result<()> {
            self.bml.after_load(r)
        }
        fn trace_unbound_flow(&self) -> bool {
            self.bml.trace_unbound_flow()
        }
        fn flow(&mut self, point: FlowPoint, r: &RuntimeContext<'_>) -> Result<()> {
            self.bml.flow(point, r)
        }
        fn level_event(&mut self, e: LevelEvent, r: &RuntimeContext<'_>) -> Result<()> {
            self.bml.level_event(e, r)
        }
        fn before_scripts(&mut self, f: FrameContext<'_>) -> Result<()> {
            self.bml.before_scripts(f)
        }
        fn after_physics(&mut self, f: FrameContext<'_>) -> Result<()> {
            if let Some(age) = &mut self.age {
                *age += 1;
                for (at, kind) in [
                    (80, b"Level_Finish".as_slice()),
                    (80 + self.gap, b"Game Over"),
                ] {
                    if *age == at {
                        let group = f
                            .scene
                            .borrow()
                            .find("Gameplay", b"All_Gameplay", 23)
                            .unwrap();
                        self.queue.push(Command::Send(Message {
                            kind: kind.to_vec(),
                            sender: None,
                            recipient: Recipient::Single(group),
                            values: vec![],
                        }));
                    }
                }
            }
            self.bml.after_physics(f)
        }
        fn commands(&mut self) -> Vec<Command> {
            let mut q = self.bml.commands();
            q.append(&mut self.queue);
            q
        }
        fn observe(&mut self, frame: &mut Observation) -> Result<()> {
            self.bml.observe(frame)?;
            if self.age.is_none() && frame.events.iter().any(|e| e.name == "OnCounterActive") {
                self.age = Some(0);
            }
            Ok(())
        }
    }
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    for gap in [0, 3] {
        let start = |runtime| {
            let (mut pack, config) =
                ballance_tas::environment::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
            player_hotfix::skip_opening(&mut pack).unwrap();
            let bml = BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlus034, 1)
                .unwrap()
                .with_gameplay_runtime(runtime)
                .unwrap();
            Simulation::with_hooks(
                pack,
                config,
                Endings {
                    bml,
                    queue: vec![],
                    age: None,
                    gap,
                },
            )
            .unwrap()
        };
        let (mut a, mut b) = (
            start(GameplayRuntime::Virtools),
            start(GameplayRuntime::Rules),
        );
        let input = InputFrame {
            delta: DeltaTime::from_hz(120.).unwrap(),
            state: Default::default(),
        };
        let mut seen = Vec::new();
        for frame in 0..6000 {
            let events = a.step(&input).unwrap().events.clone();
            assert_eq!(
                events,
                b.step(&input).unwrap().events,
                "gap {gap}, frame {frame}"
            );
            for event in events {
                if matches!(event.name.as_str(), "OnLevelFinish" | "OnGameOver") {
                    seen.push(event.name);
                }
            }
            if a.hooks().age.is_some_and(|n| n > 1800) {
                break;
            }
        }
        assert!(
            seen.iter().any(|e| e == "OnLevelFinish") && seen.iter().any(|e| e == "OnGameOver"),
            "events {seen:?}, age {:?}",
            a.hooks().age
        );
    }
}

/// Browse both ends of the level list, then return to the home menu.
#[test]
fn high_scores_match_virtools() {
    let start = |runtime| manual_menu(1, runtime);
    let (mut orig, mut native) = (
        start(GameplayRuntime::Virtools),
        start(GameplayRuntime::Rules),
    );
    let mut anchor = None;
    let mut titles = std::collections::BTreeSet::new();
    for frame in 0..2400 {
        let mut input = InputFrame {
            delta: DeltaTime::from_hz(120.).unwrap(),
            state: Default::default(),
        };
        let age = anchor.map(|f| frame - f).unwrap_or_default();
        {
            let a = orig.runtime_state().scene().borrow();
            if let Some(id) = a.find_global(b"M_Main_But_2", 27)
                && let Ok([l, t, r, b]) = a.rect_2d(id)
            {
                let point = [(l + r) * 0.5, (t + b) * 0.5];
                if a.pick_2d(point).unwrap() == Some(id) {
                    anchor.get_or_insert(frame);
                    if age == 5 {
                        input.state.mouse.absolute_position = Some(point);
                        input.state.mouse.buttons = 1;
                    }
                }
            }
        }
        if let Some(key) = match age {
            12 | 18 => Some(203),
            15 => Some(205),
            22 => Some(1),
            _ => None,
        } {
            input.state.keyboard.set(key, true, false);
        }
        assert_eq!(
            orig.step(&input).unwrap().events,
            native.step(&input).unwrap().events,
            "events at {frame}"
        );
        if anchor.is_none() {
            continue;
        }
        let (a, b) = (
            orig.runtime_state().scene().borrow(),
            native.runtime_state().scene().borrow(),
        );
        let (ap, bp) = (
            orig.runtime_state().parameters(),
            native.runtime_state().parameters(),
        );
        for obj in a
            .objects()
            .filter(|o| o.class == 27 && o.name.starts_with(b"M_Highscore_"))
        {
            let other = b.object(obj.id).unwrap();
            assert_eq!(
                (obj.hidden, &obj.properties),
                (other.hidden, &other.properties),
                "{} at {frame}",
                String::from_utf8_lossy(&obj.name)
            );
            let labels =
                |s: &ballance_host::scene::SceneContext,
                 p: &ballance_host::scene::parameters::ParameterGraph| {
                    s.render_bindings
                        .values()
                        .filter(|r| r.target == obj.id)
                        .map(|r| (p.read(r.inputs[1]).unwrap(), p.read(r.inputs[4]).unwrap()))
                        .collect::<Vec<_>>()
                };
            let values = labels(&a, ap);
            assert_eq!(
                values,
                labels(&b, bp),
                "{} values at {frame}",
                String::from_utf8_lossy(&obj.name)
            );
            if obj.name == b"M_Highscore_Title"
                && !obj.hidden
                && let Some((text, _)) = values.first()
            {
                titles.insert(text.string().unwrap().to_vec());
            }
        }
        if age > 30 {
            assert!(
                titles.len() >= 2,
                "expected to browse high scores, saw {titles:?}"
            );
            return;
        }
    }
    panic!("high scores never opened");
}

/// Change and preview the volume, accept the setting, then cancel another edit.
#[test]
fn sound_settings_match_virtools() {
    let (mut orig, mut native) = (
        manual_menu(1, GameplayRuntime::Virtools),
        manual_menu(1, GameplayRuntime::Rules),
    );
    let mut stage = 0;
    let mut anchor = 0;
    let mut opening_volume = None;
    let mut choices = std::collections::BTreeSet::new();
    for frame in 0..500 {
        let mut input = InputFrame {
            delta: DeltaTime::from_hz(120.).unwrap(),
            state: Default::default(),
        };
        let mut age = frame - anchor;
        {
            let s = orig.runtime_state().scene().borrow();
            match stage {
                0 | 1 | 3 => {
                    let name = if stage == 0 {
                        b"M_Main_But_3".as_slice()
                    } else {
                        b"M_Options_But_3"
                    };
                    if let Some(point) = menu_button(&s, name) {
                        input.state.mouse.absolute_position = Some(point);
                        if age >= 4 {
                            input.state.mouse.buttons = 1;
                            stage += 1;
                            anchor = frame;
                        }
                    }
                }
                2 | 4 => {
                    let Some(field) = s.find_global(b"M_Opt_Sound_VolField", 27) else {
                        continue;
                    };
                    if !s.visible_2d(field).unwrap() {
                        anchor = frame;
                        age = 0;
                    }
                    let key = match age {
                        4 | 6 => Some(203),
                        8 => Some(205),
                        10 if stage == 2 => Some(208),
                        13 if stage == 2 => Some(28),
                        13 if stage == 4 => Some(1),
                        _ => None,
                    };
                    if let Some(key) = key {
                        input.state.keyboard.set(key, true, false);
                    }
                    if age == 13 {
                        stage += 1;
                        anchor = frame;
                    }
                }
                _ => {}
            }
        }
        assert_eq!(
            orig.step(&input).unwrap().events,
            native.step(&input).unwrap().events,
            "events at {frame}"
        );
        let (a, b) = (
            orig.runtime_state().scene().borrow(),
            native.runtime_state().scene().borrow(),
        );
        let (ap, bp) = (
            orig.runtime_state().parameters(),
            native.runtime_state().parameters(),
        );
        for obj in a
            .objects()
            .filter(|o| o.class == 27 && o.name.starts_with(b"M_Opt_Sound_"))
        {
            let other = b.object(obj.id).unwrap();
            assert_eq!(
                (obj.hidden, &obj.properties),
                (other.hidden, &other.properties),
                "{} at {frame}, stage {stage}, age {age}",
                String::from_utf8_lossy(&obj.name)
            );
            let labels =
                |s: &ballance_host::scene::SceneContext,
                 p: &ballance_host::scene::parameters::ParameterGraph| {
                    s.render_bindings
                        .values()
                        .filter(|r| r.target == obj.id)
                        .map(|r| (p.read(r.inputs[1]).unwrap(), p.read(r.inputs[4]).unwrap()))
                        .collect::<Vec<_>>()
                };
            let rows = labels(&a, ap);
            assert_eq!(
                rows,
                labels(&b, bp),
                "{} at {frame}",
                String::from_utf8_lossy(&obj.name)
            );
            if obj.name == b"M_Opt_Sound_VolText"
                && !obj.hidden
                && let Some((text, _)) = rows.first()
            {
                choices.insert(text.string().unwrap().to_vec());
            }
        }
        for name in [b"Menu_dong".as_slice(), b"Menu_atmo"] {
            if let Some(id) = a.find_global(name, 24)
                && let Some(x) = a.sounds.get(&id)
            {
                let y = &b.sounds[&id];
                assert_eq!(
                    (x.gain, x.playing, x.position_ms),
                    (y.gain, y.playing, y.position_ms),
                    "{} at {frame}",
                    String::from_utf8_lossy(name)
                );
            }
        }
        if let Some(id) = a.find_global(b"DB_Options", 52) {
            let value = a.tables[&id].cell_value(0, 0, &ap).unwrap().unwrap();
            assert_eq!(
                Some(value.clone()),
                b.tables[&id].cell_value(0, 0, &bp).unwrap(),
                "saved volume at {frame}"
            );
            if stage == 2 {
                opening_volume.get_or_insert(value.clone());
            }
            if stage == 5 && age > 4 {
                assert!(choices.len() >= 3);
                assert_ne!(Some(value), opening_volume);
                return;
            }
        }
    }
    panic!("sound options stopped at stage {stage}");
}

/// Exercise both display-mode changes and discarding edits, including the one-frame mode reset.
#[test]
fn graphics_settings_match_virtools() {
    let mut original = manual_menu(1, GameplayRuntime::Virtools);
    let mut native = manual_menu(1, GameplayRuntime::Rules);
    let mut stage = 0;
    let mut age = 0;
    let mut resolutions = std::collections::BTreeSet::new();
    for frame in 0..500 {
        let mut input = InputFrame {
            delta: DeltaTime::from_hz(120.).unwrap(),
            state: Default::default(),
        };
        age += 1;
        {
            let s = original.runtime_state().scene().borrow();
            match stage {
                0 | 1 | 3 => {
                    let button = if stage == 0 {
                        b"M_Main_But_3".as_slice()
                    } else {
                        b"M_Options_But_1"
                    };
                    if let Some(pos) = menu_button(&s, button) {
                        input.state.mouse.absolute_position = Some(pos);
                        if age >= 4 {
                            input.state.mouse.buttons = 1;
                            stage += 1;
                            age = 0;
                        }
                    }
                }
                2 | 4 => {
                    if !s
                        .find_global(b"M_Opt_Gra_ResText", 27)
                        .is_some_and(|id| s.visible_2d(id).unwrap())
                    {
                        age = 0;
                    }
                    let key = match age {
                        4 | 8 | 12 | 16 => Some(205),
                        6 | 13 | 18 => Some(203),
                        10 | 14 | 20 => Some(208),
                        22 if stage == 2 => Some(28),
                        22 => Some(1),
                        _ => None,
                    };
                    if let Some(key) = key {
                        input.state.keyboard.set(key, true, false);
                    }
                    if age == 22 {
                        stage += 1;
                        age = 0;
                    }
                }
                _ => {}
            }
        }
        let events = original.step(&input).unwrap().events.clone();
        assert_eq!(
            events,
            native.step(&input).unwrap().events,
            "events at {frame}"
        );
        let (a, b) = (
            original.runtime_state().scene().borrow(),
            native.runtime_state().scene().borrow(),
        );
        let (ap, bp) = (
            original.runtime_state().parameters(),
            native.runtime_state().parameters(),
        );
        assert_eq!(
            (&a.timing, a.system.current_mode),
            (&b.timing, b.system.current_mode),
            "screen timing at {frame}"
        );
        for obj in a
            .objects()
            .filter(|o| o.class == 27 && o.name.starts_with(b"M_Opt_Gra"))
        {
            let other = b.object(obj.id).unwrap();
            let name = String::from_utf8_lossy(&obj.name);
            assert_eq!(
                (obj.hidden, &obj.properties),
                (other.hidden, &other.properties),
                "{name} at {frame}, stage {stage}, age {age}"
            );
            let labels =
                |s: &ballance_host::scene::SceneContext,
                 p: &ballance_host::scene::parameters::ParameterGraph| {
                    s.render_bindings
                        .values()
                        .filter(|r| r.target == obj.id)
                        .map(|r| (p.read(r.inputs[1]).unwrap(), p.read(r.inputs[4]).unwrap()))
                        .collect::<Vec<_>>()
                };
            let rendered = labels(&a, ap);
            assert_eq!(rendered, labels(&b, bp), "{name} text at {frame}");
            if obj.name == b"M_Opt_Gra_ResText"
                && !obj.hidden
                && let Some((v, _)) = rendered.first()
            {
                resolutions.insert(v.string().unwrap().to_vec());
            }
        }
        for (name, col) in [
            (b"GameSettings".as_slice(), 1),
            (b"DB_Options", 1),
            (b"DB_Options", 10),
        ] {
            if let Some(id) = a.find_global(name, 52) {
                assert_eq!(
                    a.tables[&id].cell_value(0, col, &ap).unwrap(),
                    b.tables[&id].cell_value(0, col, &bp).unwrap(),
                    "setting {col} at {frame}"
                );
            }
        }
        if stage == 5 && age > 4 && menu_button(&a, b"M_Options_But_1").is_some() {
            assert!(resolutions.len() >= 2);
            return;
        }
    }
    panic!("graphics stopped at stage {stage}");
}

#[test]
fn key_settings_match_virtools() {
    let mut original = manual_menu(1, GameplayRuntime::Virtools);
    let mut native = manual_menu(1, GameplayRuntime::Rules);
    let mut stage = 0;
    let mut age = 0;
    let mut found = std::collections::BTreeSet::new();
    for frame in 0..500 {
        let mut input = InputFrame {
            delta: DeltaTime::from_hz(120.).unwrap(),
            state: Default::default(),
        };
        age += 1;
        {
            let s = original.runtime_state().scene().borrow();
            match stage {
                0 | 1 | 3 => {
                    let name = if stage == 0 {
                        b"M_Main_But_3".as_slice()
                    } else {
                        b"M_Options_But_2"
                    };
                    if let Some(pos) = menu_button(&s, name) {
                        input.state.mouse.absolute_position = Some(pos);
                        if age >= 4 {
                            input.state.mouse.buttons = 1;
                            stage += 1;
                            age = 0;
                        }
                    }
                }
                2 | 4 => {
                    if !s
                        .find_global(b"M_Opt_Keys_Title", 27)
                        .is_some_and(|id| s.visible_2d(id).unwrap())
                    {
                        age = 0;
                    }
                    if matches!(age, 3..=5) {
                        // The key text sits over the right side of the field.
                        let id = s.find_global(b"M_Opt_Keys_Field1", 27).unwrap();
                        let [l, t, r, b] = s.rect_2d(id).unwrap();
                        let pos = [l + (r - l) * 0.05, (t + b) * 0.5];
                        assert_eq!(s.pick_2d(pos).unwrap(), Some(id));
                        input.state.mouse.absolute_position = Some(pos);
                        if age == 5 {
                            input.state.mouse.buttons = 1;
                        }
                    }
                    let key = match age {
                        9 => Some(if stage == 2 { 17 } else { 30 }),
                        13 | 16 | 19 | 22 | 25 | 28 | 36 if stage == 2 => Some(208),
                        31 if stage == 2 => Some(205),
                        34 if stage == 2 => Some(203),
                        40 if stage == 2 => Some(28),
                        40 => Some(1),
                        _ => None,
                    };
                    if let Some(k) = key {
                        input.state.keyboard.set(k, true, false);
                    }
                    if age == 40 {
                        stage += 1;
                        age = 0;
                    }
                }
                _ => {}
            }
        }
        let ev = original.step(&input).unwrap().events.clone();
        assert_eq!(ev, native.step(&input).unwrap().events, "events at {frame}");
        let (a, b) = (
            original.runtime_state().scene().borrow(),
            native.runtime_state().scene().borrow(),
        );
        let (ap, bp) = (
            original.runtime_state().parameters(),
            native.runtime_state().parameters(),
        );
        for obj in a
            .objects()
            .filter(|o| o.class == 27 && o.name.starts_with(b"M_Opt_Keys_"))
        {
            let oth = b.object(obj.id).unwrap();
            assert_eq!(
                (obj.hidden, &obj.properties),
                (oth.hidden, &oth.properties),
                "{} at {frame}, stage {stage}, age {age}",
                String::from_utf8_lossy(&obj.name)
            );
            let text =
                |s: &ballance_host::scene::SceneContext,
                 p: &ballance_host::scene::parameters::ParameterGraph| {
                    s.render_bindings
                        .values()
                        .filter(|r| r.target == obj.id)
                        .map(|r| (p.read(r.inputs[1]).unwrap(), p.read(r.inputs[4]).unwrap()))
                        .collect::<Vec<_>>()
                };
            assert_eq!(
                text(&a, ap),
                text(&b, bp),
                "{} text at {frame}",
                String::from_utf8_lossy(&obj.name)
            );
        }
        for name in [
            b"Keyboard".as_slice(),
            b"Keyboard_Strings",
            b"Keyboard_Backup",
            b"Keyboard_Strings_Backup",
            b"DB_Options",
            b"Menu_Opt_Gra_Keys",
        ] {
            if let Some(id) = a.find_global(name, 52) {
                let tab = &a.tables[&id];
                for row in 0..tab.rows.len() as i32 {
                    for col in 0..tab.columns.len() as i32 {
                        let v = tab.cell_value(row, col, &ap).unwrap();
                        assert_eq!(
                            v,
                            b.tables[&id].cell_value(row, col, &bp).unwrap(),
                            "{} row {row} col {col} at {frame}, stage {stage}, age {age}",
                            String::from_utf8_lossy(name)
                        );
                        if name == b"Keyboard"
                            && row == 0
                            && col == 0
                            && let Some(v) = v
                        {
                            found.insert(v.as_word().unwrap());
                        }
                    }
                }
            }
        }
        if stage == 5 && age >= 4 && menu_button(&a, b"M_Options_But_2").is_some() {
            assert!(found.contains(&17) && found.contains(&30), "{found:?}");
            return;
        }
    }
    panic!("keyboard settings stopped at stage {stage}");
}

/// Check all three scoring stages, the shortcut while counting, and the late HUD life messages.
#[test]
fn settlement_matches_virtools() {
    for (points, lives, skip) in [
        (631, 3, None),
        (0, 0, None),
        (631, 3, Some(146)),
        (17, 4, Some(280)),
    ] {
        let mut original = manual_menu(1, GameplayRuntime::Virtools);
        let mut native = manual_menu(1, GameplayRuntime::Rules);
        let mut anchor = None;
        let mut score_id = 0;
        let mut seen = false;
        for frame in 0..2400 {
            if anchor.is_none()
                && menu_button(&original.runtime_state().scene().borrow(), b"M_Main_But_1")
                    .is_some()
            {
                for sim in [&mut original, &mut native] {
                    {
                        let r = sim.runtime_state();
                        let p = r.parameters();
                        let mut s = r.scene().borrow_mut();
                        score_id = s.find_global(b"Menu_Score", 8).unwrap();
                        for (name, col, num) in [
                            (b"Energy".as_slice(), 0, points),
                            (b"Energy", 1, lives),
                            (b"CurrentLevel", 0, 1),
                            (b"CurrentLevel", 5, 0),
                        ] {
                            let id = s.find_global(name, 52).unwrap();
                            s.tables
                                .get_mut(&id)
                                .unwrap()
                                .set_cell(
                                    0,
                                    col,
                                    &ballance_host::assets::parameter::Value::integer(num),
                                    p,
                                )
                                .unwrap();
                        }
                    }
                    sim.set_script_active(score_id, true, true).unwrap();
                }
                anchor = Some(frame);
            }
            let age = anchor.map(|start| frame - start);
            let mut input = InputFrame {
                delta: DeltaTime::from_hz(60.).unwrap(),
                state: Default::default(),
            };
            if age.is_some() && skip.is_some() && age == skip {
                input.state.keyboard.set(57, true, false);
            }
            assert_eq!(
                original.step(&input).unwrap().events,
                native.step(&input).unwrap().events,
                "events at {frame}"
            );
            let Some(age) = age else { continue };
            let (a, b) = (
                original.runtime_state().scene().borrow(),
                native.runtime_state().scene().borrow(),
            );
            let (ap, bp) = (
                original.runtime_state().parameters(),
                native.runtime_state().parameters(),
            );
            let current = a.find_global(b"CurrentLevel", 52).unwrap();
            let energy = a.find_global(b"Energy", 52).unwrap();
            for (id, col) in [(current, 5), (energy, 0), (energy, 1)] {
                assert_eq!(
                    a.tables[&id].cell_value(0, col, &ap).unwrap(),
                    b.tables[&id].cell_value(0, col, &bp).unwrap(),
                    "{} [{col}] at {age}, skip {skip:?}",
                    String::from_utf8_lossy(&a.object(id).unwrap().name)
                );
            }
            for o in a
                .objects()
                .filter(|o| matches!(o.class, 27 | 30) && o.name.starts_with(b"M_Score_"))
            {
                let other = b.object(o.id).unwrap();
                assert_eq!(
                    (o.hidden, &o.properties),
                    (other.hidden, &other.properties),
                    "{} at {age}, skip {skip:?}",
                    String::from_utf8_lossy(&o.name)
                );
                let text =
                    |s: &ballance_host::scene::SceneContext,
                     p: &ballance_host::scene::parameters::ParameterGraph| {
                        s.render_bindings
                            .values()
                            .filter(|r| r.target == o.id)
                            .map(|r| p.read(r.inputs[1]).unwrap())
                            .collect::<Vec<_>>()
                    };
                assert_eq!(
                    text(&a, ap),
                    text(&b, bp),
                    "{} at {age}, skip {skip:?}",
                    String::from_utf8_lossy(&o.name)
                );
            }
            for (x, y) in a.fonts.iter().zip(&b.fonts) {
                assert_eq!(
                    x.properties,
                    y.properties,
                    "font {} at {age}",
                    String::from_utf8_lossy(&x.name)
                );
            }
            for (id, x) in &a.sounds {
                let y = &b.sounds[id];
                assert_eq!(
                    (x.playing, x.position_ms, x.pitch),
                    (y.playing, y.position_ms, y.pitch),
                    "sound {} at {age}, skip {skip:?}",
                    String::from_utf8_lossy(&a.object(*id).unwrap().name)
                );
            }
            let original_active = original.runtime_state().is_active(score_id);
            assert_eq!(
                original_active,
                native.runtime_state().is_active(score_id),
                "settlement active at {age}"
            );
            seen |= original_active;
            if seen && !original_active {
                let unit = a.tables[&energy]
                    .cell_value(0, 5, &ap)
                    .unwrap()
                    .unwrap()
                    .as_int()
                    .unwrap();
                let levels = a.find_global(b"AllLevel", 52).unwrap();
                let bonus = a.tables[&levels]
                    .cell_value(0, 6, &ap)
                    .unwrap()
                    .unwrap()
                    .as_int()
                    .unwrap();
                assert_eq!(
                    a.tables[&current]
                        .cell_value(0, 5, &ap)
                        .unwrap()
                        .unwrap()
                        .as_int()
                        .unwrap(),
                    points + lives * unit + bonus
                );
                break;
            }
            assert!(frame < 2399, "settlement never closed");
        }
        assert!(seen, "score menu never appeared");
    }
}

/// Replay an entire credits cycle, type the unlock password, then enter a score name.
#[test]
fn credits_and_score_name_match_virtools() {
    let start = |runtime| manual_menu(1, runtime);
    let (mut orig, mut native) = (
        start(GameplayRuntime::Virtools),
        start(GameplayRuntime::Rules),
    );
    let mut anchor = None;
    let mut logos = [false; 2];
    let mut saw_restart = false;
    let mut entered = None;
    let mut first = None;
    for frame in 0..4000 {
        if anchor.is_none() {
            let scene = orig.runtime_state().scene();
            let s = scene.borrow();
            if let Some(id) = s.find_global(b"M_Main_But_4", 27)
                && let Ok([l, t, r, b]) = s.rect_2d(id)
                && s.pick_2d([(l + r) * 0.5, (t + b) * 0.5]).unwrap() == Some(id)
            {
                anchor = Some(frame);
            }
        }
        let age = anchor.map(|f| frame - f).unwrap_or_default();
        let mut input = InputFrame {
            delta: DeltaTime::from_millis(if anchor.is_some() {
                [91., 79., 83.][frame % 3]
            } else {
                16.
            })
            .unwrap(),
            state: Default::default(),
        };
        if age == 5 {
            let scene = orig.runtime_state().scene();
            let a = scene.borrow();
            let id = a.find_global(b"M_Main_But_4", 27).unwrap();
            let [l, t, r, b] = a.rect_2d(id).unwrap();
            input.state.mouse.absolute_position = Some([(l + r) * 0.5, (t + b) * 0.5]);
            input.state.mouse.buttons = 1;
        }
        if (12..26).contains(&age) && age % 2 == 0 {
            input
                .state
                .keyboard
                .set([34, 19, 30, 47, 23, 20, 21][(age - 12) / 2], true, false);
        }
        if saw_restart && entered.is_none() {
            entered = Some(frame);
        }
        let name_age = entered.map(|f| frame - f);
        if name_age == Some(0) {
            input.state.keyboard.set(1, true, false);
        }
        if name_age == Some(8) {
            for sim in [&mut orig, &mut native] {
                let scene = sim.runtime_state().scene();
                let s = scene.borrow();
                let main = s.find_global(b"Menu_Main", 8).unwrap();
                let entry = s.find_global(b"Menu_HighscoreEntry", 8).unwrap();
                drop(s);
                sim.set_script_active(main, false, false).unwrap();
                sim.set_script_active(entry, true, true).unwrap();
            }
        }
        if let Some(key) = match name_age {
            Some(12 | 14) => Some(30),
            Some(16) => Some(0x0e),
            Some(18) => Some(0x30),
            Some(21) => Some(28),
            _ => None,
        } {
            input.state.keyboard.set(key, true, false);
        }
        let events = orig.step(&input).unwrap().events.clone();
        assert_eq!(
            events,
            native.step(&input).unwrap().events,
            "credits events {frame}"
        );
        if anchor.is_none() || age < 4 {
            continue;
        }
        let a = orig.runtime_state().scene();
        let b = native.runtime_state().scene();
        let (a, b) = (a.borrow(), b.borrow());
        let ap = orig.runtime_state().parameters();
        let bp = native.runtime_state().parameters();
        compare_loading(&a, &b, frame);
        for name in [
            b"M_Credits_Text".as_slice(),
            b"M_Credits_But_Back",
            b"M_Credits_Logo1",
            b"M_Credits_Logo2",
            b"M_HighEntry_NameEntry",
            b"M_HighEntry_Score",
            b"M_HighEntry_Title",
            b"M_HighEntry_But_1",
        ] {
            let sample =
                |s: &ballance_host::scene::SceneContext,
                 p: &ballance_host::scene::parameters::ParameterGraph| {
                    let id = s.find_global(name, 27)?;
                    let texts = s
                        .render_bindings
                        .values()
                        .filter(|l| l.target == id)
                        .map(|l| p.read(l.inputs[1]).unwrap())
                        .collect::<Vec<_>>();
                    Some((s.object(id).ok()?.hidden, texts))
                };
            let state = sample(&a, ap);
            assert_eq!(
                state,
                sample(&b, bp),
                "{} at {frame}",
                String::from_utf8_lossy(name)
            );
            if name == b"M_Credits_Text"
                && let Some((false, content)) = &state
                && content.len() == 2
            {
                if first.is_none() {
                    first = Some(content.clone());
                }
                if logos == [true; 2] && first.as_ref() == Some(content) {
                    saw_restart = true;
                }
            }
        }
        for (i, name) in [b"M_Logo1".as_slice(), b"M_Logo2"].into_iter().enumerate() {
            let id = a.find_global(name, 30).unwrap();
            assert_eq!(
                a.object(id).unwrap().properties,
                b.object(id).unwrap().properties,
                "logo {i} at {frame}"
            );
            let sprite = a
                .find_global([b"M_Credits_Logo1", b"M_Credits_Logo2"][i], 27)
                .unwrap();
            logos[i] |= a.visible_2d(sprite).unwrap();
        }
        for name in [b"DB_Levelfreischaltung".as_slice(), b"GameSettings"] {
            let id = a.find_global(name, 52).unwrap();
            assert_eq!(
                a.tables[&id].rows,
                b.tables[&id].rows,
                "{} at {frame}",
                String::from_utf8_lossy(name)
            );
        }
        if name_age == Some(25) {
            assert!(saw_restart);
            return;
        }
    }
    panic!("expected a complete credits sequence, logos={logos:?}");
}

/// The menu's camera, scenery and ambient sound keep running while waiting for input.
#[test]
fn menu_background_matches_virtools_through_a_full_camera_loop() {
    let start = |runtime| manual_menu(13, runtime);
    let (mut original, mut native) = (
        start(GameplayRuntime::Virtools),
        start(GameplayRuntime::Rules),
    );
    let mut menu = None;
    let mut sky_seen = false;
    let mut zone_sky = false;
    let mut click = 0;
    let mut last_press = 0;
    for frame in 0..4_500 {
        let mut input = InputFrame {
            delta: DeltaTime::from_millis([16., 14., 19.][frame % 3]).unwrap(),
            state: Default::default(),
        };
        if menu.is_some_and(|start| frame >= start + 2850) && frame > last_press + 1 {
            let shared = original.runtime_state().scene();
            let scene = shared.borrow();
            let point = if let Some(name) =
                [b"M_Main_But_1".as_slice(), b"M_Start_But_13"].get(click)
            {
                scene.find_global(name, 27).and_then(|id| {
                    let [l, t, r, b] = scene.rect_2d(id).ok()?;
                    let cursor = [(l + r) * 0.5, (t + b) * 0.5];
                    (scene.pick_2d(cursor).ok()? == Some(id)).then_some(cursor)
                })
            } else if click == 2 {
                scene.display_size().and_then(|[w, h]| {
                    let cursor = [w * 0.825, h * 0.525];
                    let hit = scene.screen_raycast(cursor).ok()??;
                    (scene.object(hit.object).ok()?.name == b"I_Zone_SuDu_Pick").then_some(cursor)
                })
            } else {
                None
            };
            if let Some(point) = point {
                input.state.mouse.absolute_position = Some(point);
                input.state.mouse.buttons = 1;
                last_press = frame;
                click += 1;
            }
        }
        let events = original.step(&input).unwrap().events.clone();
        assert_eq!(
            events,
            native.step(&input).unwrap().events,
            "menu events at {frame}"
        );
        if events.iter().any(|e| e.name == "OnPostStartMenu") {
            menu = Some(frame);
        }
        compare_presentation(&original, &native, frame);
        let a = original.runtime_state().scene();
        let b = native.runtime_state().scene();
        let (a, b) = (a.borrow(), b.borrow());
        compare_loading(&a, &b, frame);
        for name in [
            "active_camera",
            "fog_mode",
            "fog_start",
            "fog_end",
            "fog_density",
            "fog_color",
        ] {
            assert_eq!(
                a.environment.get(name),
                b.environment.get(name),
                "{name} at {frame}"
            );
        }
        if let Some(scene) = a.resources.get("MenuLevel") {
            for (local, &id) in scene.mapping.iter().enumerate() {
                let Ok(first) = a.object(id) else { continue };
                if !matches!(first.class, 27 | 30 | 31 | 33 | 35 | 38 | 39 | 40 | 41) {
                    continue;
                }
                let second = b
                    .object(b.resolve("MenuLevel", local as u32).unwrap())
                    .unwrap();
                assert_eq!(
                    (first.hidden, &first.matrix, &first.properties),
                    (second.hidden, &second.matrix, &second.properties),
                    "{} at menu frame {frame}",
                    String::from_utf8_lossy(&first.name)
                );
            }
            let skies = |s: &ballance_host::scene::SceneContext| {
                s.objects()
                    .filter(|o| o.resource == "MenuLevel" && o.name == b"TT_Sky_Entity")
                    .map(|o| {
                        (
                            o.hidden,
                            o.matrix,
                            s.mesh(o.current_mesh.unwrap()).unwrap().0.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            let original_skies = skies(&a);
            sky_seen |= !original_skies.is_empty();
            zone_sky |= original_skies.iter().any(|(hidden, _, mesh)| {
                !*hidden && mesh.colors.first().is_some_and(|v| v[0] < 0.5)
            });
            assert_eq!(original_skies, skies(&b), "menu sky at {frame}");
        }
        if events.iter().any(|e| e.name == "OnPostLoadLevel") {
            assert_eq!(click, 3, "selected Twilight Zone");
            assert!(sky_seen && zone_sky, "the menu displayed both skies");
            return;
        }
    }
    panic!("Twilight Zone did not load after {click} menu clicks");
}

#[test]
fn continuing_the_tutorial_releases_the_ball_on_the_same_frame() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let start = |runtime| {
        let (mut pack, config) =
            ballance_tas::environment::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
        player_hotfix::skip_opening(&mut pack).unwrap();
        let hooks = BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlus034, 1)
            .unwrap()
            .with_gameplay_runtime(runtime)
            .unwrap();
        Simulation::with_hooks(pack, config, hooks).unwrap()
    };
    let mut original = start(GameplayRuntime::Virtools);
    let mut native = start(GameplayRuntime::Rules);
    let mut started = None;
    let mut first_position = None;
    let mut moved = false;
    for frame in 0..1000 {
        let elapsed = started.map(|at| frame - at).unwrap_or(0);
        let mut input = InputFrame {
            delta: DeltaTime::from_millis(20.).unwrap(),
            state: Default::default(),
        };
        input
            .state
            .keyboard
            .set(28, [140, 300, 420].contains(&elapsed), false);
        let rotate = (280..300).contains(&elapsed);
        input.state.keyboard.set(42, rotate, false);
        input.state.keyboard.set(205, rotate, false);
        input
            .state
            .keyboard
            .set(200, (500..600).contains(&elapsed), false);
        let a = original.step(&input).unwrap();
        let b = native.step(&input).unwrap();
        assert_eq!(a.events, b.events, "tutorial events at {frame}");
        assert_eq!(a.ball, b.ball, "tutorial ball at {frame}");
        if started.is_none() && a.events.iter().any(|e| e.name == "OnStartLevel") {
            started = Some(frame);
        }
        if let Some(ball) = &a.ball {
            let first = first_position.get_or_insert(ball.position);
            moved |= ball.position != *first;
        }
        if elapsed == 600 {
            assert!(moved, "the navigation lesson released the ball");
            return;
        }
    }
    panic!("level did not reach the navigation lesson");
}

/// Retail visuals run even when a recording disables the sky for headless replay.
#[test]
fn level_weather_matches_cloud_options_and_repeated_thunderstorms() {
    use ballance_host::{assets::parameter::Value, scene::SceneContext};
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let start = |runtime| {
        let (mut pack, config) =
            ballance_tas::environment::load_for_runtime(&assets, b"..", 2, runtime).unwrap();
        player_hotfix::skip_opening(&mut pack).unwrap();
        let hooks = BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlus034, 2)
            .unwrap()
            .with_gameplay_runtime(runtime)
            .unwrap();
        Simulation::with_hooks(pack, config, hooks).unwrap()
    };
    let (mut original, mut native) = (
        start(GameplayRuntime::Virtools),
        start(GameplayRuntime::Rules),
    );
    let mut start_frame = None;
    let mut strikes = 0;
    let mut thunder = 0;
    let mut previous_flash = false;
    let mut saw_sky = false;
    let mut toggles = [false; 2];
    let sky = |s: &SceneContext| {
        s.objects()
            .find(|obj| obj.resource == "Gameplay" && obj.name == b"TT_Sky_Entity")
            .map(|obj| {
                let (mesh, materials) = s.mesh(obj.current_mesh.unwrap()).unwrap();
                (obj.matrix, obj.hidden, mesh.clone(), materials.to_vec())
            })
    };
    for frame in 0..7500 {
        let elapsed = start_frame.map(|at| frame - at);
        for simulation in [&mut original, &mut native] {
            let shared = simulation.runtime_state().scene();
            let mut scene = shared.borrow_mut();
            let request = match elapsed {
                Some(2) => Some(b"Gameplay_Blitz".as_slice()),
                Some(120 | 240) => {
                    let enabled = elapsed == Some(240);
                    let id = scene.find_global(b"DB_Options", 52).unwrap();
                    let params = simulation.runtime_state().parameters();
                    assert!(
                        scene
                            .tables
                            .get_mut(&id)
                            .unwrap()
                            .set_cell(0, 10, &Value::integer(i32::from(enabled)), &params)
                            .unwrap()
                    );
                    Some(b"Gameplay_Refresh".as_slice())
                }
                _ => None,
            };
            if let Some(name) = request {
                let script = scene.find("Gameplay", name, 8).unwrap();
                drop(scene);
                simulation.set_script_active(script, true, true).unwrap();
            }
        }
        let mut input = InputFrame {
            delta: DeltaTime::from_millis([32., 25., 28., 37.][frame % 4]).unwrap(),
            state: Default::default(),
        };
        if matches!(elapsed, Some(700 | 710)) {
            input.state.keyboard.set(1, true, false);
        }
        if matches!(elapsed, Some(701 | 711)) {
            input.state.keyboard.set(1, false, true);
        }
        let events = original.step(&input).unwrap().events.clone();
        assert_eq!(
            events,
            native.step(&input).unwrap().events,
            "weather events at {frame}"
        );
        if start_frame.is_none() && events.iter().any(|e| e.name == "OnStartLevel") {
            start_frame = Some(frame);
        }
        let a = original.runtime_state().scene();
        let b = native.runtime_state().scene();
        let (a, b) = (a.borrow(), b.borrow());
        assert_eq!(
            a.system.random_state, b.system.random_state,
            "storm RNG at {frame}"
        );
        if elapsed.is_none() {
            continue;
        }
        let original_sky = sky(&a);
        saw_sky |= original_sky.is_some();
        assert_eq!(original_sky, sky(&b), "level sky at {frame}");
        for name in [b"Light_Ingame".as_slice(), b"Light_Blitz", b"SkyLayer"] {
            let get = |s: &SceneContext| {
                let id = s.find_global(name, 33)?;
                let obj = s.object(id).ok()?;
                let uvs = (name == b"SkyLayer")
                    .then(|| {
                        obj.current_mesh
                            .and_then(|mesh| s.mesh(mesh).ok())
                            .map(|(mesh, _)| mesh.uvs.clone())
                    })
                    .flatten();
                Some((obj.hidden, obj.properties.get("light_color").cloned(), uvs))
            };
            let first = get(&a);
            assert_eq!(
                first,
                get(&b),
                "{} at {frame}",
                String::from_utf8_lossy(name)
            );
            if let Some((hidden, _, _)) = first {
                if name == b"Light_Blitz" {
                    if !hidden && !previous_flash {
                        strikes += 1;
                    }
                    previous_flash = !hidden;
                }
                if name == b"SkyLayer" {
                    if elapsed == Some(128) {
                        toggles[0] = hidden;
                    }
                    if elapsed == Some(248) {
                        toggles[1] = !hidden;
                    }
                }
            }
        }
        if let Some(sounds) = a.find_global(b"All_Sound", 23) {
            let arrivals = |sim: &Simulation<BmlCompatibility>| {
                sim.runtime_state().received_kind_count(sounds, b"Donner")
            };
            let count = arrivals(&original);
            assert_eq!(count, arrivals(&native), "thunder at {frame}");
            thunder += count;
        }
        if strikes >= 3 && thunder >= 3 {
            break;
        }
    }
    assert!(
        saw_sky && toggles == [true; 2],
        "level sky and both cloud settings {saw_sky} {toggles:?}"
    );
    assert!(
        strikes >= 3 && thunder >= 3,
        "{strikes} flashes, {thunder} thunder messages"
    );
}

/// Run against a directory containing all 13 exported maps and the original game assets.
#[test]
#[ignore = "replays the complete 13-level TAS corpus"]
fn native_and_virtools_match_archived_recordings() {
    #[derive(serde::Deserialize)]
    struct Archive {
        records: Vec<Movie>,
    }
    #[derive(serde::Deserialize)]
    struct Movie {
        file: String,
        level: String,
    }
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let assets = std::env::var_os("BALLANCE_ASSETS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| workspace.join("assets"));
    let mut archive: Archive =
        serde_json::from_str(include_str!("../../fixtures/tas/manifest.json")).unwrap();
    if let Ok(file) = std::env::var("BALLANCE_TAS_MOVIE") {
        archive.records.retain(|r| r.file == file);
        assert!(!archive.records.is_empty(), "unknown archived movie {file}");
    }
    for level in archive.records.iter().map(|r| {
        r.level
            .strip_prefix("Level_")
            .unwrap()
            .parse::<u8>()
            .unwrap()
    }) {
        assert!(
            ballance_core::resources::ResourcePack::has_native_level(&assets, level),
            "missing map {level}"
        );
    }
    std::thread::scope(|scope| {
        for chunk in archive.records.chunks(archive.records.len().div_ceil(3)) {
            let assets = &assets;
            scope.spawn(move || {
                for record in chunk {
                    let level = record
                        .level
                        .strip_prefix("Level_")
                        .unwrap()
                        .parse()
                        .unwrap();
                    let bytes =
                        std::fs::read(workspace.join("fixtures/tas").join(&record.file)).unwrap();
                    let movie = Recording::decode(&bytes).unwrap();
                    eprintln!("comparing {}", record.file);
                    let _ = compare_recording(assets, level, &movie, 0);
                    eprintln!("matched {}", record.file);
                }
            });
        }
    });
}

fn compare_recording(
    assets: &Path,
    level: u8,
    movie: &Recording,
    from: usize,
) -> (Option<usize>, Option<(i32, i32)>) {
    let start = |runtime| {
        let (mut resources, config) =
            ballance_tas::environment::load_for_runtime(assets, b"..", level, runtime).unwrap();
        player_hotfix::skip_opening(&mut resources).unwrap();
        let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, level)
            .unwrap()
            .with_gameplay_runtime(runtime)
            .unwrap();
        let mut sim = Simulation::with_hooks(resources, config, hooks).unwrap();
        let startup = std::iter::repeat_with(|| {
            ballance_core::tas_support::startup_input(Duration::from_millis(1))
        })
        .take(20_000);
        let mut startup_events = Vec::new();
        let frames = advance_to_tas_start(&mut sim, startup, |o| {
            startup_events.extend(o.events.iter().cloned().map(|e| (o.frame, e)));
        })
        .unwrap();
        (sim, frames, startup_events)
    };
    let (mut original, original_frames, original_events) = start(GameplayRuntime::Virtools);
    let (mut native, native_frames, native_events) = start(GameplayRuntime::Rules);
    assert_eq!(original_frames, native_frames, "input anchor");
    assert_eq!(original_events, native_events, "events before input anchor");
    let inputs = movie.inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly);
    let mut visuals = MechanismVisuals::default();
    let mut finished = None;
    let mut settled = None;
    for (index, input) in inputs.enumerate() {
        let a = original.step(&input).unwrap();
        let b = native.step(&input).unwrap();
        if index < from {
            continue;
        }
        assert_eq!(a.ball, b.ball, "ball at input {index}");
        assert_eq!(a.events, b.events, "events at input {index}");
        let a = a.world.as_ref().unwrap();
        let b = b.world.as_ref().unwrap();
        assert_eq!(a.camera, b.camera, "camera at input {index}");
        let level_state = |w: &ballance_core::observation::WorldState| {
            w.level.as_ref().map(|l| {
                (
                    l.name.clone(),
                    l.phase,
                    l.sector,
                    l.score,
                    l.lives,
                    l.ball_kind.clone(),
                    l.ball_entity.is_some(),
                )
            })
        };
        assert_eq!(level_state(a), level_state(b), "level at input {index}");
        compare_bodies(&original, &native, index);
        compare_presentation(&original, &native, index);
        visuals.compare(
            &original.runtime_state().scene().borrow(),
            &native.runtime_state().scene().borrow(),
            index,
        );
        assert_eq!(
            original.hooks().checkpoints(),
            native.hooks().checkpoints(),
            "checkpoints at input {index}"
        );
        assert_eq!(
            original.hooks().timer_state(),
            native.hooks().timer_state(),
            "TAS clock at input {index}"
        );
        let obs = native.observation().unwrap();
        if obs.events.iter().any(|e| e.name == "OnLevelFinish") {
            finished = Some(index);
        }
        if obs.events.iter().any(|e| e.name == "OnPreEndLevel") {
            let l = obs.world.as_ref().unwrap().level.as_ref().unwrap();
            settled = Some((l.score, l.lives));
        }
    }
    (finished, settled)
}

/// Allocation IDs may differ across implementations. Group by in-game name
/// and retain every body when multiple instances share a name.
fn compare_bodies(
    original: &Simulation<BmlCompatibility>,
    native: &Simulation<BmlCompatibility>,
    input: usize,
) {
    fn bodies(
        sim: &Simulation<BmlCompatibility>,
    ) -> std::collections::BTreeMap<Vec<u8>, Vec<String>> {
        let shared = sim.runtime_state().scene();
        let scene = shared.borrow();
        let mut bodies = std::collections::BTreeMap::<_, Vec<_>>::new();
        for body in sim.physics_world().bodies() {
            let name = &scene.object(body.id).unwrap().name;
            let image = serde_json::to_string(&(
                body.fixed,
                body.sleeping,
                body.position,
                body.orientation,
                body.velocity,
                body.angular_velocity,
                body.collision_enabled,
                &body.group,
                body.material.friction,
                body.material.elasticity,
                body.integration_state(),
            ))
            .unwrap();
            bodies.entry(name.clone()).or_default().push(image);
        }
        for group in bodies.values_mut() {
            group.sort_unstable();
        }
        bodies
    }
    let a = bodies(original);
    let b = bodies(native);
    assert!(
        a.keys().eq(b.keys()),
        "rigid bodies at input {input}: missing {:?}, extra {:?}",
        a.keys()
            .filter(|name| !b.contains_key(*name))
            .map(|name| String::from_utf8_lossy(name))
            .collect::<Vec<_>>(),
        b.keys()
            .filter(|name| !a.contains_key(*name))
            .map(|name| String::from_utf8_lossy(name))
            .collect::<Vec<_>>()
    );
    for (name, states) in a {
        assert_eq!(
            states,
            b[&name],
            "{} at input {input}",
            String::from_utf8_lossy(&name)
        );
    }
}

/// The life pickup and the transformation pad have animations outside the physics observation.
#[derive(Default)]
struct MechanismVisuals {
    revisions: Option<(u64, u64)>,
    entities: Vec<(u32, u32)>,
    materials: Vec<(u32, u32)>,
    meshes: Vec<(u32, u32)>,
}
impl MechanismVisuals {
    fn compare(
        &mut self,
        a: &ballance_host::scene::SceneContext,
        b: &ballance_host::scene::SceneContext,
        frame: usize,
    ) {
        let revisions = (
            a.activation_layout_revision(),
            b.activation_layout_revision(),
        );
        if self.revisions.replace(revisions) != Some(revisions) {
            self.entities.clear();
            self.materials.clear();
            self.meshes.clear();
            for key in a.resources.keys() {
                let objects: &[(&[u8], u32)] = if key.starts_with("P_Extra_Life") {
                    &[
                        (b"P_Extra_Life_Shadow", 41),
                        (b"P_Extra_Life_Sphere", 41),
                        (b"P_Extra_Life_SilverBall", 37),
                        (b"P_Extra_Life_Schatten", 30),
                        (b"P_Extra_Life_Sphere_Mesh", 32),
                    ]
                } else if key.starts_with("PE_Balloon") {
                    &[
                        (b"PE_UFO_Body", 41),
                        (b"PE_UFO_Arm_A_01", 41),
                        (b"PE_UFO_Arm_B_01", 41),
                        (b"PE_UFO_TargetPosRef", 33),
                        (b"PE_UFO_BallPosRef", 33),
                        (b"PE_UFO_Top", 41),
                        (b"PE_UFO_Flash", 41),
                        (b"PE_Balloon_Platform", 41),
                    ]
                } else if key == "AnimTrafo" {
                    &[
                        (b"AnimTrafo_MF", 33),
                        (b"AnimTrafo_Ringpart1", 41),
                        (b"AnimTrafo_Ringpart2", 41),
                        (b"AnimTrafo_Ringpart3", 41),
                        (b"AnimTrafo_Ringpart4", 41),
                        (b"AnimTrafo_Bars", 41),
                        (b"AnimTrafo_Flashfield", 41),
                        (b"AnimTrafo_RingParts_Color", 30),
                        (b"AnimTrafo_Flashfield_Mesh", 32),
                    ]
                } else {
                    continue;
                };
                for &(name, class) in objects {
                    let first = a
                        .find(key, name, class)
                        .ok()
                        .filter(|id| a.object(*id).is_ok());
                    let second = b
                        .find(key, name, class)
                        .ok()
                        .filter(|id| b.object(*id).is_ok());
                    assert_eq!(
                        first.is_some(),
                        second.is_some(),
                        "{} in {key} at input {frame}",
                        String::from_utf8_lossy(name)
                    );
                    if let Some(pair) = first.zip(second) {
                        match class {
                            30 => self.materials.push(pair),
                            32 => self.meshes.push(pair),
                            _ => self.entities.push(pair),
                        }
                    }
                }
            }
        }
        for &(x, y) in &self.entities {
            let (first, second) = (a.object(x).unwrap(), b.object(y).unwrap());
            assert_eq!(
                first.hidden,
                second.hidden,
                "{} visibility in {} at input {frame}",
                String::from_utf8_lossy(&first.name),
                first.resource
            );
            if !first.hidden {
                assert_eq!(
                    a.matrix(x).unwrap(),
                    b.matrix(y).unwrap(),
                    "{} transform in {} at input {frame}",
                    String::from_utf8_lossy(&first.name),
                    first.resource
                );
            }
        }
        for &(x, y) in &self.materials {
            let (first, second) = (a.object(x).unwrap(), b.object(y).unwrap());
            for key in ["emissive", "diffuse"] {
                let left = first.properties.get(key);
                let right = second.properties.get(key);
                if left.is_some() && left == right {
                    continue;
                }
                let effective_color = |scene: &ballance_host::scene::SceneContext,
                                       obj: &ballance_host::scene::ContextObject|
                 -> [f32; 4] {
                    if let Some(value) = obj.properties.get(key) {
                        return value.float_values().unwrap().try_into().unwrap();
                    }
                    let material = scene.resources[&obj.resource]
                        .source
                        .material(obj.local)
                        .unwrap();
                    if key == "emissive" {
                        material.emissive
                    } else {
                        material.diffuse
                    }
                };
                let left = effective_color(a, first);
                let right = effective_color(b, second);
                assert!(
                    left.iter()
                        .zip(right)
                        .all(|(a, b)| (a - b).abs() <= 1. / 255. + f32::EPSILON),
                    "{key} for {} at input {frame} differed ({left:?} and {right:?})",
                    String::from_utf8_lossy(&first.name)
                );
            }
        }
        for &(x, y) in &self.meshes {
            assert_eq!(
                a.generated_meshes.get(&x).map(|m| &m.0.uvs),
                b.generated_meshes.get(&y).map(|m| &m.0.uvs),
                "pickup surface in {} at input {frame}",
                a.object(x).unwrap().resource
            );
        }
    }
}

/// Compare the simulation outputs used by presentation without creating a window or an audio device.
fn compare_presentation(
    original: &Simulation<BmlCompatibility>,
    native: &Simulation<BmlCompatibility>,
    frame: usize,
) {
    let a = original.runtime_state().scene();
    let b = native.runtime_state().scene();
    let a = a.borrow();
    let b = b.borrow();
    assert_eq!(
        a.system.random_state, b.system.random_state,
        "random state at input {frame}"
    );
    assert_eq!(
        a.emitters.len(),
        b.emitters.len(),
        "emitter count at input {frame}"
    );
    for ((&a_id, x), (&b_id, y)) in a.emitters.iter().zip(&b.emitters) {
        let ao = a.object(a_id).unwrap();
        let bo = b.object(b_id).unwrap();
        assert_eq!(
            (&ao.resource, ao.local),
            (&bo.resource, bo.local),
            "emitter identity at input {frame}"
        );
        assert_eq!(
            (
                x.emission_time,
                x.previous_position,
                x.active,
                x.frozen,
                x.visible,
                x.particle_count()
            ),
            (
                y.emission_time,
                y.previous_position,
                y.active,
                y.frozen,
                y.visible,
                y.particle_count()
            ),
            "emitter {}:{} at input {frame}",
            ao.resource,
            ao.local
        );
    }
    assert_eq!(
        a.sound_instances.len(),
        b.sound_instances.len(),
        "overlapping sounds at input {frame}"
    );
    for (x, y) in a.sound_instances.iter().zip(&b.sound_instances) {
        let source = |scene: &ballance_host::scene::SceneContext, id| {
            scene.object(id).ok().map(|o| (o.resource.clone(), o.local))
        };
        assert_eq!(
            source(&a, x.source),
            source(&b, y.source),
            "sound cue at input {frame}"
        );
        assert_eq!(
            x.attached.and_then(|id| source(&a, id)),
            y.attached.and_then(|id| source(&b, id))
        );
        assert_eq!(
            (
                x.sound.gain,
                x.sound.pitch,
                x.sound.pan,
                x.sound.position_ms,
                x.background,
                x.position,
                x.direction,
                x.age_ms
            ),
            (
                y.sound.gain,
                y.sound.pitch,
                y.sound.pan,
                y.sound.position_ms,
                y.background,
                y.position,
                y.direction,
                y.age_ms
            ),
            "sound instance at input {frame}"
        );
    }
    assert_eq!(
        a.sounds.len(),
        b.sounds.len(),
        "sound count at input {frame}"
    );
    for ((&a_id, x), (&b_id, y)) in a.sounds.iter().zip(&b.sounds) {
        let ao = a.object(a_id).unwrap();
        let bo = b.object(b_id).unwrap();
        assert_eq!(
            (&ao.resource, ao.local),
            (&bo.resource, bo.local),
            "sound identity at input {frame}"
        );
        assert_eq!(
            (
                &x.file,
                x.playing,
                x.paused,
                x.looping,
                x.position_ms,
                x.pitch,
                x.gain,
                x.pan,
                x.fade_out_ms
            ),
            (
                &y.file,
                y.playing,
                y.paused,
                y.looping,
                y.position_ms,
                y.pitch,
                y.gain,
                y.pan,
                y.fade_out_ms
            ),
            "sound {} at input {frame}",
            String::from_utf8_lossy(&ao.name)
        );
    }
}

#[test]
fn restart_level_preserves_transformers_matching_virtools() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let start = |runtime| {
        let (mut pack, config) =
            ballance_tas::environment::load_for_runtime(&assets, b"..", 1, runtime).unwrap();
        player_hotfix::skip_opening(&mut pack).unwrap();
        let hooks = BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlus034, 1)
            .unwrap()
            .with_gameplay_runtime(runtime)
            .unwrap();
        Simulation::with_hooks(pack, config, hooks).unwrap()
    };
    let (mut orig, mut native) = (
        start(GameplayRuntime::Virtools),
        start(GameplayRuntime::Rules),
    );
    let step_both = |orig: &mut Simulation<BmlCompatibility>,
                     native: &mut Simulation<BmlCompatibility>,
                     input: &InputFrame| {
        let a = orig.step(input).unwrap().events.clone();
        let b = native.step(input).unwrap().events.clone();
        (a, b)
    };
    let idle = InputFrame {
        delta: DeltaTime::from_hz(120.).unwrap(),
        state: Default::default(),
    };
    // Reach initial gameplay start.
    for _ in 0..4000 {
        let (a, b) = step_both(&mut orig, &mut native, &idle);
        assert_eq!(a, b);
        if a.iter().any(|e| e.name == "OnCounterActive") {
            break;
        }
    }
    let trafo_summary = |sim: &Simulation<BmlCompatibility>| {
        let shared = sim.runtime_state().scene();
        let s = shared.borrow();
        let mut items: Vec<_> = s
            .objects()
            .filter(|o| {
                let n = String::from_utf8_lossy(&o.name);
                n.starts_with("P_Trafo") || n == "Trafos"
            })
            .map(|o| {
                (
                    String::from_utf8_lossy(&o.name).into_owned(),
                    o.class,
                    !o.hidden,
                    o.group.len(),
                )
            })
            .collect();
        items.sort();
        items
    };

    // Open Pause menu -> Restart Level -> Confirm Yes.
    let mut esc = idle.clone();
    esc.state.keyboard.set(1, true, false);
    step_both(&mut orig, &mut native, &esc);
    for _ in 0..10 {
        step_both(&mut orig, &mut native, &idle);
    }
    for button in [b"M_Pause_But_1".as_slice(), b"M_YesNo_But_Yes".as_slice()] {
        let mut clicked = false;
        for _ in 0..120 {
            let click_pos = {
                let shared = orig.runtime_state().scene();
                let s = shared.borrow();
                s.find_global(button, 27).and_then(|id| {
                    if s.visible_2d(id).ok() == Some(true) {
                        let [l, t, r, b] = s.rect_2d(id).ok()?;
                        Some([(l + r) * 0.5, (t + b) * 0.5])
                    } else {
                        None
                    }
                })
            };
            if let Some(pos) = click_pos {
                let mut click = idle.clone();
                click.state.mouse.absolute_position = Some(pos);
                click.state.mouse.buttons = 1;
                step_both(&mut orig, &mut native, &click);
                clicked = true;
                break;
            }
            step_both(&mut orig, &mut native, &idle);
        }
        assert!(clicked, "did not find {}", String::from_utf8_lossy(button));
        for _ in 0..10 {
            step_both(&mut orig, &mut native, &idle);
        }
    }

    // Advance past post-restart OnStartLevel and sector activation.
    let mut start_frame = None;
    for f in 0..1000 {
        let (a, _) = step_both(&mut orig, &mut native, &idle);
        if a.iter().any(|e| e.name == "OnStartLevel") && start_frame.is_none() {
            start_frame = Some(f);
        }
        if start_frame.is_some_and(|sf| f >= sf + 300) {
            break;
        }
    }
    assert!(
        start_frame.is_some(),
        "did not reach OnStartLevel after restart"
    );
    assert_eq!(trafo_summary(&native), trafo_summary(&orig));
    // Verify score HUD text binding still evaluates after restart.
    let shared = native.runtime_state().scene();
    let scene = shared.borrow();
    let params = native.runtime_state().parameters();
    let score_binding = scene
        .render_bindings
        .values()
        .find(|b| {
            scene
                .object(b.target)
                .is_ok_and(|o| o.name == b"Interface_Points_digits")
        })
        .expect("missing score binding after restart");
    assert_eq!(
        params
            .read(score_binding.inputs[1])
            .unwrap()
            .string()
            .unwrap(),
        b"1000"
    );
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
