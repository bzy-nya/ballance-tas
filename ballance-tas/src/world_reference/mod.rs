//! Whole-physics-world differential diagnostics against original retail captures.
//! The native ABI belongs to this caller-side tool, never to the simulator.
mod archive;
pub mod compare;
pub mod stream;
use crate::{
    compat::{BmlCompatibility, player_hotfix, sr_timer::SrTimerVersion},
    tas::{KeyBindings, KeyboardSemantics, Recording},
};
pub use archive::Error;
use ballance_core::{Simulation, runtime::GameplayRuntime};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

pub const RETAIL_SHA256: &str = "e72e4afcfa5c33a7d3d27776137f8c997b3c52d89d8a8a4745f1ca21e45893ec";

/// Resolve a `.reference.tar.gz` pack path using `BALLANCE_REFERENCE_DIR` when
/// set, falling back to `default_dir`.
pub fn reference_pack_path(default_dir: &Path, pack: &str) -> PathBuf {
    match std::env::var_os("BALLANCE_REFERENCE_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir).join(pack),
        _ => default_dir.join(pack),
    }
}

/// Read and parse a JSON member (for example `manifest.json`, `trajectory.json`,
/// or `cores.json`) directly from a `.reference.tar.gz` archive.
pub fn read_json_member(path: &Path, name: &str) -> Result<Value, Error> {
    Ok(serde_json::from_reader(archive::Member::open(path, name)?)?)
}

fn metadata(path: &Path, name: &str) -> Result<Value, Error> {
    read_json_member(path, name)
}
pub fn compare_pack(
    assets: &Path,
    path: &Path,
    limit: usize,
    matrices: bool,
    keep_going: bool,
) -> Result<Value, Error> {
    compare_pack_with_addresses(
        assets,
        path,
        limit,
        matrices,
        keep_going,
        false,
        GameplayRuntime::default(),
    )
}
fn compare_pack_with_addresses(
    assets: &Path,
    path: &Path,
    limit: usize,
    matrices: bool,
    keep_going: bool,
    native_addresses: bool,
    gameplay: GameplayRuntime,
) -> Result<Value, Error> {
    let manifest = metadata(path, "manifest.json")?;
    if manifest["schema"] != "ballance-original-reference-pack-v1"
        || manifest["complete_world"] != true
    {
        return Err("expected a complete original-process reference pack".into());
    }
    let offset = manifest["alignment"]["input_index_offset"]
        .as_i64()
        .ok_or("missing native frame alignment")?;
    let layout = metadata(path, "layout.json")?;
    if layout["schema"] != "original-native-layout-v2"
        || layout["world_magic"] != "BTASWRL2"
        || layout["pointer_bytes"] != 4
        || layout["byte_order"] != "little"
    {
        return Err("unsupported native world layout".into());
    }
    let binaries = manifest["provenance"]["files_before"]
        .as_object()
        .ok_or("missing native binary provenance")?;
    let dll = binaries
        .iter()
        .find(|(p, _)| {
            p.replace('\\', "/")
                .to_ascii_lowercase()
                .ends_with("/physics_rt.dll")
        })
        .ok_or("missing Physics_RT binary identity")?;
    if dll.1["sha256"] != RETAIL_SHA256 {
        return Err("Physics_RT identity does not match the decoded retail ABI".into());
    }
    let level = manifest["level"]
        .as_u64()
        .ok_or("missing reference level")? as u8;
    let (mut resources, mut config) =
        crate::environment::load_for_headless_runtime(assets, b"..", level, gameplay)?;
    for resource in resources.entries() {
        if manifest["resources"][&resource.path] != resource.sha256 {
            return Err(format!("reference resource mismatch: {}", resource.path).into());
        }
    }
    if gameplay == GameplayRuntime::Virtools {
        crate::environment::apply_reference_environment(
            &mut resources,
            &mut config,
            manifest["environment"].as_str(),
        )?;
    }
    let expected_hash = manifest["recording"]["sha256"]
        .as_str()
        .ok_or("missing reference input hash")?;
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/tas");
    let movie = std::fs::read_dir(corpus)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "tas"))
        .find_map(|p| {
            let b = std::fs::read(p).ok()?;
            (format!("{:x}", Sha256::digest(&b)) == expected_hash).then_some(b)
        })
        .ok_or("reference recording is absent from TAS corpus")?;
    let movie = Recording::decode(&movie)?;
    player_hotfix::skip_opening(&mut resources)?;
    let mut sim = Simulation::with_hooks(
        resources,
        config,
        BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, level)?
            .with_gameplay_runtime(gameplay)?,
    )?;
    let startup = crate::compat::advance_to_tas_start(
        &mut sim,
        crate::replay::startup_inputs().take(100_000),
        |_| {},
    )?;
    let mut world = stream::WorldReader::new(
        archive::Member::open(path, "raw/original-world.bin")?,
        offset,
        matrices,
    )?;
    world.capture_sphere_addresses = native_addresses;
    let mut compared = 0;
    let mut compared_bodies = 0;
    let mut peak_bodies = 0;
    let mut first = None;
    let mut run_error = None;
    let mut events = Vec::new();
    let mut reference_ended = false;
    let mut field_first = std::collections::BTreeMap::new();
    let mut processed = 0;
    let begin = Instant::now();
    for (index, input) in movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .take(limit)
        .enumerate()
    {
        let Some(mut reference) = world.next_frame()? else {
            reference_ended = true;
            break;
        };
        if reference.input_index != index {
            return Err(format!("reference alignment gap at input {index}").into());
        }
        if native_addresses {
            sim.set_sphere_entity_addresses(std::mem::take(&mut reference.sphere_addresses));
        }
        match sim.step(&input) {
            Ok(o) => {
                for e in &o.events {
                    events.push(json!({"input_index":index,"name":e.name}));
                }
            }
            Err(e) => {
                run_error = Some(json!({"input_index":index,"error":e.to_string()}));
                break;
            }
        }
        let actual = compare::actual(&sim, matrices)?;
        processed += 1;
        compared_bodies += reference.bodies.len();
        peak_bodies = peak_bodies.max(reference.bodies.len());
        if let Some(mut difference) = compare::compare(&reference, &actual)? {
            difference["actual_physics_s"] = json!(sim.physics_world().progress().time_seconds);
            difference["actual_psi_steps"] = json!(sim.physics_world().progress().psi_steps);
            difference["input_delta_ms"] = json!(input.delta.millis());
            for body in difference["bodies"].as_array().unwrap() {
                for (field, values) in body["fields"].as_object().unwrap() {
                    let key = format!("{}:{field}", body["identity_hex"].as_str().unwrap());
                    field_first.entry(key).or_insert_with(||json!({"name":body["name"],"identity_hex":body["identity_hex"],"field":field,"input_index":index,"difference":values}));
                }
            }
            for category in ["missing_bodies", "unexpected_bodies"] {
                for body in difference[category].as_array().unwrap() {
                    let key = format!("{}:{category}", body["identity_hex"].as_str().unwrap());
                    field_first.entry(key).or_insert_with(||json!({"name":body["name"],"identity_hex":body["identity_hex"],"field":category,"input_index":index}));
                }
            }
            if first.is_none() {
                first = Some(difference);
            }
            if !keep_going {
                break;
            }
        } else {
            compared += 1;
        }
    }
    let status = if run_error.is_some() {
        "runtime_error"
    } else if first.is_some() {
        "diverged"
    } else if processed == limit {
        "matched_prefix_to_limit"
    } else {
        if !reference_ended {
            if world.next_frame()?.is_some() {
                return Err("recording exhausted before original reference inputs".into());
            }
            reference_ended = true;
        }
        "matched_reference_run"
    };
    Ok(
        json!({"schema":"ballance-world-comparison-v1","gameplay_runtime":gameplay,"reference":path,"level":level,
            "recording_sha256":expected_hash,"physics_rt_sha256":RETAIL_SHA256,"startup_frames":startup,
            "status":status,"matched_frames":compared,"processed_inputs":processed,"matched_prefix_frames":first.as_ref().map_or(processed,|d|d["input_index"].as_u64().unwrap() as usize),"compared_body_samples":compared_bodies,"peak_physical_bodies":peak_bodies,
            "first_difference":first,"first_differences_by_field":field_first.into_values().collect::<Vec<_>>(),"keep_going":keep_going,"runtime_error":run_error,"events":events,
        "reference_run_ended":reference_ended,"world_footer_verified":world.footer_verified,"original_records_read":world.records,"terminal_non_input_process_frames":world.terminal_non_input_frames,
            "elapsed_ms":begin.elapsed().as_secs_f64()*1000.,"identity":sim.identity(),
            "native_sphere_addresses":native_addresses,
            "coverage":{"membership":"all physical objects, including fixed and sleeping objects","identity":"unique exact raw object-name bytes; process IDs and pointers are excluded",
            "dynamic_fields":stream::CORE_FIELDS.iter().map(|f|f.name).collect::<Vec<_>>(),"sleeping":true,"physical_entity_matrices":matrices,
            "floating_point":"exact stored f32/f64 bits, including signed zero","sample_phase":"post original TASSupport OnProcess; display frame plus manifest offset"},
            "excluded":["native-only contact caches, solver iteration state and unexposed movement references","nonphysical scene entities and database state","full raw-stream hash verification beyond the consumed prefix"],
            "reference_outcome":manifest.get("outcome"),"reference_level_finished":manifest.get("level_finished")
        }),
    )
}

/// CLI also accepts a directory for a serial corpus run; each failure is kept.
pub fn command(args: &[String]) -> Result<bool, Error> {
    const USAGE: &str = "usage: ballance-tas compare-world ASSETS REFERENCE.tar.gz|DIRECTORY [--frames N] [--matrices] [--ballance-runtime] [--native-sphere-addresses] [--keep-going] [--out REPORT.json]";
    let mut limit = usize::MAX;
    let mut native_addresses = false;
    let mut gameplay = GameplayRuntime::default();
    let mut matrices = false;
    let mut keep_going = false;
    let mut output: Option<&String> = None;
    let mut positionals: Vec<&String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(true);
            }
            "--frames" => {
                i += 1;
                limit = args.get(i).ok_or("missing --frames value")?.parse()?;
                if limit == 0 {
                    return Err("frame limit must be positive".into());
                }
            }
            "--matrices" => matrices = true,
            "--ballance-runtime" => gameplay = GameplayRuntime::Rules,
            "--native-sphere-addresses" => native_addresses = true,
            "--keep-going" => keep_going = true,
            "--out" => {
                i += 1;
                output = Some(args.get(i).ok_or("missing --out value")?);
            }
            flag if flag.starts_with("--") => {
                return Err(format!("unknown compare-world argument {flag}").into());
            }
            _ => positionals.push(&args[i]),
        }
        i += 1;
    }
    if positionals.len() != 2 {
        return Err(USAGE.into());
    }
    let assets_arg = positionals[0];
    let path = Path::new(positionals[1]);
    let mut report = if path.is_dir() {
        let mut files = std::fs::read_dir(path)?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().ends_with(".reference.tar.gz"))
            })
            .collect::<Vec<_>>();
        files.sort();
        if files.is_empty() {
            return Err("no reference packs in directory".into());
        }
        let mut reports = Vec::new();
        for file in files {
            eprintln!("comparing {}", file.display());
            reports.push(
                match compare_pack_with_addresses(
                    Path::new(assets_arg),
                    &file,
                    limit,
                    matrices,
                    keep_going,
                    native_addresses,
                    gameplay,
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        json!({"reference":file,"status":"comparison_error","error":e.to_string()})
                    }
                },
            );
        }
        json!({"schema":"ballance-world-corpus-comparison-v1","reports":reports})
    } else {
        compare_pack_with_addresses(
            Path::new(assets_arg),
            path,
            limit,
            matrices,
            keep_going,
            native_addresses,
            gameplay,
        )?
    };
    let executable = std::env::current_exe()?;
    report["runner"] = json!({"executable":executable,"sha256":format!("{:x}",Sha256::digest(std::fs::read(&executable)?))});
    let passed = |r: &Value| {
        r["status"]
            .as_str()
            .is_some_and(|s| s.starts_with("matched_"))
    };
    let success = report
        .get("reports")
        .and_then(Value::as_array)
        .map_or_else(|| passed(&report), |r| r.iter().all(passed));
    let text = serde_json::to_string_pretty(&report)?;
    if let Some(path) = output {
        std::fs::write(path, text.as_bytes())?;
    }
    println!("{text}");
    Ok(success)
}

#[cfg(test)]
mod tests;
