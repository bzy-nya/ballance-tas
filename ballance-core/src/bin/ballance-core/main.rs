//! Inspection/validation tools only. There is deliberately no fake simulator.

mod validation;
#[cfg(test)]
mod validation_tests;

use ballance_core::input::tas::Recording;
use std::{env, fs};
use validation::{FloatComparison, Trace, TraceMetadata};

fn run(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    match args {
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
        _ => Err("usage: ballance-core inspect INPUT.tas | compare REFERENCE.json ACTUAL.json | import-dump DUMP.txt METADATA.json OUTPUT.json (key mapping is required in metadata)".into()),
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
