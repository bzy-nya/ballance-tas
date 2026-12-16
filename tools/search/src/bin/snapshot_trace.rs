//! Run from the bzy-nya workspace root, with its assets/ directory present.
use ballance_core::{
    observation::ObservationMode,
    runtime::GameplayRuntime,
    tas_support::{FrameEventFlags as F, PlayMinionMode},
};
use ballance_tas::{
    compat::player_hotfix,
    environment, replay,
    tas::{Buttons, KeyBindings, KeyboardSemantics, Recording},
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
        return Err("snapshot_trace.exe RECORD.tas OUT.csv [LIMIT] [LEVEL]".into());
    }
    let level = args
        .get(4)
        .map(|s| s.to_string_lossy().parse::<u8>())
        .transpose()?
        .unwrap_or(13);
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
    let (boot, _) =
        replay::bootstrap_headless_loaded(assets, cfg, level, runtime, PlayMinionMode::Original)?;
    let mut sim = boot.into_search()?;
    let mut trials = 0usize;
    let mut checkpoint_due = false;
    let altered = Recording::new(
        movie
            .frames()
            .iter()
            .map(|f| {
                let mut f = *f;
                f.keys = Buttons(if f.keys.0 & 8 != 0 { 5 } else { 10 });
                f
            })
            .collect(),
    )?;
    let edits: Vec<_> = altered
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .collect();
    let mut out = BufWriter::new(File::create(&args[2])?);
    writeln!(
        out,
        "frame,scene_x,scene_y,scene_z,vel_x,vel_y,vel_z,core_x,core_y,core_z,sleeping,sector,energy,lives,events,ang_vel_x,ang_vel_y,ang_vel_z"
    )?;
    let inputs = movie.inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly);
    for (i, input) in inputs.take(limit).enumerate() {
        // Visit a different suffix around gameplay events. Then either restore
        // the same simulation in place or clone a child from the snapshot.
        if i > 820 && (i % 997 == 0 || checkpoint_due) {
            let cp = sim.checkpoint()?;
            for edit in edits.iter().skip(i).take(31) {
                sim.step_headless(edit)?;
                let flags = sim.hooks().frame_events();
                if flags.intersects(F::GAME_OVER.union(F::FINISH_REACHED)) {
                    break;
                }
            }
            if trials % 4 == 3 {
                sim = cp.clone_simulation()?;
            } else {
                sim.restore_checkpoint(&cp)?;
            }
            trials += 1;
        }
        let obs = sim.step_with_observation(&input, ObservationMode::Gameplay)?;
        let level = obs.world.as_ref().and_then(|w| w.level.as_ref());
        let player = level.and_then(|l| l.ball_entity);
        let (sector, energy, lives) = level
            .map(|l| (l.sector, l.score, l.lives))
            .unwrap_or_default();
        let ball = obs.ball.clone();
        let flags = sim.hooks().frame_events();
        checkpoint_due = flags.intersects(
            F::PRE_CHECKPOINT
                .union(F::POST_CHECKPOINT)
                .union(F::PAUSE)
                .union(F::RESUME)
                .union(F::COUNTER_INACTIVE)
                .union(F::COUNTER_ACTIVE),
        );
        let mut events = String::new();
        for (flag, label) in [
            (F::PRE_START_MENU, "OnPreStartMenu"),
            (F::POST_START_MENU, "OnPostStartMenu"),
            (F::PRE_LOAD, "OnPreLoadLevel"),
            (F::POST_LOAD, "OnPostLoadLevel"),
            (F::START, "OnStartLevel"),
            (F::PAUSE, "OnPauseLevel"),
            (F::RESUME, "OnUnpauseLevel"),
            (F::DEAD, "OnDead"),
            (F::QUIT, "OnExitGame"),
            (F::PRE_RESET, "OnPreResetLevel"),
            (F::POST_RESET, "OnPostResetLevel"),
            (F::PRE_EXIT, "OnPreExitLevel"),
            (F::POST_EXIT, "OnPostExitLevel"),
            (F::PRE_NEXT, "OnPreNextLevel"),
            (F::POST_NEXT, "OnPostNextLevel"),
            (F::COUNTER_ACTIVE, "OnCounterActive"),
            (F::COUNTER_INACTIVE, "OnCounterInactive"),
            (F::PRE_CHECKPOINT, "OnPreCheckpointReached"),
            (F::POST_CHECKPOINT, "OnPostCheckpointReached"),
            (F::FINISH_REACHED, "OnLevelFinish"),
            (F::GAME_OVER, "OnGameOver"),
            (F::PRE_END, "OnPreEndLevel"),
            (F::END_MENU.union(F::HIGH_SCORE), "OnPostEndLevel"),
        ] {
            if flags.intersects(flag) {
                if !events.is_empty() {
                    events.push('|');
                }
                events.push_str(label);
            }
        }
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
            ",{sleeping},{sector},{energy},{lives},{events},{:?},{:?},{:?}",
            angular[0], angular[1], angular[2]
        )?;
        if events.contains("OnPreEndLevel") || events.contains("OnGameOver") {
            break;
        }
    }
    eprintln!("snapshots={trials}");
    out.flush()?;
    Ok(())
}
