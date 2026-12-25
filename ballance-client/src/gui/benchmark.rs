//! Benchmarks for CPU-side presentation and offscreen GPU rendering.
use super::*;
use crate::test_recording::TestRecording as Recording;
type Gui = super::Gui<Recording>;
type Player = crate::player::Player<Recording>;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Instant};

fn benchmark_runtime(virtools_env: &str) -> ballance_core::runtime::GameplayRuntime {
    use ballance_core::runtime::GameplayRuntime;
    if std::env::var_os(virtools_env).is_some()
        || std::env::var_os("BALLANCE_GUI_BENCH_VIRTOOLS").is_some()
    {
        GameplayRuntime::Virtools
    } else {
        GameplayRuntime::Rules
    }
}

#[test]
#[ignore = "run with --release --ignored --nocapture to profile spawn stalls"]
fn profile_startup() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let level = 1;
    let runtime = benchmark_runtime("BALLANCE_GUI_BENCH_VIRTOOLS");
    let (pack, config) =
        ballance_core::resources::load_for_runtime(&root, b"..", level, runtime).unwrap();
    let mut player = Player::new(pack, config)
        .with_gameplay_runtime(runtime)
        .with_replay_skip_opening()
        .unwrap();
    player.level = level;
    player.movie = Some(
        Recording::decode(
            &std::fs::read(root.join("../fixtures/tas/HS01_37c3b04d633b.tas")).unwrap(),
        )
        .unwrap(),
    );
    let start = Instant::now();
    player.seek(0).unwrap();
    let restart_ms = start.elapsed().as_secs_f64() * 1000.;
    let mut startup = Vec::new();
    while player.starting || player.seek_target.is_some() {
        let start = Instant::now();
        player.update(1000. / 60., &Default::default(), Duration::from_millis(7));
        startup.push(start.elapsed().as_secs_f64() * 1000.);
        assert!(player.error.is_none(), "{:?}", player.error);
    }
    let mut spawn = Vec::new();
    for _ in 0..30 {
        player.step_once().unwrap();
        let start = Instant::now();
        player.update(0., &Default::default(), Duration::from_secs(1));
        spawn.push(start.elapsed().as_secs_f64() * 1000.);
        assert!(player.error.is_none(), "{:?}", player.error);
    }
    println!(
        "SPAWN_PROFILE {}",
        serde_json::json!({
            "scope": "CPU only: restart, startup updates with a 7 ms work budget, then the first 30 replay inputs; excludes presentation and GPU",
            "restart_ms": restart_ms,
            "startup_max_ms": startup.iter().copied().fold(0., f64::max),
            "first_30_inputs_max_ms": spawn.iter().copied().fold(0., f64::max),
            "startup_updates_ms": startup,
            "first_30_inputs_ms": spawn,
        })
    );
}

#[test]
#[ignore = "run with --release --ignored --nocapture to profile presentation"]
fn profile_presentation() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let movie = std::env::var_os("BALLANCE_GUI_BENCH_TAS")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("../fixtures/tas/HS01_37c3b04d633b.tas"));
    let level: u8 = std::env::var("BALLANCE_GUI_BENCH_LEVEL")
        .ok()
        .map(|s| s.parse().unwrap())
        .unwrap_or(1);
    let runtime = benchmark_runtime("BALLANCE_GUI_BENCH_VIRTOOLS");
    let (pack, config) =
        ballance_core::resources::load_for_runtime(&root, b"..", level, runtime).unwrap();
    let mut p = Player::new(pack, config)
        .with_gameplay_runtime(runtime)
        .with_replay_skip_opening()
        .unwrap();
    let game = std::env::var_os("BALLANCE_GUI_BENCH_GAME").is_some();
    let hz: f64 = std::env::var("BALLANCE_GUI_BENCH_HZ")
        .ok()
        .map(|s| s.parse().unwrap())
        .unwrap_or(60.);
    let frames: usize = std::env::var("BALLANCE_GUI_BENCH_FRAMES")
        .ok()
        .map(|s| s.parse().unwrap())
        .unwrap_or(330);
    assert!(hz.is_finite() && hz > 0. && frames > 30);
    let mut manual = ballance_core::input::InputState::default();
    if std::env::var_os("BALLANCE_GUI_BENCH_MOVE").is_some() {
        manual.keyboard.set(0xc8, true, false);
    }
    p.level = level;
    let start_frame = std::env::var("BALLANCE_GUI_BENCH_START")
        .ok()
        .map(|s| s.parse().unwrap())
        .unwrap_or(if game { 0 } else { 900 });
    if game {
        p.fixture.mode = Mode::Game;
        p.restart(false).unwrap();
    } else {
        p.movie = Some(Recording::decode(&std::fs::read(&movie).unwrap()).unwrap());
        p.seek(start_frame).unwrap();
    }
    while p.starting || p.seek_target.is_some() {
        p.update(1000. / 60., &Default::default(), Duration::from_secs(1));
        assert!(p.error.is_none(), "{:?}", p.error);
    }
    p.playing = true;
    let mut g = Gui::empty(Options {
        assets: root.clone(),
        ..default()
    });
    g.player = Some(p);
    g.view = SceneView::new(&root).unwrap();
    g.viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900., 640.));
    let mut app = App::new();
    app.insert_non_send(g)
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<fixed::FixedMaterial>>()
        .init_resource::<Assets<bevy::render::storage::ShaderBuffer>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<AudioSource>>()
        .init_resource::<bevy_egui::EguiUserTextures>()
        .init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<AccumulatedMouseMotion>()
        .init_resource::<AccumulatedMouseScroll>();
    let audio_device = std::env::var_os("BALLANCE_GUI_BENCH_AUDIO").is_some();
    if audio_device {
        app.add_plugins((
            MinimalPlugins,
            bevy::asset::AssetPlugin::default(),
            bevy::audio::AudioPlugin {
                global_volume: bevy::audio::GlobalVolume::new(bevy::audio::Volume::Linear(0.)),
                ..default()
            },
        ));
        app.finish();
        app.cleanup();
    }
    app.world_mut().spawn((
        Window {
            resolution: (1440, 900).into(),
            ..default()
        },
        PrimaryWindow,
    ));
    app.world_mut()
        .spawn((ViewCamera, Transform::IDENTITY, Projection::default()));
    let context = app.world_mut().spawn(bevy_egui::PrimaryEguiContext).id();
    let ctx = app
        .world_mut()
        .get_mut::<bevy_egui::EguiContext>(context)
        .unwrap()
        .get_mut()
        .clone();
    let stages = [
        (
            "scene",
            app.world_mut().register_system(render_scene::<Recording>),
        ),
        (
            "camera",
            app.world_mut().register_system(camera::<Recording>),
        ),
        (
            "sprites",
            app.world_mut()
                .register_system(sprites::render::<Recording>),
        ),
        (
            "sky",
            app.world_mut()
                .register_system(background::sync::<Recording>),
        ),
        (
            "lighting",
            app.world_mut().register_system(lighting::sync::<Recording>),
        ),
        (
            "particles",
            app.world_mut()
                .register_system(particles::render::<Recording>),
        ),
        (
            "audio",
            app.world_mut().register_system(audio::sync::<Recording>),
        ),
    ];
    let ui: bevy::ecs::system::SystemId<(), bevy::prelude::Result> =
        app.world_mut().register_system(ui::draw::<Recording>);
    let mut timings: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    let mut meshes = app
        .world_mut()
        .query_filtered::<Entity, With<scene::GameMesh>>();
    let mut changed = app
        .world_mut()
        .query_filtered::<Entity, (With<scene::GameMesh>, Changed<Transform>)>();
    let mut transform_updates = 0;
    let mut mesh_count = 0;
    let mut rows = Vec::new();
    let mut observations = Sha256::new();
    // Optional native stack sampling around a reproducible slow input range.
    // Keep process launch and waiting outside the measured host tick.
    #[cfg(target_os = "macos")]
    let sample_path = std::env::var_os("BALLANCE_GUI_BENCH_SAMPLE");
    #[cfg(target_os = "macos")]
    let sample_frame: usize = std::env::var("BALLANCE_GUI_BENCH_SAMPLE_FRAME")
        .ok()
        .map(|s| s.parse().unwrap())
        .unwrap_or(7000);
    #[cfg(target_os = "macos")]
    let mut sampler = None;
    for frame in 0..frames {
        #[cfg(target_os = "macos")]
        if frame == sample_frame {
            if let Some(path) = &sample_path {
                sampler = Some(
                    std::process::Command::new("/usr/bin/sample")
                        .args([std::process::id().to_string(), "3".into(), "1".into()])
                        .arg("-file")
                        .arg(path)
                        .stdout(std::process::Stdio::null())
                        .spawn()
                        .unwrap(),
                );
            }
        }
        app.world_mut().clear_trackers();
        let total = Instant::now();
        let start = Instant::now();
        let mut g = app.world_mut().non_send_mut::<Gui>();
        let p = g.player.as_mut().unwrap();
        let previous_cursor = p.cursor;
        p.update(1000. / hz, &manual, Duration::from_millis(7));
        assert!(p.error.is_none(), "{:?}", p.error);
        let cursor = p.cursor;
        drop(g);
        let simulation_ms = start.elapsed().as_secs_f64() * 1000.;
        if frame >= 30 {
            timings.entry("simulation").or_default().push(simulation_ms);
        }
        for (name, system) in stages {
            let start = Instant::now();
            app.world_mut().run_system(system).unwrap();
            if frame >= 30 {
                timings
                    .entry(name)
                    .or_default()
                    .push(start.elapsed().as_secs_f64() * 1000.);
            }
        }
        if audio_device {
            let start = Instant::now();
            app.update();
            timings
                .entry("audio_device_and_housekeeping")
                .or_default()
                .push(start.elapsed().as_secs_f64() * 1000.);
        }
        let start = Instant::now();
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440., 900.),
                )),
                time: Some(frame as f64 / hz),
                ..default()
            },
            |_| app.world_mut().run_system(ui).unwrap().unwrap(),
        );
        if frame >= 30 {
            let ui_ms = start.elapsed().as_secs_f64() * 1000.;
            let total_ms = total.elapsed().as_secs_f64() * 1000.;
            rows.push(serde_json::json!({
                "frame": frame, "cursor": cursor, "inputs": cursor - previous_cursor,
                "simulation_ms": simulation_ms, "total_ms": total_ms,
                "simulation": app.world().non_send::<Gui>().player.as_ref().unwrap().timings,
            }));
            timings.entry("ui").or_default().push(ui_ms);
            timings.entry("total").or_default().push(total_ms);
            timings
                .entry("presentation")
                .or_default()
                .push(total_ms - simulation_ms);
            transform_updates += changed.iter(app.world()).count();
            mesh_count = meshes.iter(app.world()).count();
        }
        let p = app.world().non_send::<Gui>().player.as_ref().unwrap();
        observations.update(serde_json::to_vec(&p.observation()).unwrap());
    }
    #[cfg(target_os = "macos")]
    if let Some(mut sampler) = sampler {
        assert!(sampler.wait().unwrap().success());
    }
    let report: BTreeMap<_, _> = timings
        .into_iter()
        .map(|(name, mut ms)| {
            ms.sort_by(f64::total_cmp);
            (
                name,
                serde_json::json!({"mean_ms": ms.iter().sum::<f64>() / ms.len() as f64,
            "p50_ms": ms[ms.len()/2], "p95_ms": ms[ms.len()*95/100], "max_ms": ms[ms.len()-1]}),
            )
        })
        .collect();
    let report = serde_json::json!({
        "mode": if game { "game" } else { "replay" }, "hz": hz,
        "observation_sha256": format!("{:x}", observations.finalize()),
        "movie": (!game).then_some(&movie), "audio_device": audio_device, "start_frame": start_frame, "cursor": app.world().non_send::<Gui>().player.as_ref().unwrap().cursor,
        "mesh_entities": mesh_count, "mesh_transform_updates_per_frame": transform_updates as f64 / (frames - 30) as f64,
        "scope": "CPU simulation, scene upload preparation and viewport UI; excludes GPU and vsync", "stages": report,
    });
    println!("PRESENTATION_PROFILE {report}");
    if let Some(path) = std::env::var_os("BALLANCE_GUI_BENCH_OUT") {
        std::fs::write(
            path,
            serde_json::to_vec_pretty(&serde_json::json!({"summary": report, "frames": rows}))
                .unwrap(),
        )
        .unwrap();
    }
}

/// Include cold draws and every input around birth/death, instead of warming
/// up at input 900. Resource counters expose repeated presentation allocation.
#[test]
#[ignore = "run with --release --ignored --nocapture to profile lifecycle stalls"]
fn profile_lifecycle() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let level: u8 = std::env::var("BALLANCE_LIFECYCLE_LEVEL")
        .ok()
        .map(|s| s.parse().unwrap())
        .unwrap_or(1);
    let runtime = benchmark_runtime("BALLANCE_LIFECYCLE_VIRTOOLS");
    let (pack, config) =
        ballance_core::resources::load_for_runtime(&root, b"..", level, runtime).unwrap();
    let mut player = Player::new(pack, config)
        .with_gameplay_runtime(runtime)
        .with_replay_skip_opening()
        .unwrap();
    player.level = level;
    let movie = std::env::var_os("BALLANCE_LIFECYCLE_TAS")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("../fixtures/tas/HS01_37c3b04d633b.tas"));
    player.movie = Some(Recording::decode(&std::fs::read(&movie).unwrap()).unwrap());
    player.seek(0).unwrap();
    let count = std::env::var("BALLANCE_LIFECYCLE_INPUTS")
        .ok()
        .map(|s| s.parse().unwrap())
        .unwrap_or(8_000);
    let mut g = Gui::empty(Options::default());
    g.viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900., 640.));
    g.player = Some(player);
    g.view = SceneView::new(&root).unwrap();
    let mut app = App::new();
    app.insert_non_send(g)
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<fixed::FixedMaterial>>()
        .init_resource::<Assets<bevy::render::storage::ShaderBuffer>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<AudioSource>>()
        .init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<AccumulatedMouseMotion>()
        .init_resource::<AccumulatedMouseScroll>();
    app.world_mut().spawn((PrimaryWindow, Window::default()));
    app.world_mut()
        .spawn((ViewCamera, Transform::IDENTITY, Projection::default()));
    let stages = [
        (
            "scene",
            app.world_mut().register_system(render_scene::<Recording>),
        ),
        (
            "camera",
            app.world_mut().register_system(camera::<Recording>),
        ),
        (
            "sprites",
            app.world_mut()
                .register_system(sprites::render::<Recording>),
        ),
        (
            "sky",
            app.world_mut()
                .register_system(background::sync::<Recording>),
        ),
        (
            "lighting",
            app.world_mut().register_system(lighting::sync::<Recording>),
        ),
        (
            "particles",
            app.world_mut()
                .register_system(particles::render::<Recording>),
        ),
        (
            "audio",
            app.world_mut().register_system(audio::sync::<Recording>),
        ),
    ];
    let mut old_lighting = None;
    let mut rows = Vec::new();
    let mut hash = sha2::Sha256::default();
    use sha2::Digest;
    let mut buffer = Vec::new();
    for display in 0..count + 1000 {
        let mut row = serde_json::Map::new();
        let start = Instant::now();
        {
            let mut g = app.world_mut().non_send_mut::<Gui>();
            let p = g.player.as_mut().unwrap();
            if !p.starting && p.seek_target.is_none() {
                p.step_once().unwrap();
            }
            p.update(1000. / 60., &Default::default(), Duration::from_millis(7));
            row.insert(
                "simulation_ms".into(),
                (start.elapsed().as_secs_f64() * 1000.).into(),
            );
            assert!(p.error.is_none(), "{:?}", p.error);
            row.insert("cursor".into(), p.cursor.into());
            row.insert("startup".into(), p.starting.into());
            if let Some(o) = p.observation() {
                // Startup is chunked by a wall-time budget, so only movie
                // inputs provide a reproducible observation sequence.
                if p.cursor > 0 {
                    buffer.clear();
                    serde_json::to_writer(&mut buffer, o).unwrap();
                    hash.update(&buffer);
                }
                row.insert("ball".into(), o.ball.is_some().into());
                row.insert("events".into(), serde_json::to_value(&o.events).unwrap());
                row.insert(
                    "level".into(),
                    serde_json::to_value(o.world.as_ref().and_then(|w| w.level.as_ref())).unwrap(),
                );
            }
        }
        for (name, system) in stages {
            let start = Instant::now();
            app.world_mut().run_system(system).unwrap();
            row.insert(
                format!("{name}_ms"),
                (start.elapsed().as_secs_f64() * 1000.).into(),
            );
        }
        if let Some(buffer) = app
            .world()
            .resource::<Assets<bevy::render::storage::ShaderBuffer>>()
            .get(fixed::LIGHTING_BUFFER.id())
        {
            row.insert(
                "lighting_changed".into(),
                (old_lighting.as_ref() != buffer.data.as_ref()).into(),
            );
            old_lighting = buffer.data.clone();
        }
        row.insert(
            "meshes".into(),
            app.world().resource::<Assets<Mesh>>().len().into(),
        );
        row.insert(
            "materials".into(),
            app.world()
                .resource::<Assets<fixed::FixedMaterial>>()
                .len()
                .into(),
        );
        row.insert(
            "images".into(),
            app.world().resource::<Assets<Image>>().len().into(),
        );
        row.insert("display".into(), display.into());
        rows.push(row);
        let p = app.world().non_send::<Gui>().player.as_ref().unwrap();
        if p.cursor >= count || p.ended() {
            break;
        }
    }
    let out = std::env::var_os("BALLANCE_LIFECYCLE_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("../local/reports/lifecycle-profile.json"));
    let out = if out.is_absolute() {
        out
    } else {
        root.join("..").join(out)
    };
    let result = serde_json::json!({"movie":movie,"scope":"CPU simulation and presentation preparation, one replay input per sample after startup; excludes GPU and vsync","observation_sha256":format!("{:x}",hash.finalize()),"rows":rows});
    std::fs::write(&out, serde_json::to_vec(&result).unwrap()).unwrap();
    println!("LIFECYCLE_PROFILE {}", out.display());
}

/// Exercise the real graphics pipeline without creating or occupying a window.
#[test]
#[ignore = "requires a GPU; run with --release --ignored --nocapture"]
fn profile_gpu_lifecycle() {
    run_gpu_lifecycle(false);
}

#[test]
#[ignore = "requires a GPU; exercises live ray-tracing and material switches"]
fn gpu_raytracing_toggle() {
    run_gpu_lifecycle(true);
}

mod indirect;

fn offscreen_app() -> App {
    use bevy::window::ExitCondition;
    static LOGGING: std::sync::Once = std::sync::Once::new();
    let renderer = if cfg!(target_os = "macos") {
        Renderer::Metal
    } else {
        Renderer::Vulkan
    };
    let mut app = App::new();
    LOGGING.call_once(|| {
        app.add_plugins(bevy::log::LogPlugin::default());
    });
    app.add_plugins(
        DefaultPlugins
            .set(WindowPlugin {
                primary_window: None,
                exit_condition: ExitCondition::DontExit,
                ..default()
            })
            .set(RenderPlugin {
                render_creation: WgpuSettings {
                    backends: Some(match renderer {
                        Renderer::Metal => Backends::METAL,
                        Renderer::Vulkan => Backends::VULKAN,
                    }),
                    ..default()
                }
                .into(),
                ..default()
            })
            .disable::<bevy::log::LogPlugin>()
            .disable::<bevy::winit::WinitPlugin>()
            .disable::<bevy::render::pipelined_rendering::PipelinedRenderingPlugin>()
            .disable::<bevy::audio::AudioPlugin>(),
    );
    crate::render::rt::install(&mut app);
    fixed::install(&mut app);
    app
}

fn wait_for_gpu(app: &App) {
    app.world()
        .resource::<RenderDevice>()
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
}
fn screenshot(app: &mut App, image: &Handle<Image>) -> Vec<u8> {
    let (send, receive) = mpsc::sync_channel(1);
    app.world_mut()
        .spawn(Screenshot::image(image.clone()))
        .observe(
            move |screenshot: On<bevy::render::view::screenshot::ScreenshotCaptured>| {
                send.send(screenshot.image.data.clone().unwrap()).unwrap();
            },
        );
    for _ in 0..16 {
        app.update();
        wait_for_gpu(app);
        if let Ok(pixels) = receive.try_recv() {
            return pixels;
        }
    }
    panic!("offscreen screenshot did not complete");
}

fn run_gpu_lifecycle(check_switches: bool) {
    let scale = std::env::var("BALLANCE_GPU_BENCH_SCALE")
        .map(|value| value.parse::<u32>().unwrap())
        .unwrap_or(1);
    assert!((1..=3).contains(&scale));
    let [width, height] = [1280 * scale, 960 * scale];
    let diagnostics = std::env::var_os("BALLANCE_GPU_BENCH_DIAGNOSTICS").is_some();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let custom_movie = std::env::var_os("BALLANCE_GPU_BENCH_TAS");
    let level = std::env::var("BALLANCE_GPU_BENCH_LEVEL")
        .map(|level| level.parse().unwrap())
        .unwrap_or(1);
    let default_hs01 = custom_movie.is_none() && level == 1;
    let movie = custom_movie
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("../fixtures/tas/HS01_37c3b04d633b.tas"));
    let runtime = benchmark_runtime("BALLANCE_GPU_BENCH_VIRTOOLS");
    let (pack, config) =
        ballance_core::resources::load_for_runtime(&root, b"..", level, runtime).unwrap();
    let mut player = Player::new(pack, config)
        .with_gameplay_runtime(runtime)
        .with_replay_skip_opening()
        .unwrap();
    player.level = level;
    player.movie = Some(Recording::decode(&std::fs::read(&movie).unwrap()).unwrap());
    player.seek(0).unwrap();
    while player.starting || player.seek_target.is_some() {
        player.update(1000. / 60., &Default::default(), Duration::from_secs(1));
        assert!(player.error.is_none(), "{:?}", player.error);
    }
    let mut gui = Gui::empty(Options::default());
    gui.player = Some(player);
    gui.view = SceneView::new(&root).unwrap();
    // Optional parity with the desktop background loader. Keep the default
    // cold path available for comparing earlier benchmark recordings.
    if std::env::var_os("BALLANCE_GPU_BENCH_PREDECODE").is_some() {
        gui.view
            .predecode_pack_textures(&gui.player.as_ref().unwrap().pack, &default());
    }
    gui.viewport =
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, height as f32));
    let mut app = offscreen_app();
    app.insert_non_send(gui);
    if check_switches {
        let mut gui = app.world_mut().non_send_mut::<Gui>();
        gui.per_pixel_raytrace = false;
        gui.material_detail = false;
    }
    let raytracing = app.world().non_send::<Gui>().per_pixel_raytrace;
    if let Some(path) = std::env::var_os("BALLANCE_GPU_BENCH_TRACE") {
        trace::install::<Recording>(&mut app, &PathBuf::from(path)).unwrap();
    }
    app.add_plugins(GamePass);
    app.add_systems(
        Update,
        (
            render_scene::<Recording>,
            camera::<Recording>,
            sprites::render::<Recording>,
            background::sync::<Recording>,
            lighting::sync::<Recording>,
            particles::render::<Recording>,
        )
            .chain(),
    );
    app.finish();
    app.cleanup();
    let image = app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .add(Image::new_target_texture(
            width,
            height,
            bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
            None,
        ));
    let msaa = app.world().non_send::<Gui>().msaa;
    app.world_mut().non_send_mut::<Gui>().target = Some(image.clone());
    app.world_mut().spawn((Window::default(), PrimaryWindow));
    app.world_mut().spawn((
        Camera3d::default(),
        Camera {
            order: -1,
            clear_color: ClearColorConfig::Custom(Color::BLACK),
            output_mode: CameraOutputMode::default(),
            ..default()
        },
        msaa,
        RenderTarget::Image(image.clone().into()),
        ViewCamera,
        bevy::core_pipeline::tonemapping::Tonemapping::None,
        Transform::from_xyz(60., 80., 110.).looking_at(Vec3::ZERO, Vec3::Y),
    ));
    let mut rows = Vec::new();
    for display in 0..360 {
        let start = Instant::now();
        let cursor = {
            let mut gui = app.world_mut().non_send_mut::<Gui>();
            let p = gui.player.as_mut().unwrap();
            if display >= 30 {
                p.playing = true;
                p.update(1000. / 60., &Default::default(), Duration::from_secs(1));
            }
            assert!(p.error.is_none(), "{:?}", p.error);
            p.cursor
        };
        let simulation_ms = start.elapsed().as_secs_f64() * 1000.;
        let start = Instant::now();
        app.update();
        let cpu_render_ms = start.elapsed().as_secs_f64() * 1000.;
        wait_for_gpu(&app);
        let gpu_completed_ms = start.elapsed().as_secs_f64() * 1000.;
        rows.push(serde_json::json!({
            "display": display,
            "cursor": cursor,
            "simulation_ms": simulation_ms,
            "cpu_render_ms": cpu_render_ms,
            "gpu_completed_ms": gpu_completed_ms,
        }));
    }
    let seek_frame = |app: &mut App, cursor| {
        let mut gui = app.world_mut().non_send_mut::<Gui>();
        let player = gui.player.as_mut().unwrap();
        if player.cursor != cursor {
            player.seek(cursor).unwrap();
            while player.starting || player.seek_target.is_some() {
                player.update(1000. / 60., &Default::default(), Duration::from_secs(1));
                assert!(player.error.is_none(), "{:?}", player.error);
            }
            gui.revision += 1;
        }
        assert_eq!(gui.player.as_ref().unwrap().cursor, cursor);
    };
    seek_frame(&mut app, 1320);
    for _ in 0..8 {
        app.update();
        wait_for_gpu(&app);
    }
    // Hold the same replay input fixed and draw every frame. Allow several
    // GPU submissions in flight so this measures throughput, not fence latency.
    let hardware_rt = crate::render::fixed_pass::hardware_rt_in_use(&app);
    assert_eq!(hardware_rt, raytracing && crate::render::rt::is_active());
    let resident = crate::render::fixed_pass::resident_resources(&app);
    const BATCH_SIZE: usize = 8;
    const BATCHES: usize = 30;
    let start = Instant::now();
    for _ in 0..BATCHES {
        for _ in 0..BATCH_SIZE {
            app.update();
        }
        wait_for_gpu(&app);
    }
    let draws = BATCH_SIZE * BATCHES;
    let seconds = start.elapsed().as_secs_f64();
    assert_eq!(
        resident,
        crate::render::fixed_pass::resident_resources(&app),
        "a frozen frame reuploaded transforms or replaced material bindings"
    );
    let throughput = serde_json::json!({
        "frames": draws,
        "max_queued_frames": BATCH_SIZE,
        "frames_per_second": draws as f64 / seconds,
        "mean_ms": seconds * 1000. / draws as f64,
    });
    let pass_gpu_ms = if diagnostics {
        measure_gpu_passes(&mut app)
    } else {
        Vec::new()
    };
    let capture = |app: &mut App| screenshot(app, &image);
    // Check the actual color output. A misbuilt instance buffer still
    // submits meshes and draws particles, even when most geometry disappears.
    let pixels = capture(&mut app);
    assert_eq!(pixels.len(), (width * height * 4) as usize);
    if check_switches {
        // Keep the replay cursor fixed while switching with the same material
        // handles. Re-enabling RT must bind the newly built acceleration structure.
        let supported = crate::render::rt::is_active();
        let mut rt_pixels = None;
        for (rt, detail) in [
            (false, true),
            (false, false),
            (true, false),
            (true, true),
            (true, false),
            (false, false),
            (true, false),
            (false, false),
        ] {
            {
                let mut gui = app.world_mut().non_send_mut::<Gui>();
                gui.per_pixel_raytrace = rt;
                gui.material_detail = detail;
            }
            for _ in 0..8 {
                app.update();
                wait_for_gpu(&app);
            }
            assert_eq!(
                crate::render::fixed_pass::hardware_rt_in_use(&app),
                rt && supported
            );
            let actual_msaa = app
                .world_mut()
                .query_filtered::<&Msaa, With<ViewCamera>>()
                .single(app.world())
                .unwrap();
            assert_eq!(*actual_msaa, msaa);
            let current = capture(&mut app);
            if detail {
                let original = if rt {
                    rt_pixels.as_ref().unwrap()
                } else {
                    &pixels
                };
                assert!(
                    current != *original,
                    "material detail had no effect (rt={rt})"
                );
            } else if rt {
                assert!(current != pixels, "per-pixel lighting had no effect");
                if let Some(first) = &rt_pixels {
                    assert!(&current == first, "switching back changed the RT frame");
                } else {
                    rt_pixels = Some(current);
                }
            } else {
                assert!(
                    current == pixels,
                    "switching RT off changed the original frame"
                );
            }
        }
        return;
    }
    if default_hs01 {
        let rgb = |x: usize, y: usize| {
            let offset = ((y * width as usize + x) * scale as usize) * 4;
            <[u8; 3]>::try_from(&pixels[offset..offset + 3]).unwrap()
        };
        let [red, green, blue] = rgb(100, 900);
        assert!(
            red > 200 && red.saturating_sub(green) > 40 && green.saturating_sub(blue) > 25,
            "missing HS01 sky at input 1320: {red}, {green}, {blue}"
        );
        let [red, green, blue] = rgb(640, 375);
        assert!(
            red > 120
                && (5..=30).contains(&red.saturating_sub(green))
                && (6..=40).contains(&green.saturating_sub(blue)),
            "missing HS01 track at input 1320: {red}, {green}, {blue}"
        );
    }
    if let Some(path) = std::env::var_os("BALLANCE_GPU_BENCH_CAPTURES") {
        let path = PathBuf::from(path);
        std::fs::create_dir_all(&path).unwrap();
        for cursor in [1320, 160, 480, 900, 2200] {
            seek_frame(&mut app, cursor);
            for _ in 0..8 {
                app.update();
                wait_for_gpu(&app);
            }
            let pixels = capture(&mut app);
            std::fs::write(path.join(format!("{cursor}.rgba")), pixels).unwrap();
            let g = app.world().non_send::<Gui>();
            let p = g.player.as_ref().unwrap();
            std::fs::write(
                path.join(format!("{cursor}.json")),
                serde_json::to_vec(p.observation().unwrap()).unwrap(),
            )
            .unwrap();
        }
    }
    let out = std::env::var_os("BALLANCE_GPU_BENCH_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("../local/reports/gpu-lifecycle.json"));
    let report = serde_json::json!({
        "scope": "offscreen game view; render preparation and submitted GPU work; excludes window, UI, audio and vsync",
        "size": [width, height],
        "movie": movie,
        "level": level,
        "runtime": format!("{runtime:?}"),
        "fused_3d_passes": true,
        "msaa": msaa.samples(),
        "material_detail": app.world().non_send::<Gui>().material_detail,
        "rt":raytracing, "hardware_rt":hardware_rt,
        "pass_gpu_ms": { "columns": ["sky", "world"], "samples": pass_gpu_ms },
        "rows": rows,
        "throughput": throughput,
    });
    std::fs::write(&out, serde_json::to_vec(&report).unwrap()).unwrap();
    println!("GPU_LIFECYCLE {}", out.display());
}

fn measure_gpu_passes(app: &mut App) -> Vec<[Option<f64>; 2]> {
    use crate::render::game_pass::PassTimestamps;
    use bevy::render::{RenderApp, renderer::RenderQueue};
    let device = app.world().resource::<RenderDevice>().clone();
    let device = device.wgpu_device();
    if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        return Vec::new();
    }
    let queue = app.world().resource::<RenderQueue>().clone();
    // Each draw writes a distinct pair. Resolve the whole batch only after
    // Metal has completed the render passes, just like live profile readback.
    const SAMPLES: u32 = 32;
    const COUNT: u32 = SAMPLES * 2;
    const BYTES: u64 = COUNT as u64 * size_of::<u64>() as u64;
    let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("Ballance fused world+sky timings"),
        ty: wgpu::QueryType::Timestamp,
        count: COUNT,
    });
    let buffer = |usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: BYTES,
            usage,
            mapped_at_creation: false,
        })
    };
    let resolve = buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC);
    let readback = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
    for i in 0..SAMPLES {
        app.sub_app_mut(RenderApp).insert_resource(PassTimestamps {
            queries: queries.clone(),
            first: i * 2,
        });
        app.update();
    }
    app.sub_app_mut(RenderApp)
        .world_mut()
        .remove_resource::<PassTimestamps>();
    // Only the isolated benchmark drains the device. Playback uses callbacks.
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.resolve_query_set(&queries, 0..COUNT, &resolve, 0);
    encoder.copy_buffer_to_buffer(&resolve, 0, &readback, 0, BYTES);
    let (send, receive) = mpsc::channel();
    encoder.map_buffer_on_submit(&readback, wgpu::MapMode::Read, .., move |result| {
        send.send(result).unwrap();
    });
    queue.submit([encoder.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    receive.recv().unwrap().unwrap();
    let ns_per_tick = f64::from(queue.get_timestamp_period());
    let bytes = readback.slice(..).get_mapped_range();
    let samples = bytes
        .chunks_exact(size_of::<[u64; 2]>())
        .map(|pair| {
            let duration = PassTimestamps::elapsed(bytemuck::pod_read_unaligned(pair), ns_per_tick);
            [None, duration.map(|d| d.as_secs_f64() * 1000.)]
        })
        .collect();
    drop(bytes);
    readback.unmap();
    samples
}
