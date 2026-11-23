use ballance_core::level::definition::LevelData;
use ballance_core::simulation::ExtraRewardMode;
use ballance_core::{resources::ResourcePack, runtime::GameplayRuntime, tas_support::PlayMinionMode};
use std::io::Write;
use std::path::{Component, Path};

pub(super) fn replay(
    root: &Path,
    tas: &Path,
    level: &str,
    trace: Option<&Path>,
    play_minion: PlayMinionMode,
    gameplay: GameplayRuntime,
    extra_rewards: ExtraRewardMode,
) -> Result<bool, Box<dyn std::error::Error>> {
    use ballance_core::{
        Simulation,
        observation::{LevelPhase, ObservationMode},
    };
    use ballance_tas::{
        compat::{BmlCompatibility, advance_to_tas_start, sr_timer::SrTimerVersion},
        tas::{KeyBindings, KeyboardSemantics, Recording},
    };
    let selected = level
        .strip_prefix("Level_")
        .ok_or("expected Level_XX")?
        .parse::<u8>()?;
    let loading = std::time::Instant::now();
    // The original player runs in Bin; installed database paths are relative
    // to its parent. The mount is explicit caller-side environment preparation.
    let (assets, mut config) =
        ballance_tas::environment::load_for_headless_runtime(root, b"..", selected, gameplay)?;
    config.extra_rewards = extra_rewards;
    let load_ms = loading.elapsed().as_secs_f64() * 1000.0;
    let resetting = std::time::Instant::now();
    let mut simulation = Simulation::with_hooks(
        assets,
        config,
        BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, selected)?
            .with_play_minion_mode(play_minion)
            .with_gameplay_runtime(gameplay)?,
    )?;
    let reset_ms = resetting.elapsed().as_secs_f64() * 1000.0;
    let movie = Recording::decode(&std::fs::read(tas)?)?;
    let startup_frames = advance_to_tas_start(
        &mut simulation,
        ballance_tas::replay::startup_inputs().take(100_000),
        |_| {},
    )
    .map_err(|e| format!("startup frame {}: {e}", simulation.next_frame()))?;
    let mut writer: Option<std::io::BufWriter<std::fs::File>> = None;
    let start = std::time::Instant::now();
    let mut elapsed = 0.0;
    let mut frames = 0;
    let mut success = false;
    let mut last = None;
    let mut status = simulation.hooks().phase();
    for (frame, input) in movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .enumerate()
    {
        elapsed += f64::from(input.delta.millis());
        simulation
            .step_with_observation(&input, ObservationMode::Gameplay)
            .map_err(|e| format!("movie frame {frame}: {e}; last ball {last:?}"))?;
        let observation = simulation.observation().unwrap();
        frames = frame + 1;
        status = simulation.hooks().phase();
        let game_frame = observation.frame;
        let events = &observation.events;
        let ball = observation.ball.clone();
        if writer.is_none()
            && let Some(path) = trace
        {
            let mut w = std::io::BufWriter::new(std::fs::File::create(path)?);
            writeln!(
                w,
                "movie_frame,game_frame,input_ms,physics_s,keys,ball_present,x,y,z,vx,vy,vz"
            )?;
            writer = Some(w);
        }
        if let Some(w) = &mut writer {
            if let Some(ball) = &ball {
                writeln!(
                    w,
                    "{frame},{game_frame},{elapsed},{},{},true,{},{},{},{},{},{}",
                    simulation.physics_world().progress().time_seconds,
                    movie.frames()[frame].keys.0,
                    ball.position[0],
                    ball.position[1],
                    ball.position[2],
                    ball.velocity[0],
                    ball.velocity[1],
                    ball.velocity[2]
                )?;
            } else {
                writeln!(
                    w,
                    "{frame},{game_frame},{elapsed},{},{},false,,,,,,",
                    simulation.physics_world().progress().time_seconds,
                    movie.frames()[frame].keys.0
                )?;
            }
        }
        if ball.is_some() {
            last = ball;
        }
        success = status == Some(LevelPhase::Finished)
            || events.iter().any(|e| e.name == "OnPostCheckpointReached");
        if success || status == Some(LevelPhase::Dead) {
            break;
        }
    }
    if let Some(w) = &mut writer {
        w.flush()?;
    }
    println!(
        "{}",
        serde_json::to_string_pretty(
            &serde_json::json!({"success":success,"startup_frames":startup_frames,"sr_timer":simulation.hooks().timer_state(),"level":level,"tas":tas,"frames":frames,"input_ms":elapsed,"physics_s":simulation.physics_world().progress().time_seconds,"status":format!("{status:?}"),"ball":last,"load_ms":load_ms,"reset_ms":reset_ms,"host_ms":start.elapsed().as_secs_f64()*1000.0,"gameplay_runtime":gameplay,"gameplay_runtime_stats":simulation.gameplay_runtime_stats(),"play_minion_mode":play_minion,"rewritten_play_minion_nodes":simulation.hooks().rewritten_play_minion_nodes(),"suppress_sound_instances":play_minion == PlayMinionMode::Intercept,"suppressed_sound_calls":simulation.hooks().suppressed_sound_calls(),"implementation":"functional contact world; original trajectory parity not validated"})
        )?
    );
    Ok(success)
}

pub(super) fn inspect(
    root: &Path,
    level_file: &str,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    if !matches!(
        Path::new(level_file)
            .components()
            .collect::<Vec<_>>()
            .as_slice(),
        [Component::Normal(_)]
    ) {
        return Err("level must be a file name, for example Level_01.NMO".into());
    }
    let assets = ResourcePack::load(root)?;
    let level = assets.resource(level_file)?;
    let levelinit = assets.resource("Levelinit")?;
    let balls = assets.resource("Balls")?;
    let data = LevelData::read(&level, &levelinit, &balls, level_file)?;
    Ok(serde_json::json!({
        "objects":level.document.objects.len(),"meshes":level.meshes.len(),"entities":level.entities.len(),
        "vertices":level.meshes.values().map(|m|m.positions.len()).sum::<usize>(),
        "triangles":level.meshes.values().map(|m|m.triangles.len()).sum::<usize>(),
        "level":data,
    }))
}
