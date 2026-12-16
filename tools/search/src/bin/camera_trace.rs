//! Dump native camera transforms by input index.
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
    if args.len() != 5 {
        return Err("camera_trace RECORD.tas POSE.bin LIMIT LEVEL".into());
    }
    let limit = args[3].to_string_lossy().parse::<usize>()?;
    let level = args[4].to_string_lossy().parse::<u8>()?;
    let movie = Recording::decode(&std::fs::read(&args[1])?)?;
    let mode = GameplayRuntime::Rules;
    let (mut assets, mut cfg) =
        environment::load_for_headless_runtime(Path::new("assets"), b"..", level, mode)?;
    // Headless search normally advances only the control camera target.
    // The exported eye transform also needs the visual follow controller.
    cfg.visual_scripts = true;
    player_hotfix::skip_opening(&mut assets)?;
    let (mut sim, _) =
        replay::bootstrap_headless_loaded(assets, cfg, level, mode, PlayMinionMode::Original)?;
    let mut out = BufWriter::new(File::create(&args[2])?);
    let inputs = movie.inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly);
    let objects = [
        ("Cam_MF", 33),
        ("Cam_Pos", 33),
        ("Cam_Orient", 33),
        ("Cam_OrientRef", 33),
        ("Cam_Target", 33),
        ("InGameCam", 35),
    ];
    let mut ids = [None; 6];
    let inspect = std::env::var("SHOW_CAMERA_DATA")
        .ok()
        .and_then(|s| s.parse::<usize>().ok());
    let mut detail = BufWriter::new(std::io::stderr());
    for (frame, input) in inputs.take(limit).enumerate() {
        sim.step_with_observation(&input, ObservationMode::Gameplay)?;
        let scene = sim.runtime_state().scene();
        let scene = scene.borrow();
        for (idx, (name, class)) in objects.iter().enumerate() {
            if ids[idx].is_none() {
                ids[idx] = scene.find_global(name.as_bytes(), *class);
                if let Some(id) = ids[idx] {
                    if std::env::var_os("SHOW_CAMERA_LINKS").is_some() {
                        let obj = scene.object(id)?;
                        eprintln!(
                            "{idx} {name} ck={} id={id} parent={:?}",
                            obj.ck_id, obj.parent
                        );
                    }
                }
            }
            let m = ids[idx].and_then(|id| scene.matrix(id).ok());
            if let (Some(from), Some(id), Some(mat)) = (inspect, ids[idx], m)
                && frame >= from
            {
                let o = scene.object(id)?;
                let parent = o
                    .parent
                    .and_then(|i| scene.object(i).ok())
                    .map_or(0, |p| p.ck_id);
                write!(detail, "{frame},CAMERA,{idx},{},{parent}", o.ck_id)?;
                for x in [
                    mat,
                    scene.local_matrix(id)?,
                    scene.cached_matrix_inverse(id, mat)?,
                ] {
                    for row in x {
                        for value in row {
                            write!(detail, ",{value:?}")?;
                        }
                    }
                }
                writeln!(detail)?;
            }
            for row in 0..4 {
                for col in 0..4 {
                    let value = m.as_ref().map_or(f32::NAN, |m| m[row][col] as f32);
                    out.write_all(&value.to_le_bytes())?;
                }
            }
        }
    }
    out.flush()?;
    detail.flush()?;
    Ok(())
}
