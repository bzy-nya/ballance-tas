//! Headless diagnostic export. Build with x87-native and physics-trace.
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
    if args.len() != 7 {
        return Err("audit_trace RECORD.tas BODY.csv SCHEDULE.txt POSE.bin LIMIT LEVEL".into());
    }
    let limit = args[5].to_string_lossy().parse::<usize>()?;
    let level = args[6].to_string_lossy().parse::<u8>()?;
    let movie = Recording::decode(&std::fs::read(&args[1])?)?;
    let mode = GameplayRuntime::Rules;
    let (mut assets, cfg) =
        environment::load_for_headless_runtime(Path::new("assets"), b"..", level, mode)?;
    player_hotfix::skip_opening(&mut assets)?;
    let (mut sim, _) =
        replay::bootstrap_headless_loaded(assets, cfg, level, mode, PlayMinionMode::Original)?;
    let mut body_log = BufWriter::new(File::create(&args[2])?);
    let mut schedule_log = BufWriter::new(File::create(&args[3])?);
    let mut poses = BufWriter::new(File::create(&args[4])?);
    let inputs = movie.inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly);
    for (i, input) in inputs.take(limit).enumerate() {
        let obs = sim.step_with_observation(&input, ObservationMode::Gameplay)?;
        let player = obs
            .world
            .as_ref()
            .and_then(|w| w.level.as_ref())
            .and_then(|l| l.ball_entity);
        let world = sim.physics_world();
        let p = world.progress();
        let (checks, seed) = world.movement_schedule();
        writeln!(
            schedule_log,
            "{i} {:?} {checks} {seed:08x} {} {:?}",
            p.last_psi_seconds, p.psi_steps, p.time_seconds
        )?;
        let scene = sim.runtime_state().scene();
        let scene = scene.borrow();
        // Little-endian 4x4 CK world matrix per input, NaN if no player exists.
        let matrix = player.and_then(|id| scene.matrix(id).ok());
        for row in 0..4 {
            for col in 0..4 {
                let value = matrix.as_ref().map_or(f32::NAN, |m| m[row][col] as f32);
                poses.write_all(&value.to_le_bytes())?;
            }
        }
        let Some(id) = player else { continue };
        let Ok(body) = world.body(id) else { continue };
        let name = String::from_utf8_lossy(&scene.object(id)?.name);
        let m = body.integration_state();
        write!(
            body_log,
            "{i},{name},{id},{},{}",
            p.psi_steps, body.sleeping
        )?;
        for x in m.last_psi_position {
            write!(body_log, ",{x:?}")?;
        }
        for v in [
            m.velocity,
            m.velocity_change,
            m.angular_velocity_core,
            m.angular_velocity_change_core,
        ] {
            for x in v {
                write!(body_log, ",{x:?}")?;
            }
        }
        write!(
            body_log,
            ",{:?},{:?}",
            m.last_psi_time, m.inverse_interpolation_duration
        )?;
        for x in m.interpolation_velocity {
            write!(body_log, ",{x:?}")?;
        }
        for q in [m.last_psi_orientation, m.next_psi_orientation] {
            for x in q {
                write!(body_log, ",{x:?}")?;
            }
        }
        writeln!(body_log)?;
    }
    body_log.flush()?;
    schedule_log.flush()?;
    poses.flush()?;
    Ok(())
}
