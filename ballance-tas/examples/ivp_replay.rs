//! Run the Rust scene and scripts with a separate Physics_RT.dll host.
use ballance_core::Simulation;
use ballance_tas::{
    compat::{BmlCompatibility, sr_timer::SrTimerVersion},
    reference::PhysicsProcess,
    tas::{KeyBindings, KeyboardSemantics, Recording},
};
use std::{io::Write, path::Path};

fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() < 6 {
        return Err("usage: ivp_replay ASSETS INPUT.tas LEVEL PHYSICS_RT_LAUNCHER Physics_RT.dll TRACE.jsonl [held|lookahead] [skip-opening]".into());
    }
    let level: u8 = args[2].parse()?;
    let semantics = match args.get(6).map(String::as_str).unwrap_or("held") {
        "held" => KeyboardSemantics::LegacyHeldOnly,
        "lookahead" => KeyboardSemantics::LookAheadRelease,
        _ => return Err("expected held or lookahead".into()),
    };
    let (mut assets, config) = ballance_tas::environment::load(Path::new(&args[0]), b"..")?;
    let skip_opening = args.get(7).is_some();
    if let Some(option) = args.get(7) {
        if option != "skip-opening" {
            return Err("expected skip-opening".into());
        }
        ballance_tas::compat::player_hotfix::skip_opening(&mut assets)?;
    }
    let movie = Recording::decode(&std::fs::read(&args[1])?)?;
    let driver = PhysicsProcess::physics_rt(Path::new(&args[3]), Path::new(&args[4]))?;
    let stats = driver.stats.clone();
    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, level)?;
    let mut simulation = Simulation::with_physics_driver(assets, config, hooks, Box::new(driver))?;
    let tracing = args[5] != "-";
    let writer: Box<dyn Write> = if tracing {
        Box::new(std::fs::File::create(&args[5])?)
    } else {
        Box::new(std::io::sink())
    };
    let mut trace = std::io::BufWriter::new(writer);
    writeln!(
        trace,
        "{}",
        serde_json::json!({"identity":simulation.identity(),"tas":args[1],"level":level,"keyboard":format!("{semantics:?}")})
    )?;
    let start = std::time::Instant::now();
    let mut startup_frames = 0;
    for startup in ballance_tas::replay::startup_inputs() {
        if simulation.hooks().ready() {
            break;
        }
        if startup_frames >= 100_000 {
            return Err("TAS startup limit".into());
        }
        let observation = simulation.step(&startup)?;
        if !observation.events.is_empty() {
            writeln!(
                trace,
                "{}",
                serde_json::json!({"startup":startup_frames,"observation":observation})
            )?;
        }
        startup_frames += 1;
    }
    let startup_ms = start.elapsed().as_secs_f64() * 1000.0;
    let native_before = stats.lock().unwrap().clone();
    let start = std::time::Instant::now();
    let mut checkpoint = false;
    let mut finished = false;
    let mut game_over = false;
    let mut events = Vec::new();
    let mut frames = 0;
    let mut first_ball = None;
    let mut first_active = None;
    let mut last = None;
    for (frame, input) in movie.inputs(KeyBindings::default(), semantics).enumerate() {
        simulation
            .step(&input)
            .map_err(|e| format!("movie frame {frame}: {e}"))?;
        let observation = simulation.observation().unwrap();
        if observation.ball.is_some() && first_ball.is_none() {
            first_ball = Some(serde_json::json!({"frame":frame,"ball":observation.ball}));
        }
        for event in &observation.events {
            eprintln!("frame {frame}: {}", event.name);
            events
                .push(serde_json::json!({"frame":frame,"name":event.name,"ball":observation.ball}));
            checkpoint |= event.name == "OnPostCheckpointReached";
            finished |= event.name == "OnLevelFinish";
            game_over |= event.name == "OnGameOver";
            if event.name == "OnCounterActive" && first_active.is_none() {
                first_active = Some(serde_json::json!({"frame":frame,"ball":observation.ball}));
            }
        }
        if tracing {
            writeln!(
                trace,
                "{}",
                serde_json::json!({"movie_frame":frame,"physics_s":simulation.physics_world().progress().time_seconds,"observation":observation})
            )?;
        }
        last = observation.ball.clone();
        frames = frame + 1;
        if finished || game_over {
            break;
        }
    }
    trace.flush()?;
    let host_ms = start.elapsed().as_secs_f64() * 1000.0;
    let stats = stats.lock().unwrap().clone();
    let native_ms = stats.native_step_ms - native_before.native_step_ms;
    let report = serde_json::json!({"success":finished,"checkpoint":checkpoint,"finished":finished,"game_over":game_over,
        "level":level,"tas":args[1],"keyboard":format!("{semantics:?}"),"startup_frames":startup_frames,"startup_ms":startup_ms,
        "frames":frames,"tas_frames":movie.frames().len(),"first_ball":first_ball,"first_active":first_active,"last_ball":last,
        "host_ms":host_ms,"loop_fps":frames as f64*1000.0/host_ms,"native_step_ms":native_ms,"native_step_fps":(stats.native_steps-native_before.native_steps) as f64*1000.0/native_ms,
        "events":events,"runtime_identity":simulation.identity(),"stats":stats,"trace":args[5],"sr_timer_version":"BmlPlus034","player_skip_opening":skip_opening,"scope":"external Physics_RT host with Rust scene and scripts"});
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(finished)
}
fn main() {
    match run() {
        Ok(true) => (),
        Ok(false) => std::process::exit(1),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
}
