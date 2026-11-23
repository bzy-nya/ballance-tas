//! Load resources and guest files for a selected gameplay runtime.
use crate::{Result, SimulationConfig, resources::ResourcePack, runtime::GameplayRuntime};
use std::path::Path;

pub fn load(root: &Path, guest_directory: &[u8]) -> Result<(ResourcePack, SimulationConfig)> {
    let (pack, system) = ResourcePack::load_with_guest_files(root, guest_directory)?;
    Ok((
        pack,
        SimulationConfig {
            system,
            ..Default::default()
        },
    ))
}

pub fn load_for_runtime(
    root: &Path,
    guest_directory: &[u8],
    level: u8,
    runtime: GameplayRuntime,
) -> Result<(ResourcePack, SimulationConfig)> {
    if runtime != GameplayRuntime::Rules {
        return load(root, guest_directory);
    }
    let (pack, system) = rayon::join(
        || ResourcePack::load_rule_assets(root, level),
        || ResourcePack::guest_system(root, guest_directory),
    );
    Ok((
        pack?,
        SimulationConfig {
            system: system?,
            ..Default::default()
        },
    ))
}
