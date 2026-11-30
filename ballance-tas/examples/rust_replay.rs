//! Replay through the pure Rust simulation, preserving every recorded frame duration.
use ballance_core::{Simulation, observation::ObservationMode};
use ballance_tas::{
    compat::{BmlCompatibility, PlayMinionMode, sr_timer::SrTimerVersion},
    tas::{KeyBindings, KeyboardSemantics, Recording},
};
use std::{io::Write, path::Path};

fn contact_triangle(
    world: &ballance_core::physics::world::PhysicsWorld,
    c: &ballance_core::physics::world::Contact,
) -> serde_json::Value {
    use ballance_core::physics::world::Shape;
    fn find(shape: &Shape, feature: u64) -> Option<[[f64; 3]; 3]> {
        match shape {
            Shape::TriangleMesh(mesh) | Shape::Convex(mesh) => {
                let mut triangles = Vec::new();
                mesh.query(mesh.bounds, &mut triangles);
                triangles
                    .into_iter()
                    .find(|t| u64::from(t.feature) == feature)
                    .map(|t| t.vertices)
            }
            Shape::Compound(parts) => parts.iter().find_map(|p| find(p, feature)),
            _ => None,
        }
    }
    for id in [c.key.a, c.key.b] {
        if let Ok(body) = world.body(id) {
            if let Some(vertices) = find(&body.shape, c.key.feature) {
                let neighbors = if std::env::var_os("BALLANCE_CONTACT_NEIGHBORS").is_some() {
                    match &body.shape {
                        Shape::TriangleMesh(mesh) | Shape::Convex(mesh) => mesh
                            .triangles()
                            .iter()
                            .filter(|t| {
                                t.vertices.iter().filter(|p| vertices.contains(p)).count() >= 2
                            })
                            .map(|t| serde_json::json!({"feature":t.feature,"vertices":t.vertices}))
                            .collect::<Vec<_>>(),
                        _ => Vec::new(),
                    }
                } else {
                    Vec::new()
                };
                return serde_json::json!({"vertices":vertices,"orientation":body.orientation,"position":body.origin(),"neighbors":neighbors});
            }
        }
    }
    serde_json::Value::Null
}
fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (args, extra_rewards) = ballance_tas::replay::split_extra_reward_mode(&args);
    let (args, gameplay) = ballance_tas::replay::split_gameplay_runtime(args);
    let play_minion = ballance_tas::replay::play_minion_option(args.last().map(String::as_str));
    let args = if play_minion == PlayMinionMode::Original {
        args
    } else {
        &args[..args.len() - 1]
    };
    if !(4..=7).contains(&args.len()) {
        return Err(
            "usage: rust_replay ASSETS INPUT.tas LEVEL TRACE.jsonl [FRAME_LIMIT] [skip-opening] [until-finish] [--suppress-sound-instances | --rewrite-play-minion] [--ballance-runtime] [--instant-extra-rewards]"
                .into(),
        );
    }
    let level: u8 = args[2].parse()?;
    let semantics = KeyboardSemantics::LegacyHeldOnly;
    let limit = args
        .get(4)
        .map(|s| s.parse::<usize>())
        .transpose()?
        .unwrap_or(usize::MAX);
    let loading = std::time::Instant::now();
    let (mut assets, mut config) = ballance_tas::environment::load_for_headless_runtime(
        Path::new(&args[0]),
        b"..",
        level,
        gameplay,
    )?;
    let resource_load_ms = loading.elapsed().as_secs_f64() * 1000.0;
    config.extra_rewards = extra_rewards;
    let skip_opening = args.get(5).is_some();
    if let Some(option) = args.get(5) {
        if option != "skip-opening" {
            return Err("expected skip-opening".into());
        }
        ballance_tas::compat::player_hotfix::skip_opening(&mut assets)?;
    }
    let movie = Recording::decode(&std::fs::read(&args[1])?)?;
    let until_finish = match args.get(6).map(String::as_str) {
        None => false,
        Some("until-finish") => true,
        Some(_) => return Err("expected until-finish".into()),
    };
    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, level)?
        .with_play_minion_mode(play_minion)
        .with_gameplay_runtime(gameplay)?;
    let constructing = std::time::Instant::now();
    let mut simulation = Simulation::with_hooks(assets, config, hooks)?;
    let construction_ms = constructing.elapsed().as_secs_f64() * 1000.0;
    let tracing = args[3] != "-";
    let observation_mode = if tracing {
        ObservationMode::Full
    } else {
        ObservationMode::Gameplay
    };
    let physics_trace = std::env::var_os("BALLANCE_PHYSICS_TRACE").is_some();
    let player_trace = std::env::var("BALLANCE_PHYSICS_TRACE").as_deref() == Ok("player");
    let contact_trace = std::env::var("BALLANCE_PHYSICS_TRACE").as_deref() != Ok("cores");
    let entity_trace_frame = std::env::var("BALLANCE_ENTITY_TRACE_FRAME")
        .ok()
        .map(|s| s.parse::<usize>())
        .transpose()?;
    let entity_trace_name = std::env::var("BALLANCE_ENTITY_TRACE_NAME").ok();
    let writer: Box<dyn Write> = if tracing {
        Box::new(std::fs::File::create(&args[3])?)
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
        let observation = simulation.step_with_observation(&startup, observation_mode)?;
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
    let start = std::time::Instant::now();
    let mut checkpoint = false;
    let mut finished = false;
    let mut game_over = false;
    let mut events = Vec::new();
    let mut frames = 0;
    let mut first_ball = None;
    let mut first_active = None;
    let mut last = None;
    #[cfg(feature = "runtime-profile")]
    virtools_runtime::profiling::start();
    for (frame, input) in movie
        .inputs(KeyBindings::default(), semantics)
        .take(limit)
        .enumerate()
    {
        simulation
            .step_with_observation(&input, observation_mode)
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
            if entity_trace_frame == Some(frame) || entity_trace_name.is_some() {
                let shared = simulation.runtime_state().scene();
                let scene = shared.borrow();
                let entities=scene.objects().filter(|o|o.matrix.is_some() && entity_trace_name.as_ref().is_none_or(|name|name.split(',').any(|name|o.name==name.as_bytes()))).map(|o|serde_json::json!({"id":o.id,"name":String::from_utf8_lossy(&o.name),"resource":o.resource,"class":o.class,"parent":o.parent,"matrix":scene.matrix(o.id).unwrap(),"local_matrix":scene.local_matrix(o.id).unwrap()})).collect::<Vec<_>>();
                let bodies = if entity_trace_frame == Some(frame) {
                    simulation
                        .physics_world()
                        .bodies()
                        .map(|b| format!("{b:?}"))
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let tables = if entity_trace_frame == Some(frame) {
                    let parameters = simulation.runtime_state().parameters();
                    scene.tables.iter().map(|(&id, table)| serde_json::json!({"id":id,"name":String::from_utf8_lossy(&scene.object(id).unwrap().name),"table":format!("{table:?}"),"values":table.rows.iter().enumerate().map(|(row, _)| (0..table.columns.len()).map(|column| format!("{:?}", table.cell_value(row as i32, column as i32, &parameters))).collect::<Vec<_>>()).collect::<Vec<_>>()})).collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                writeln!(
                    trace,
                    "{}",
                    serde_json::json!({"movie_frame":frame,"entities":entities,"physics_bodies":bodies,"tables":tables})
                )?;
            }
            if physics_trace {
                let world = simulation.physics_world();
                let scene = simulation.runtime_state().scene();
                let scene = scene.borrow();
                let ball = observation
                    .world
                    .as_ref()
                    .and_then(|w| w.level.as_ref())
                    .and_then(|l| l.ball_entity);
                writeln!(
                    trace,
                    "{}",
                    serde_json::json!({"movie_frame":frame,"physics":{
                        "cores":world.bodies().filter(|b|!b.fixed && (!player_trace || Some(b.id)==ball)).map(|b|serde_json::json!({"id":b.id,"name":scene.object(b.id).map(|o|String::from_utf8_lossy(&o.name).into_owned()).ok(),"state":b.integration_state()})).collect::<Vec<_>>(),
                        "collisions":world.collisions().iter().filter(|c|contact_trace && (!player_trace || ball==Some(c.a) || ball==Some(c.b))).map(|c|serde_json::json!({"a":c.a,"b":c.b,"point":c.point,"normal":c.normal,"velocity":c.relative_velocity,"time":c.time_seconds})).collect::<Vec<_>>(),
                        "contacts":world.contacts().filter(|c|contact_trace && (!player_trace || ball==Some(c.key.a) || ball==Some(c.key.b))).map(|c|serde_json::json!({"a":c.key.a,"b":c.key.b,"feature":c.key.feature,"detail":format!("{c:?}"),"triangle":contact_triangle(world,c),"point":c.point,"normal":c.normal,"penetration":c.penetration,"normal_impulse":c.normal_impulse,"friction_impulse":c.friction_impulse})).collect::<Vec<_>>()
                    }})
                )?;
            }
            writeln!(
                trace,
                "{}",
                serde_json::json!({"movie_frame":frame,"physics_s":simulation.physics_world().progress().time_seconds,"observation":observation})
            )?;
        }
        last = observation.ball.clone();
        frames = frame + 1;
        if (!until_finish && checkpoint) || finished || game_over {
            break;
        }
    }
    trace.flush()?;
    let host_ms = start.elapsed().as_secs_f64() * 1000.0;
    #[cfg(feature = "runtime-profile")]
    let runtime_profile = virtools_runtime::profiling::finish();
    let success = finished || (!until_finish && checkpoint);
    let report = serde_json::json!({"success":success,"until_finish":until_finish,"checkpoint":checkpoint,"finished":finished,"game_over":game_over,
        "level":level,"tas":args[1],"keyboard":format!("{semantics:?}"),"startup_frames":startup_frames,"startup_ms":startup_ms,
        "frames":frames,"tas_frames":movie.frames().len(),"first_ball":first_ball,"first_active":first_active,"last_ball":last,
        "resource_load_ms":resource_load_ms,"host_ms":host_ms,"construction_ms":construction_ms,"loop_fps":frames as f64*1000.0/host_ms,
        "gameplay_runtime":gameplay,"gameplay_runtime_stats":simulation.gameplay_runtime_stats(),"play_minion_mode":play_minion,"rewritten_play_minion_nodes":simulation.hooks().rewritten_play_minion_nodes(),"suppress_sound_instances":play_minion == PlayMinionMode::Intercept,"suppressed_sound_calls":simulation.hooks().suppressed_sound_calls(),
        "events":events,"runtime_identity":simulation.identity(),"trace":args[3],"sr_timer_version":SrTimerVersion::BmlPlus034,"player_skip_opening":skip_opening,"scope":"recorded inputs through the selected gameplay runtime and Rust physics"});
    #[cfg(feature = "runtime-profile")]
    let report = {
        let mut report = report;
        report["runtime_profile"] = serde_json::to_value(runtime_profile)?;
        report
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(success)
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
