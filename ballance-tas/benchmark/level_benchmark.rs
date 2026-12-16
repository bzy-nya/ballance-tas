//! Run from the workspace root with --release. Arguments: LEVEL TAS FRAMES RUNS.
//! FRAMES=0 replays until checkpoint, death, or the end of the tape.
use ballance_core::{Simulation, input::InputFrame, observation::LevelPhase, physics::DeltaTime};
use ballance_tas::{
    compat::{BmlCompatibility, advance_to_tas_start, sr_timer::SrTimerVersion},
    tas::{KeyBindings, KeyboardSemantics, Recording},
};
use std::{path::Path, time::Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if cfg!(debug_assertions) {
        return Err("use --release for this benchmark".into());
    }
    let native =
        !cfg!(feature = "virtools") || std::env::args().any(|arg| arg == "--ballance-runtime");
    let args: Vec<_> = std::env::args()
        .skip(1)
        .filter(|arg| arg != "--bench" && arg != "--ballance-runtime")
        .collect();
    if args.len() != 4 {
        return Err("expected LEVEL TAS FRAMES RUNS, for example Level_02 fixtures/tas/SR02_a0c50cf0d1b4.tas 1000 3".into());
    }
    let limit: usize = args[2].parse()?;
    let runs: usize = args[3].parse()?;
    if runs == 0 {
        return Err("RUNS must be positive".into());
    }
    let selected = args[0]
        .strip_prefix("Level_")
        .ok_or("expected Level_XX")?
        .parse::<u8>()?;
    let loading = Instant::now();
    let (assets, config) = if native {
        ballance_tas::environment::load_for_headless_runtime(
            Path::new("assets"),
            b"..",
            selected,
            ballance_core::runtime::GameplayRuntime::Rules,
        )?
    } else {
        ballance_tas::environment::load(Path::new("assets"), b"..")?
    };
    let movie = Recording::decode(&std::fs::read(&args[1])?)?;
    let load_ms = loading.elapsed().as_secs_f64() * 1000.0;
    let mut results = Vec::new();
    let mut rates = Vec::new();
    for _ in 0..runs {
        let resetting = Instant::now();
        let mut simulation = Simulation::with_hooks(
            assets.clone(),
            config.clone(),
            BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlusA6300084, selected)?,
        )?;
        let reset_ms = resetting.elapsed().as_secs_f64() * 1000.0;
        let startup = InputFrame {
            delta: DeltaTime::from_hz(264.0)?,
            state: Default::default(),
        };
        let startup_frames = advance_to_tas_start(
            &mut simulation,
            std::iter::repeat_n(startup, 100_000),
            |_| {},
        )?;
        let start = Instant::now();
        let mut frames = 0;
        let mut status = simulation.hooks().phase();
        for (frame, input) in movie
            .inputs(KeyBindings::default(), KeyboardSemantics::LookAheadRelease)
            .take(if limit == 0 { usize::MAX } else { limit })
            .enumerate()
        {
            simulation.step(&input)?;
            let observation = simulation.observation().unwrap();
            frames = frame + 1;
            status = simulation.hooks().phase();
            if matches!(status, Some(LevelPhase::Dead | LevelPhase::Finished))
                || observation
                    .events
                    .iter()
                    .any(|e| e.name == "OnPostCheckpointReached")
            {
                break;
            }
        }
        let seconds = start.elapsed().as_secs_f64();
        let fps = frames as f64 / seconds;
        rates.push(fps);
        results.push(serde_json::json!({"frames":frames,"host_ms":seconds*1000.0,"fps":fps,"reset_ms":reset_ms,"startup_frames":startup_frames,"status":format!("{status:?}")}));
    }
    rates.sort_by(f64::total_cmp);
    println!(
        "{}",
        serde_json::to_string_pretty(
            &serde_json::json!({"runtime":if native {"ballance-runtime"} else {"virtools"},"level":args[0],"tas":args[1],"frame_limit":limit,"worker_threads":rayon::current_num_threads(),"architecture":std::env::consts::ARCH,"load_ms":load_ms,"runs":results,"minimum_fps":rates[0],"median_fps":rates[rates.len()/2],"target_fps":1000,"target_met_every_run":rates[0]>=1000.0,"scope":"Authored movie frames, scripts and manager phase; excludes resource decode/reset/startup and trace I/O; no original-game parity claim"})
        )?
    );
    Ok(())
}
