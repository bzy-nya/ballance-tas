//! Resource inspection, headless level execution and trajectory validation.

mod level;
mod validation;
#[cfg(test)]
mod validation_tests;

use ballance_core::runtime::GameplayRuntime;
use ballance_core::simulation::ExtraRewardMode;
use ballance_tas::{
    compat::PlayMinionMode,
    replay::{play_minion_option, split_extra_reward_mode, split_gameplay_runtime},
    tas::Recording,
};
use std::{env, fs};
use validation::{FloatComparison, Trace, TraceMetadata};

fn run(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    if args.first().is_some_and(|s| s == "compare-world") {
        return ballance_tas::world_reference::command(&args[1..]);
    }
    let (args, gameplay, play_minion, extra_rewards) =
        if args.first().is_some_and(|arg| arg == "replay-level") {
            let (args, extra_rewards) = split_extra_reward_mode(args);
            let (args, gameplay) = split_gameplay_runtime(args);
            let play_minion = play_minion_option(args.last().map(String::as_str));
            let args = if play_minion == PlayMinionMode::Original {
                args
            } else {
                &args[..args.len() - 1]
            };
            (args, gameplay, play_minion, extra_rewards)
        } else {
            (
                args,
                #[cfg(feature = "virtools")]
                GameplayRuntime::Virtools,
                #[cfg(not(feature = "virtools"))]
                GameplayRuntime::Rules,
                PlayMinionMode::Original,
                ExtraRewardMode::Simulate,
            )
        };
    match args {
        [command, root, tas, flag, selected] if command == "replay-level" && flag=="--level" => level::replay(std::path::Path::new(root),std::path::Path::new(tas),selected,None,play_minion,gameplay,extra_rewards),
        [command, root, tas, flag, selected, trace_flag, trace] if command == "replay-level" && flag=="--level" && trace_flag=="--trace" => level::replay(std::path::Path::new(root),std::path::Path::new(tas),selected,Some(std::path::Path::new(trace)),play_minion,gameplay,extra_rewards),
        [command, root, tas] if command == "replay-level" => level::replay(std::path::Path::new(root),std::path::Path::new(tas),"Level_01",None,play_minion,gameplay,extra_rewards),
        [command, root, tas, flag, trace] if command == "replay-level"&&flag=="--trace" => level::replay(std::path::Path::new(root),std::path::Path::new(tas),"Level_01",Some(std::path::Path::new(trace)),play_minion,gameplay,extra_rewards),
        [command, file] if command == "inspect" => {
            let record = Recording::decode(&fs::read(file)?)?;
            let frames = record.frames();
            let duration: f64 = frames.iter().map(|f| f64::from(f.delta.millis())).sum();
            println!("{}", serde_json::json!({
                "frames": frames.len(), "input_duration_ms": duration,
                "physics_parity": "not_validated", "contains_state_reference": false,
            }));
            Ok(true)
        }
        [command, root, file] if command == "inspect-level" => {
            println!("{}", serde_json::to_string_pretty(&level::inspect(std::path::Path::new(root), file)?)?);
            Ok(true)
        }
        [command, reference, actual] if command == "compare" => {
            let reference = Trace::from_json(&fs::read(reference)?)?;
            let actual = Trace::from_json(&fs::read(actual)?)?;
            let report = validation::compare(&reference, &actual, FloatComparison::ExactBits)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(report.matches)
        }
        [command, dump, metadata, output] if command == "import-dump" => {
            let metadata: TraceMetadata = serde_json::from_slice(&fs::read(metadata)?)?;
            let trace = validation::import_ballance_dump(
                &fs::read_to_string(dump)?, metadata)?;
            fs::write(output, trace.to_json()?)?;
            Ok(true)
        }
        _ => Err("usage: ballance-tas compare-world ASSETS REFERENCE.tar.gz|DIRECTORY [--frames N] [--matrices] [--native-sphere-addresses] [--keep-going] [--out REPORT.json] | replay-level ASSET_ROOT INPUT.tas [--level Level_XX] [--trace OUTPUT.csv] [--suppress-sound-instances | --rewrite-play-minion] [--ballance-runtime] [--instant-extra-rewards] | inspect INPUT.tas | inspect-level ASSET_ROOT Level_01.NMO | compare REFERENCE.json ACTUAL.json | import-dump DUMP.txt METADATA.json OUTPUT.json (key mapping is required in metadata)".into()),
    }
}

fn main() {
    match run(&env::args().skip(1).collect::<Vec<_>>()) {
        Ok(true) => (),
        Ok(false) => std::process::exit(1),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    }
}
