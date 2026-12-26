//! Replay a recording from an assets/ directory and write one CSV row per frame.
use ballance_core::{
    observation::ObservationMode, runtime::GameplayRuntime, tas_support::PlayMinionMode,
};
use ballance_tas::{
    compat::player_hotfix,
    environment, replay,
    tas::{KeyBindings, KeyboardSemantics, Recording},
};
use std::{
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().collect();
    if !(3..=5).contains(&args.len())
        || !Path::new(&args[2]).extension().is_some_and(|x| x == "csv")
    {
        return Err("map_clock RECORD.tas OUT.csv [LIMIT] [LEVEL]".into());
    }
    let level = args
        .get(4)
        .map(|s| s.to_string_lossy().parse::<u8>())
        .transpose()?
        .unwrap_or(3);
    let limit = args
        .get(3)
        .map(|s| s.to_string_lossy().parse::<usize>())
        .transpose()?
        .unwrap_or(usize::MAX);
    let movie = Recording::decode(&std::fs::read(&args[1])?)?;
    let runtime = GameplayRuntime::Rules;
    let (mut assets, cfg) =
        environment::load_for_headless_runtime(Path::new("assets"), b"..", level, runtime)?;
    player_hotfix::skip_opening(&mut assets)?;
    let (mut sim, _) =
        replay::bootstrap_headless_loaded(assets, cfg, level, runtime, PlayMinionMode::Original)?;
    let mut out = BufWriter::new(File::create(&args[2])?);
    writeln!(
        out,
        "frame,scene_x,scene_y,scene_z,vel_x,vel_y,vel_z,core_x,core_y,core_z,sleeping,sector,energy,lives,events,ang_vel_x,ang_vel_y,ang_vel_z,sr_api_ms"
    )?;
    let semantics = if std::env::var("BALLANCE_TASSUPPORT_R3").as_deref() == Ok("1") {
        KeyboardSemantics::TasSupportR3HeldOnly
    } else {
        KeyboardSemantics::LegacyHeldOnly
    };
    let inputs = movie.inputs(KeyBindings::default(), semantics);
    for (i, input) in inputs.take(limit).enumerate() {
        let obs = sim.step_with_observation(&input, ObservationMode::Gameplay)?;
        let level = obs.world.as_ref().and_then(|w| w.level.as_ref());
        let player = level.and_then(|l| l.ball_entity);
        let events = obs
            .events
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>()
            .join("|");
        let (sector, energy, lives) = level
            .map(|l| (l.sector, l.score, l.lives))
            .unwrap_or_default();
        let ball = obs.ball.clone();
        let mut vals = [f32::NAN; 9];
        let mut angular = [f32::NAN; 3];
        let mut sleeping = false;
        if let Some(id) = player {
            // A sleeping core can move by one f32 ULP without a scene update.
            let scene = sim.runtime_state().scene();
            if let Ok(m) = scene.borrow().matrix(id) {
                for j in 0..3 {
                    vals[j] = m[3][j] as f32;
                }
            }
            if let Some(b) = ball {
                vals[3..6].copy_from_slice(&b.velocity);
                vals[6..9].copy_from_slice(&b.position);
                let body = sim.physics_world().body(id)?;
                sleeping = body.sleeping;
                let m = body.integration_state();
                for j in 0..3 {
                    angular[j] = m.angular_velocity_core[j] + m.angular_velocity_change_core[j];
                }
            }
        }
        write!(out, "{i}")?;
        for v in vals {
            write!(out, ",{v:?}")?;
        }
        writeln!(
            out,
            ",{sleeping},{sector},{energy},{lives},{events},{:?},{:?},{:?},{:?}",
            angular[0],
            angular[1],
            angular[2],
            sim.hooks().timer_state().sr_api_ms
        )?;
        if events.contains("OnPreEndLevel") || events.contains("OnGameOver") {
            break;
        }
    }
    out.flush()?;
    Ok(())
}
