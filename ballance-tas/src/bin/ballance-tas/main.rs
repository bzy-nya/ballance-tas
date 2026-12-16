//! Resource inspection, headless level execution and trajectory validation.

mod level;
mod reference_replay;
mod validation;
#[cfg(test)]
mod validation_tests;

use ballance_core::runtime::GameplayRuntime;
use ballance_core::simulation::ExtraRewardMode;
use ballance_tas::{compat::PlayMinionMode, environment::parse_level_number, tas::Recording};
use std::{env, fs, path::PathBuf};
use validation::{FloatComparison, Trace, TraceMetadata};

const USAGE: &str = "\
usage:
  ballance-tas compare-world ASSETS REFERENCE.tar.gz|DIRECTORY [--frames N] [--matrices] [--ballance-runtime] [--native-sphere-addresses] [--keep-going] [--out REPORT.json]
  ballance-tas reference-replay ASSETS REFERENCE.tar.gz [FRAME_LIMIT] [--frames N] [--ballance-runtime] [--suppress-sound-instances | --rewrite-play-minion]
  ballance-tas replay-level ASSET_ROOT INPUT.tas [--level 1..13|Level_XX] [--trace OUTPUT.csv] [--skip-opening] [--until-finish] [--ballance-runtime] [--instant-extra-rewards] [--suppress-sound-instances | --rewrite-play-minion]
  ballance-tas inspect INPUT.tas
  ballance-tas inspect-level ASSET_ROOT Level_01.NMO
  ballance-tas compare REFERENCE.json ACTUAL.json
  ballance-tas import-dump DUMP.txt METADATA.json OUTPUT.json";

#[derive(Debug, PartialEq, Eq)]
struct ReplayLevelArgs {
    root: PathBuf,
    tas: PathBuf,
    level: u8,
    trace: Option<PathBuf>,
    skip_opening: bool,
    until_finish: bool,
    play_minion: PlayMinionMode,
    gameplay: GameplayRuntime,
    extra_rewards: ExtraRewardMode,
}

fn default_gameplay_runtime() -> GameplayRuntime {
    #[cfg(feature = "virtools")]
    {
        GameplayRuntime::Virtools
    }
    #[cfg(not(feature = "virtools"))]
    {
        GameplayRuntime::Rules
    }
}

fn parse_replay_level_args(args: &[String]) -> Result<Option<ReplayLevelArgs>, String> {
    let mut level: u8 = 1;
    let mut trace: Option<PathBuf> = None;
    let mut skip_opening = false;
    let mut until_finish = false;
    let mut play_minion = PlayMinionMode::Original;
    let mut gameplay = default_gameplay_runtime();
    let mut extra_rewards = ExtraRewardMode::Simulate;
    let mut positionals: Vec<&str> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!(
                    "usage: ballance-tas replay-level ASSET_ROOT INPUT.tas [--level 1..13|Level_XX] [--trace OUTPUT.csv] [--skip-opening] [--until-finish] [--ballance-runtime] [--instant-extra-rewards] [--suppress-sound-instances | --rewrite-play-minion]"
                );
                return Ok(None);
            }
            "--level" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --level".to_string())?;
                level = parse_level_number(raw)?;
            }
            "--trace" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --trace".to_string())?;
                trace = Some(PathBuf::from(raw));
            }
            "--skip-opening" => skip_opening = true,
            "--until-finish" => until_finish = true,
            "--ballance-runtime" => gameplay = GameplayRuntime::Rules,
            "--instant-extra-rewards" => extra_rewards = ExtraRewardMode::Instant,
            "--suppress-sound-instances" => play_minion = PlayMinionMode::Intercept,
            "--rewrite-play-minion" => play_minion = PlayMinionMode::Rewrite,
            flag if flag.starts_with("--") => {
                return Err(format!("unknown replay-level option '{flag}'"));
            }
            pos => positionals.push(pos),
        }
        i += 1;
    }

    if positionals.len() != 2 {
        return Err(
            "replay-level expects ASSET_ROOT and INPUT.tas (run with --help for options)".into(),
        );
    }

    Ok(Some(ReplayLevelArgs {
        root: PathBuf::from(positionals[0]),
        tas: PathBuf::from(positionals[1]),
        level,
        trace,
        skip_opening,
        until_finish,
        play_minion,
        gameplay,
        extra_rewards,
    }))
}

fn run(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    let Some((command, rest)) = args.split_first() else {
        return Err(USAGE.into());
    };
    match command.as_str() {
        "--help" | "-h" => {
            println!("{USAGE}");
            Ok(true)
        }
        "compare-world" => ballance_tas::world_reference::command(rest),
        "reference-replay" => reference_replay::run(rest, default_gameplay_runtime()),
        "replay-level" => match parse_replay_level_args(rest)? {
            Some(parsed) => level::replay(
                &parsed.root,
                &parsed.tas,
                parsed.level,
                parsed.trace.as_deref(),
                parsed.skip_opening,
                parsed.until_finish,
                parsed.play_minion,
                parsed.gameplay,
                parsed.extra_rewards,
            ),
            None => Ok(true),
        },
        "inspect" => {
            let [file] = rest else {
                return Err("usage: ballance-tas inspect INPUT.tas".into());
            };
            let record = Recording::decode(&fs::read(file)?)?;
            let frames = record.frames();
            let duration: f64 = frames.iter().map(|f| f64::from(f.delta.millis())).sum();
            println!(
                "{}",
                serde_json::json!({
                    "frames": frames.len(),
                    "input_duration_ms": duration,
                    "physics_parity": "not_validated",
                    "contains_state_reference": false,
                })
            );
            Ok(true)
        }
        "inspect-level" => {
            let [root, file] = rest else {
                return Err("usage: ballance-tas inspect-level ASSET_ROOT Level_01.NMO".into());
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&level::inspect(std::path::Path::new(root), file)?)?
            );
            Ok(true)
        }
        "compare" => {
            let [reference, actual] = rest else {
                return Err("usage: ballance-tas compare REFERENCE.json ACTUAL.json".into());
            };
            let reference = Trace::from_json(&fs::read(reference)?)?;
            let actual = Trace::from_json(&fs::read(actual)?)?;
            let report = validation::compare(&reference, &actual, FloatComparison::ExactBits)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(report.matches)
        }
        "import-dump" => {
            let [dump, metadata, output] = rest else {
                return Err(
                    "usage: ballance-tas import-dump DUMP.txt METADATA.json OUTPUT.json (key mapping is required in metadata)"
                        .into(),
                );
            };
            let metadata: TraceMetadata = serde_json::from_slice(&fs::read(metadata)?)?;
            let trace = validation::import_ballance_dump(&fs::read_to_string(dump)?, metadata)?;
            fs::write(output, trace.to_json()?)?;
            Ok(true)
        }
        _ => Err(format!("unknown subcommand '{command}'\n{USAGE}").into()),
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

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn replay_level_accepts_flags_in_any_order_and_numeric_levels() {
        let a = parse_replay_level_args(&strings(&[
            "--instant-extra-rewards",
            "--skip-opening",
            "--level",
            "4",
            "assets",
            "--ballance-runtime",
            "movie.tas",
            "--until-finish",
            "--trace",
            "out.csv",
            "--suppress-sound-instances",
        ]))
        .unwrap()
        .unwrap();
        let b = parse_replay_level_args(&strings(&[
            "assets",
            "movie.tas",
            "--suppress-sound-instances",
            "--trace",
            "out.csv",
            "--ballance-runtime",
            "--level",
            "Level_04.NMO",
            "--until-finish",
            "--skip-opening",
            "--instant-extra-rewards",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(a, b);
        assert_eq!(a.level, 4);
        assert!(a.skip_opening);
        assert!(a.until_finish);
        assert_eq!(a.gameplay, GameplayRuntime::Rules);
        assert_eq!(a.extra_rewards, ExtraRewardMode::Instant);
        assert_eq!(a.play_minion, PlayMinionMode::Intercept);
    }

    #[test]
    fn replay_level_rejects_unknown_flags_and_out_of_range_levels() {
        assert!(parse_replay_level_args(&strings(&["assets", "m.tas", "--bogus"])).is_err());
        assert!(parse_replay_level_args(&strings(&["assets", "m.tas", "--level", "99"])).is_err());
        assert!(parse_replay_level_args(&strings(&["assets"])).is_err());
    }
}
