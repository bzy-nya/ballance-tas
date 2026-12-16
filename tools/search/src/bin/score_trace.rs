//! Trace BML+ 0.3.4's per-frame SR clock and the in-game energy and lives.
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
    if args.len() != 5 || !Path::new(&args[2]).extension().is_some_and(|x| x == "csv") {
        return Err("score_trace.exe RECORD.tas OUT.csv LIMIT LEVEL".into());
    }
    let limit = args[3].to_string_lossy().parse::<usize>()?;
    let level = args[4].to_string_lossy().parse::<u8>()?;
    let movie = Recording::decode(&std::fs::read(&args[1])?)?;
    let runtime = GameplayRuntime::Rules;
    let (mut resources, config) =
        environment::load_for_headless_runtime(Path::new("assets"), b"..", level, runtime)?;
    player_hotfix::skip_opening(&mut resources)?;
    let (mut sim, _) = replay::bootstrap_headless_loaded(
        resources,
        config,
        level,
        runtime,
        PlayMinionMode::Original,
    )?;
    let mut out = BufWriter::new(File::create(&args[2])?);
    writeln!(out, "frame,sr_ms,running,hs,energy,lives,events")?;
    let inputs = movie.inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly);
    for (index, input) in inputs.take(limit).enumerate() {
        let obs = sim.step_with_observation(&input, ObservationMode::Gameplay)?;
        let state = obs.world.as_ref().and_then(|w| w.level.as_ref());
        let (points, lives) = state.map(|l| (l.score, l.lives)).unwrap_or_default();
        let events = obs
            .events
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>()
            .join("|");
        let clock = sim.hooks().timer_state();
        // BML's in-level GetHSScore excludes the level bonus.
        let hs = points + 200 * lives;
        writeln!(
            out,
            "{index},{},{},{hs},{points},{lives},{events}",
            f64::from(clock.sr_api_ms),
            clock.sr_running
        )?;
        if events.contains("OnPreEndLevel") || events.contains("OnGameOver") {
            break;
        }
    }
    out.flush()?;
    Ok(())
}
