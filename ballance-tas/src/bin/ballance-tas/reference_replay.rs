//! Stop at the first player-state divergence from a captured original process.
//! This caller-side diagnostic never corrects simulation state.

use ballance_core::runtime::GameplayRuntime;
use ballance_tas::{
    compat::{PlayMinionMode, player_hotfix},
    environment, replay,
    tas::{KeyBindings, KeyboardSemantics, Recording},
    world_reference::read_json_member,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

fn equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal(a, b))
        }
        (Value::Number(a), Value::Number(b)) => {
            a.as_f64().unwrap().to_bits() == b.as_f64().unwrap().to_bits()
        }
        _ => a == b,
    }
}

pub(super) fn run(
    args: &[String],
    default_gameplay: GameplayRuntime,
) -> Result<bool, Box<dyn std::error::Error>> {
    const USAGE: &str = "usage: ballance-tas reference-replay ASSETS REFERENCE.tar.gz [FRAME_LIMIT] [--frames N] [--ballance-runtime] [--suppress-sound-instances | --rewrite-play-minion]";
    let mut gameplay = default_gameplay;
    let mut play_minion = PlayMinionMode::Original;
    let mut limit: Option<usize> = None;
    let mut positionals: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(true);
            }
            "--ballance-runtime" => gameplay = GameplayRuntime::Rules,
            "--suppress-sound-instances" => play_minion = PlayMinionMode::Intercept,
            "--rewrite-play-minion" => play_minion = PlayMinionMode::Rewrite,
            "--frames" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or("missing value for --frames")?
                    .parse::<usize>()?;
                limit = Some(value);
            }
            flag if flag.starts_with("--") => {
                return Err(format!("unknown reference-replay option '{flag}'").into());
            }
            pos => positionals.push(pos),
        }
        i += 1;
    }
    if !(2..=3).contains(&positionals.len()) {
        return Err(USAGE.into());
    }
    let limit = match (limit, positionals.get(2)) {
        (Some(_), Some(_)) => return Err("specify either FRAME_LIMIT or --frames, not both".into()),
        (Some(v), None) => v,
        (None, Some(raw)) => raw.parse::<usize>()?,
        (None, None) => usize::MAX,
    };

    let report = run_replay(
        Path::new(positionals[0]),
        Path::new(positionals[1]),
        limit,
        gameplay,
        play_minion,
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(report["status"] == "matched_to_level_finish"
        || report["status"] == "matched_to_input_exhaustion")
}

fn run_replay(
    assets_root: &Path,
    reference_path: &Path,
    limit: usize,
    gameplay: GameplayRuntime,
    play_minion: PlayMinionMode,
) -> Result<Value, Box<dyn std::error::Error>> {
    let progress = std::env::var("BALLANCE_REFERENCE_PROGRESS")
        .ok()
        .map(|s| s.parse::<usize>())
        .transpose()?
        .filter(|n| *n > 0);
    if progress.is_some() {
        eprintln!("loading reference metadata");
    }
    let manifest = read_json_member(reference_path, "manifest.json")?;
    let trajectory = read_json_member(reference_path, "trajectory.json")?;
    let cores_json = read_json_member(reference_path, "cores.json")?;
    if progress.is_some() {
        eprintln!("loaded reference metadata");
    }
    if manifest["schema"] != "ballance-original-reference-pack-v1"
        || manifest["complete_world"] != true
    {
        return Err("reference is not a complete original-process capture".into());
    }
    let level = manifest["level"]
        .as_u64()
        .ok_or("missing reference level")? as u8;
    let (mut resources, mut config) =
        environment::load_for_headless_runtime(assets_root, b"..", level, gameplay)?;
    for resource in resources.entries() {
        if manifest["resources"][&resource.path] != resource.sha256 {
            return Err(format!("reference resource mismatch: {}", resource.path).into());
        }
    }
    if gameplay == GameplayRuntime::Virtools {
        environment::apply_reference_environment(
            &mut resources,
            &mut config,
            manifest["environment"].as_str(),
        )?;
    }
    let expected_hash = manifest["recording"]["sha256"]
        .as_str()
        .ok_or("missing recording hash")?;
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/tas");
    let movie = std::fs::read_dir(corpus)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|p| p.extension().is_some_and(|v| v == "tas"))
        .find_map(|path| {
            let data = std::fs::read(path).ok()?;
            (format!("{:x}", Sha256::digest(&data)) == expected_hash).then_some(data)
        })
        .ok_or("reference recording is absent from the TAS corpus")?;
    let movie = Recording::decode(&movie)?;
    player_hotfix::skip_opening(&mut resources)?;
    let (mut simulation, startup) =
        replay::bootstrap_headless_loaded(resources, config, level, gameplay, play_minion)?;
    let core_frames = cores_json["frames"]
        .as_array()
        .ok_or("missing core frames")?;
    let offset = trajectory["alignment"]["input_index_offset"]
        .as_i64()
        .ok_or("missing frame alignment")?;
    let gui: BTreeMap<_, _> = trajectory["frames"]
        .as_array()
        .ok_or("missing GUI frames")?
        .iter()
        .filter_map(|r| {
            let i = r["display_frame"].as_i64()? + offset;
            (i >= 0).then_some((i as usize, r))
        })
        .collect();
    if gui.is_empty() || gui.keys().copied().ne(0..gui.len()) {
        return Err("reference GUI samples are empty or noncontiguous".into());
    }
    let input_exhausted = manifest["outcome"] == "input_exhausted";
    let callbacks = manifest["audit"]["events"].as_array().into_iter().flatten();
    let expected_finish = callbacks
        .clone()
        .find(|event| event["event"] == "LevelFinish" && event["phase"] == "before")
        .and_then(|event| event["display_frame"].as_u64())
        .map(|cursor| cursor as usize);
    let expected_game_overs = callbacks
        .filter(|event| event["event"] == "GameOver" && event["phase"] == "before")
        .filter_map(|event| {
            event["display_frame"]
                .as_u64()
                .map(|cursor| cursor as usize)
        })
        .collect::<Vec<_>>();
    if !input_exhausted && expected_finish.is_none() {
        return Err("reference level finish callback is absent".into());
    }
    let input_count = movie.frames().len();
    if input_exhausted
        && (manifest["audit"]["tas_input_end"]["native_input_count"].as_u64()
            != Some(input_count as u64)
            || !(gui.len()..=gui.len() + 1).contains(&input_count))
    {
        return Err("reference exhaustion and sampled input ranges disagree".into());
    }
    let mut cores = BTreeMap::new();
    for record in core_frames {
        let mut index = record["input_index"]
            .as_u64()
            .ok_or("missing core input index")? as usize;
        if input_exhausted
            && input_count == gui.len() + 1
            && index.checked_add(1) == Some(gui.len())
            && cores.contains_key(&index)
        {
            index += 1;
            if cores.contains_key(&index) {
                return Err("multiple core samples after the last GUI label".into());
            }
        }
        cores.insert(index, record);
    }
    let mut events = Vec::new();
    let mut compared = 0;
    let mut sampled = 0;
    let mut frames = 0;
    let mut first = None;
    let mut finished = false;
    let mut game_overs = Vec::new();
    let mut unexpected_game_over = false;
    let start = std::time::Instant::now();
    for (index, input) in movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .take(limit)
        .enumerate()
    {
        if progress.is_some_and(|n| index % n == 0) {
            eprintln!("input {index}");
        }
        let observation = simulation.step(&input)?.clone();
        frames = index + 1;
        for event in &observation.events {
            events.push(json!({"input_index":index,"name":event.name}));
            finished |= event.name == "OnLevelFinish";
            if event.name == "OnGameOver" {
                game_overs.push(index);
            }
        }
        let expected_count = expected_game_overs.partition_point(|&cursor| cursor <= index);
        unexpected_game_over = game_overs != expected_game_overs[..expected_count];
        let gui_sample = gui.get(&index);
        if gui_sample.is_none() && !cores.contains_key(&index) {
            if input_exhausted && !finished && !unexpected_game_over {
                continue;
            }
            break;
        }
        let id = observation
            .world
            .as_ref()
            .and_then(|w| w.level.as_ref())
            .and_then(|l| l.ball_entity);
        let body = id.and_then(|id| simulation.physics_world().body(id).ok());
        let mut differences = BTreeMap::new();
        match (body, cores.get(&index)) {
            (Some(body), Some(expected)) => {
                let actual = serde_json::to_value(body.integration_state())?;
                for (field, value) in actual.as_object().unwrap() {
                    if !equal(value, &expected[field]) {
                        differences.insert(
                            format!("core.{field}"),
                            json!({"actual":value,"original":expected[field]}),
                        );
                    }
                }
                compared += 1;
            }
            (None, None) => (),
            _ => {
                differences.insert(
                    "physical_player_presence".into(),
                    json!({"actual":body.is_some(),"original":cores.contains_key(&index)}),
                );
            }
        }
        match (&observation.ball, gui_sample) {
            (Some(ball), Some(expected)) => {
                for (field, values) in [("position", ball.position), ("velocity", ball.velocity)] {
                    let actual = json!(values.map(f64::from));
                    if !expected[field].is_null() && !equal(&actual, &expected[field]) {
                        differences.insert(
                            format!("gui.{field}"),
                            json!({"actual":actual,"original":expected[field]}),
                        );
                    }
                }
            }
            (None, Some(expected))
                if !expected["position"].is_null() && cores.contains_key(&index) =>
            {
                differences.insert(
                    "gui.player_presence".into(),
                    json!({"actual":false,"original":true}),
                );
            }
            _ => (),
        }
        if !differences.is_empty() {
            let world = simulation.physics_world();
            let scene = simulation.runtime_state().scene();
            let scene = scene.borrow();
            first = Some(
                json!({"input_index":index,"physics_s":world.progress().time_seconds,"differences":differences,"ball_id":id,
                "dynamic_cores":world.bodies().filter(|b|!b.fixed).map(|b|json!({"id":b.id,"name":scene.object(b.id).ok().map(|o|String::from_utf8_lossy(&o.name).into_owned()),"state":b.integration_state()})).collect::<Vec<_>>(),
                "contacts":world.contacts().map(|c|format!("{c:?}")).collect::<Vec<_>>() }),
            );
            break;
        }
        sampled += usize::from(gui_sample.is_some());
        if finished || unexpected_game_over {
            break;
        }
    }
    let status = if first.is_some() {
        "diverged"
    } else if unexpected_game_over {
        "unexpected_game_over"
    } else if finished
        && !input_exhausted
        && sampled == gui.len()
        && expected_finish == frames.checked_sub(1)
    {
        "matched_to_level_finish"
    } else if finished {
        "unexpected_level_finish"
    } else if input_exhausted && frames == input_count && sampled == gui.len() {
        "matched_to_input_exhaustion"
    } else if frames >= limit {
        "matched_prefix_to_limit"
    } else {
        "input_or_reference_exhausted"
    };
    Ok(
        json!({"reference":reference_path,"level":level,"recording_sha256":expected_hash,"startup_frames":startup,"frames":frames,"matched_samples":sampled,"reference_samples":gui.len(),"compared_player_cores":compared,"first_difference":first,"finished":finished,"game_over":!game_overs.is_empty(),"status":status,"events":events,"simulation_ms":start.elapsed().as_secs_f64()*1000.,"gameplay_runtime":gameplay,"gameplay_runtime_stats":simulation.gameplay_runtime_stats(),"play_minion_mode":play_minion,"rewritten_play_minion_nodes":simulation.hooks().rewritten_play_minion_nodes(),"suppress_sound_instances":play_minion == PlayMinionMode::Intercept,"suppressed_sound_calls":simulation.hooks().suppressed_sound_calls(),"scope":"player GUI position/velocity and all exported player core fields; exact prefix, not full-world parity","identity":simulation.identity()}),
    )
}
