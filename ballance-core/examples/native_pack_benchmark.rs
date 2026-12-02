//! Compare resource-pack loading with a fresh catalog and with a resident one.
use ballance_core::{Error, Result, resources::ResourcePack};
use std::{path::Path, sync::Arc, time::Instant};

fn median(samples: &mut [f64]) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2]
}

fn load(root: &Path, level: u8) -> Result<(ResourcePack, f64)> {
    let start = Instant::now();
    let pack = ResourcePack::load_native_level(root, level)?;
    Ok((pack, start.elapsed().as_secs_f64() * 1000.))
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [first, second, level] = args.as_slice() else {
        return Err(Error(
            "usage: native_pack_benchmark FIRST_ASSETS SECOND_ASSETS LEVEL".into(),
        ));
    };
    let roots = [Path::new(first), Path::new(second)];
    let level: u8 = level
        .to_string_lossy()
        .parse()
        .map_err(|error| Error(format!("invalid level: {error}")))?;
    let mut samples = [Vec::new(), Vec::new()];
    let sources = |pack: &ResourcePack| {
        pack.entries()
            .map(|entry| (entry.path.clone(), entry.sha256.clone()))
            .collect::<Vec<_>>()
    };
    let mut expected = None;
    for pass in 0..6 {
        for index in [pass % 2, 1 - pass % 2] {
            let (pack, elapsed) = load(roots[index], level)?;
            let current = sources(&pack);
            if let Some(expected) = &expected {
                if current != *expected {
                    return Err(Error(
                        "the resource packs use different original assets".into(),
                    ));
                }
            } else {
                expected = Some(current);
            }
            if pass > 0 {
                samples[index].push(elapsed);
            }
        }
    }
    let (resident, _) = load(roots[1], level)?;
    let common = resident.resource("Gameplay")?;
    let mut warm = Vec::new();
    for _ in 0..5 {
        let (pack, elapsed) = load(roots[1], level)?;
        if !Arc::ptr_eq(&common, &pack.resource("Gameplay")?) {
            return Err(Error("loader did not reuse the shared catalog".into()));
        }
        warm.push(elapsed);
    }
    println!("first (initial catalog): {:.2} ms", median(&mut samples[0]));
    println!(
        "second (initial catalog): {:.2} ms",
        median(&mut samples[1])
    );
    println!(
        "second (shared catalog already loaded): {:.2} ms",
        median(&mut warm)
    );
    Ok(())
}
