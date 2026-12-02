//! Evaluate Level_01 recordings in a persistent worker. Read one JSON object
//! per stdin line with a movie path and an optional input count limit. Set
//! `pose` to include the final ball state and sector when comparing subsegments.
//! A `contact_window` of [first, last] also records the player, resources,
//! persistent contacts and collision events at those input indices. Contact
//! normals and event velocities use the physics world's original body order.
#[path = "support/level01_finish.rs"]
mod level01_finish;
use level01_finish::Level01Finish;

use ballance_core::{
    Simulation, observation::ObservationMode, runtime::GameplayRuntime, simulation::ExtraRewardMode,
};
use ballance_tas::{
    compat::{BmlCompatibility, player_hotfix, sr_timer::SrTimerVersion},
    environment, replay,
    tas::{KeyBindings, KeyboardSemantics, Recording},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Request {
    movie: PathBuf,
    limit: Option<usize>,
    #[serde(default)]
    pose: bool,
    /// Inclusive input indices for tracing contacts involving the player.
    contact_window: Option<[usize; 2]>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = GameplayRuntime::Rules;
    let mut rewards = ExtraRewardMode::default();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "rules" => runtime = GameplayRuntime::Rules,
            "virtools" => runtime = GameplayRuntime::Virtools,
            "--instant-extra-rewards" => rewards = ExtraRewardMode::Instant,
            _ => return Err(format!("unknown search_replay argument {arg}").into()),
        }
    }
    let (mut assets, mut config) =
        environment::load_for_headless_runtime(Path::new("assets"), b"..", 1, runtime)?;
    if runtime == GameplayRuntime::Virtools {
        environment::apply_reference_environment(&mut assets, &mut config, Some("A"))?;
    }
    config.extra_rewards = rewards;
    player_hotfix::skip_opening(&mut assets)?;
    let evaluate = |request: Request| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let movie = Recording::decode(&std::fs::read(request.movie)?)?;
        let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 1)?
            .with_gameplay_runtime(runtime)?;
        let mut sim = Simulation::with_hooks(assets.clone(), config.clone(), hooks)?;
        for input in replay::startup_inputs().take(20_000) {
            if sim.hooks().ready() {
                break;
            }
            sim.step_with_observation(&input, ObservationMode::Gameplay)?;
        }
        if !sim.hooks().ready() {
            return Err("Level_01 startup timed out".into());
        }
        let mut result_state = Level01Finish::default();
        let mut checkpoints = Vec::new();
        let mut contact_trace = Vec::new();
        for (index, input) in movie
            .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
            .take(request.limit.unwrap_or(usize::MAX))
            .enumerate()
        {
            let observation = sim.step_with_observation(&input, ObservationMode::Gameplay)?;
            if observation
                .events
                .iter()
                .any(|e| e.name == "OnPostCheckpointReached")
            {
                checkpoints.push(index);
            }
            let finished = result_state.observe(index, &observation.events, rewards);
            if request
                .contact_window
                .is_some_and(|[lo, hi]| (lo..=hi).contains(&index))
            {
                let level = observation.world.as_ref().and_then(|w| w.level.as_ref());
                let player = level.and_then(|l| l.ball_entity);
                let resources = level.map(|l| [l.score, l.lives]);
                let ball = observation.ball.clone();
                let world = sim.physics_world();
                let scene = sim.runtime_state().scene();
                let scene = scene.borrow();
                let other = |a, b| {
                    let id = if Some(a) == player {
                        b
                    } else if Some(b) == player {
                        a
                    } else {
                        return None;
                    };
                    Some(
                        scene
                            .object(id)
                            .map(|o| String::from_utf8_lossy(&o.name).into_owned())
                            .unwrap_or_else(|_| id.to_string()),
                    )
                };
                let contacts: Vec<_> = world
                    .contacts()
                    .filter_map(|c| {
                        Some(json!([
                            other(c.key.a, c.key.b)?,
                            c.point,
                            c.normal,
                            c.normal_impulse
                        ]))
                    })
                    .collect();
                let impacts: Vec<_> = world
                    .collisions()
                    .iter()
                    .filter_map(|e| {
                        Some(json!([
                            other(e.a, e.b)?,
                            e.time_seconds,
                            e.point,
                            e.normal,
                            e.relative_velocity
                        ]))
                    })
                    .collect();
                contact_trace.push(json!({"input":index, "psi":world.progress().psi_steps,
                    "ball":ball, "resources":resources, "contacts":contacts, "impacts":impacts}));
            }
            if finished {
                break;
            }
        }
        let obs = sim.observation().ok_or("missing observation")?;
        let level = obs.world.as_ref().and_then(|world| world.level.as_ref());
        // Level_01 AllLevel.LevelBonus is 100, Energy.LifeBonus is 200.
        let score = level.and_then(|l| result_state.score(l.score, l.lives));
        let mut result = json!({
            "finish": result_state.finish, "counter_stop": result_state.counter_stop, "score": score, "energy": level.map(|l| l.score),
            "lives": level.map(|l| l.lives), "checkpoints": checkpoints,
            "sr_ms": sim.hooks().timer_state().sr_api_ms,
        });
        if request.pose {
            result["sector"] = json!(level.map(|l| l.sector));
            result["ball"] = json!(obs.ball);
        }
        if request.contact_window.is_some() {
            result["contact_trace"] = json!(contact_trace);
        }
        Ok(result)
    };
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let result = serde_json::from_str(&line)
            .map_err(Box::<dyn std::error::Error>::from)
            .and_then(&evaluate)
            .unwrap_or_else(|error| json!({"error": error.to_string()}));
        writeln!(stdout, "{result}")?;
        stdout.flush()?;
    }
    Ok(())
}
