//! Main Session path, real installed resources and device inputs. These tests
//! prove flow coverage, independently of original-game trajectory parity.
use ballance_core::tas_support::{BmlCompatibility, sr_timer::SrTimerVersion};
use ballance_core::{
    Simulation, SimulationConfig, input::InputFrame, observation::LevelPhase, physics::DeltaTime,
    resources::ResourcePack,
};
use std::{path::Path, sync::OnceLock};
fn environment() -> (ResourcePack, SimulationConfig) {
    static ENV: OnceLock<(ResourcePack, SimulationConfig)> = OnceLock::new();
    ENV.get_or_init(|| {
        ballance_core::resources::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets"),
            b"..",
        )
        .unwrap()
    })
    .clone()
}

#[test]
fn authored_credits_open_and_return_to_main_menu() {
    let (pack, config) = environment();
    let mut simulation = Simulation::with_hooks(
        pack,
        config,
        BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlusA6300084, 1)
            .unwrap()
            .with_manual_menu(),
    )
    .unwrap();
    let mut input = InputFrame {
        delta: DeltaTime::from_hz(120.).unwrap(),
        state: Default::default(),
    };
    let buttons = [
        b"M_Main_But_4".as_slice(),
        b"M_Credits_But_Back",
        b"M_Main_But_4",
    ];
    let mut ready_at = 0;
    let mut next = 0;
    for frame in 0..2400 {
        input.state.mouse.buttons = 0;
        if frame >= ready_at {
            let shared = simulation.runtime_state().scene();
            let scene = shared.borrow();
            if let Some(id) = scene.find_global(buttons[next], 27) {
                let [l, t, r, b] = scene.rect_2d(id).unwrap();
                let point = [(l + r) * 0.5, (t + b) * 0.5];
                if scene.pick_2d(point).unwrap() == Some(id) {
                    if next == 2 {
                        return;
                    }
                    if next == 1 {
                        let text = scene.find_global(b"M_Credits_Text", 27).unwrap();
                        assert!(scene.visible_2d(text).unwrap());
                        assert_eq!(
                            scene
                                .render_bindings
                                .values()
                                .filter(|b| b.target == text)
                                .count(),
                            2
                        );
                    }
                    input.state.mouse.absolute_position = Some(point);
                    input.state.mouse.buttons = 1;
                    next += 1;
                    ready_at = frame + 20;
                }
            }
        }
        simulation.step(&input).unwrap();
    }
    panic!("Credits did not open and return to the main menu");
}

#[test]
fn authored_menu_loads_level_one_with_the_host_cursor_hidden() {
    assert_authored_menu_loads_level(b"M_Start_But_01", "Level_01");
}

#[test]
fn authored_menu_loads_twilight_zone_and_starts_play() {
    assert_authored_menu_loads_level(b"M_Start_But_13", "Level_13");
}

fn assert_authored_menu_loads_level(button: &[u8], level: &str) {
    let (pack, config) = environment();
    let mut simulation = Simulation::with_hooks(
        pack,
        config,
        BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlusA6300084, 1)
            .unwrap()
            .with_manual_menu(),
    )
    .unwrap();
    let mut input = InputFrame {
        delta: DeltaTime::from_hz(120.).unwrap(),
        state: Default::default(),
    };
    let mut buttons = [b"M_Main_But_1".as_slice(), button].into_iter();
    let mut next = buttons.next();
    let mut saw_menu = false;
    let mut loaded = false;
    let mut clicked_portal = false;
    for _ in 0..4500 {
        if input.state.mouse.buttons != 0 {
            input.state.mouse.buttons = 0;
        } else if let Some(name) = next {
            let shared = simulation.runtime_state().scene();
            let scene = shared.borrow();
            if let Some(id) = scene.find_global(name, 27) {
                let [left, top, right, bottom] = scene.rect_2d(id).unwrap();
                let point = [(left + right) * 0.5, (top + bottom) * 0.5];
                if scene.pick_2d(point).unwrap() == Some(id) {
                    assert!(saw_menu);
                    assert!(
                        !scene
                            .environment
                            .get("cursor_visible")
                            .unwrap()
                            .boolean()
                            .unwrap()
                    );
                    input.state.mouse.absolute_position = Some(point);
                    input.state.mouse.buttons = 1;
                    next = buttons.next();
                }
            }
        } else if level == "Level_13" && !clicked_portal {
            let shared = simulation.runtime_state().scene();
            let scene = shared.borrow();
            if let Some(portal) = scene.find_global(b"I_Zone_SuDu_Pick", 33)
                && let Some([width, height]) = scene.display_size()
            {
                // The portal is on the right side of the authored menu camera.
                let point = [width * 0.825, height * 0.525];
                if scene
                    .screen_raycast(point)
                    .unwrap()
                    .is_some_and(|hit| hit.object == portal)
                {
                    input.state.mouse.absolute_position = Some(point);
                    input.state.mouse.buttons = 1;
                    clicked_portal = true;
                }
            }
        }
        let observation = simulation.step(&input).unwrap();
        let ball_present = observation.ball.is_some();
        saw_menu |= observation
            .events
            .iter()
            .any(|event| event.name == "OnPostStartMenu");
        if observation
            .events
            .iter()
            .any(|event| event.name == "OnPostLoadLevel")
        {
            assert!(next.is_none(), "level loaded without menu selection");
            assert!(
                simulation
                    .runtime_state()
                    .scene()
                    .borrow()
                    .resources
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case(level))
            );
            loaded = true;
        }
        if loaded
            && (level == "Level_01"
                || (ball_present && simulation.hooks().phase() == Some(LevelPhase::Playing)))
        {
            return;
        }
    }
    panic!("menu selection did not reach gameplay in {level} (portal clicked: {clicked_portal})");
}

#[test]
fn authored_exit_game_cleans_up_and_stops_the_player() {
    use crate::gameplay::{Entry, Gameplay};
    use ballance_core::input::InputState;
    use ballance_core::runtime::GameplayRuntime;
    use std::time::Duration;

    let (pack, config) = environment();
    let mut player =
        Gameplay::new(pack, config, GameplayRuntime::Virtools, Entry::Original, 1).unwrap();
    let input = Default::default();
    let budget = Duration::from_secs(1);
    for _ in 0..2400 {
        player.update(Duration::from_nanos(8_333_334), &input, budget, false);
        assert!(player.error.is_none(), "{:?}", player.error);
        if player
            .simulation
            .observation()
            .is_some_and(|o| o.events.iter().any(|event| event.name == "OnPostStartMenu"))
        {
            break;
        }
    }
    assert!(
        player
            .simulation
            .observation()
            .unwrap()
            .events
            .iter()
            .any(|event| event.name == "OnPostStartMenu")
    );
    let dynamic = player
        .simulation
        .runtime_state_mut()
        .edit_world()
        .scene
        .create(27, b"exit cleanup test".to_vec(), "base", true)
        .unwrap();
    for name in [b"M_Main_But_5".as_slice(), b"M_YesNo_But_Yes"] {
        let mut clicked = false;
        for _ in 0..120 {
            let point = {
                let scene = player.simulation.runtime_state().scene().borrow();
                scene.find_global(name, 27).and_then(|id| {
                    let [l, t, r, b] = scene.rect_2d(id).ok()?;
                    let point = [(l + r) * 0.5, (t + b) * 0.5];
                    (scene.pick_2d(point).ok().flatten() == Some(id)).then_some(point)
                })
            };
            if let Some(point) = point {
                let mut press = InputState::default();
                press.mouse.absolute_position = Some(point);
                for _ in 0..3 {
                    player.update(Duration::from_nanos(8_333_334), &press, budget, false);
                }
                press.mouse.buttons = 1;
                for _ in 0..3 {
                    player.update(Duration::from_nanos(8_333_334), &press, budget, false);
                }
                clicked = true;
                break;
            }
            player.update(Duration::from_nanos(8_333_334), &input, budget, false);
        }
        assert!(
            clicked,
            "missing button {:?}",
            String::from_utf8_lossy(name)
        );
        player.update(Duration::from_nanos(8_333_334), &input, budget, false);
    }

    for _ in 0..120 {
        player.update(Duration::from_nanos(8_333_334), &input, budget, false);
        assert!(player.error.is_none(), "{:?}", player.error);
        if player
            .simulation
            .observation()
            .is_some_and(|o| o.events.iter().any(|event| event.name == "OnExitGame"))
        {
            break;
        }
    }
    assert!(
        player
            .simulation
            .observation()
            .unwrap()
            .events
            .iter()
            .any(|event| event.name == "OnExitGame")
    );
    assert!(
        player
            .simulation
            .runtime_state()
            .scene()
            .borrow()
            .exit_requested()
    );
    assert!(
        player
            .simulation
            .runtime_state()
            .scene()
            .borrow()
            .object(dynamic)
            .is_err()
    );
    let cursor = player.cursor;
    player.update(Duration::from_secs(1), &input, budget, false);
    assert_eq!(player.cursor, cursor);
}

#[test]
fn all_standard_levels_load_spawn_and_run_from_the_authored_startup() {
    let (pack, config) = environment();
    let input = InputFrame {
        delta: DeltaTime::from_hz(264.0).unwrap(),
        state: Default::default(),
    };
    for level in 1..=13 {
        let mut s = Simulation::with_hooks(
            pack.clone(),
            config.clone(),
            BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlusA6300084, level).unwrap(),
        )
        .unwrap();
        let mut events = std::collections::BTreeSet::new();
        let mut ready_at = None;
        let mut completed = false;
        // Keep the full opening and Level 1's authored tutorial enabled. Its
        // delays extend beyond the former 22.7-second neutral-input budget.
        for _ in 0..12_000 {
            s.step(&input)
                .map(|_| ())
                .unwrap_or_else(|e| panic!("level {level}, frame {}: {e}", s.next_frame()));
            let o = s.observation().unwrap();
            events.extend(o.events.iter().map(|event| event.name.clone()));
            if let Some(ball) = &o.ball
                && s.hooks().phase() == Some(LevelPhase::Playing)
                && events.contains("OnCounterActive")
            {
                ready_at.get_or_insert(o.frame);
                assert_eq!(
                    o.world.as_ref().unwrap().level.as_ref().unwrap().name,
                    format!("Level_{level:02}")
                );
                assert!(ball.position.iter().all(|v| v.is_finite()));
            }
            if ready_at.is_some_and(|frame| o.frame >= frame + 64) {
                completed = true;
                break;
            }
        }
        assert!(
            completed,
            "level {level} never reached playable state; events: {events:?}"
        );
        for event in [
            "OnPreStartMenu",
            "OnPostStartMenu",
            "OnPreLoadLevel",
            "OnPostLoadLevel",
            "OnStartLevel",
            "OnCounterActive",
        ] {
            assert!(events.contains(event), "level {level}: missing {event}");
        }
    }
}

#[test]
fn physics_callbacks_resume_the_authored_collision_sound_graph_in_simulation() {
    let (pack, config) = environment();
    let mut simulation = Simulation::with_hooks(
        pack,
        config,
        BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlusA6300084, 4).unwrap(),
    )
    .unwrap();
    let input = InputFrame {
        delta: DeltaTime::from_hz(264.0).unwrap(),
        state: Default::default(),
    };
    let mut heard_impact = false;
    for _ in 0..5000 {
        let observation = simulation.step(&input).unwrap();
        if observation.ball.is_some() {
            heard_impact = simulation
                .runtime_state()
                .scene()
                .borrow()
                .sound_instances
                .iter()
                .any(|s| {
                    s.sound
                        .file
                        .windows(4)
                        .any(|name| name.eq_ignore_ascii_case(b"Hit_"))
                });
        }
        if heard_impact {
            break;
        }
    }
    assert!(
        heard_impact,
        "physics output never resumed the collision sound scripts"
    );
}

#[test]
fn escape_pauses_and_resumes_through_the_authored_scripts() {
    let (pack, config) = environment();
    let mut s = Simulation::with_hooks(
        pack,
        config,
        BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlusA6300084, 4).unwrap(),
    )
    .unwrap();
    let input = InputFrame {
        delta: DeltaTime::from_hz(264.0).unwrap(),
        state: Default::default(),
    };
    for _ in 0..6000 {
        s.step(&input).unwrap();
        if s.hooks().timer_state().sr_running {
            break;
        }
    }
    assert!(s.hooks().timer_state().sr_running);
    let mut escape = input.clone();
    escape.state.keyboard.set(1, true, false);
    s.step(&escape).unwrap();
    for _ in 0..160 {
        s.step(&input).unwrap();
        if s.hooks().phase() == Some(LevelPhase::Paused) {
            break;
        }
    }
    assert_eq!(s.hooks().phase(), Some(LevelPhase::Paused));
    assert!(!s.hooks().timer_state().sr_running);
    for _ in 0..32 {
        s.step(&input).unwrap();
    }
    s.step(&escape).unwrap();
    for _ in 0..160 {
        s.step(&input).unwrap();
        if s.hooks().phase() == Some(LevelPhase::Playing) && s.hooks().timer_state().sr_running {
            break;
        }
    }
    assert_eq!(s.hooks().phase(), Some(LevelPhase::Playing));
    assert!(s.hooks().timer_state().sr_running);
}
