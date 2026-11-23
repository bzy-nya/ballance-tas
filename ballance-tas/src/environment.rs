//! Preserve the TAS environment entry point while Core prepares the resources.
use ballance_core::{Result, SimulationConfig, resources::ResourcePack, runtime::GameplayRuntime};
use std::path::Path;
use virtools_runtime::system::{DisplayDriver, DisplayMode};

pub use ballance_core::environment::{load, load_for_runtime};

/// Restore the startup inputs of the original Env_A Player.
pub fn apply_reference_environment(
    pack: &mut ResourcePack,
    config: &mut SimulationConfig,
    environment: Option<&str>,
) -> Result<()> {
    if environment != Some("A") {
        return Ok(());
    }
    crate::compat::player_hotfix::bypass_screen_mode_test(pack)?;
    // CKDX8Rasterizer.dll in the reference bottle reports these resolutions
    // in this order, first at 32 bpp and then at 16 bpp. The authored
    // Screen Modes graph allocates an owned CK parameter for each distinct
    // (width, height, bpp) and releases it before the menu loads.
    const RESOLUTIONS: [(i32, i32); 22] = [
        (960, 600),
        (1024, 640),
        (1024, 665),
        (1147, 716),
        (1147, 745),
        (1280, 800),
        (1352, 845),
        (1352, 878),
        (1512, 945),
        (1512, 982),
        (1800, 1125),
        (1800, 1169),
        (1920, 1200),
        (2048, 1280),
        (2048, 1330),
        (2294, 1432),
        (2294, 1490),
        (2560, 1600),
        (2704, 1690),
        (2704, 1756),
        (3024, 1890),
        (3024, 1964),
    ];
    let modes: Vec<_> = [32, 16]
        .into_iter()
        .flat_map(|bpp| {
            RESOLUTIONS.into_iter().flat_map(move |(width, height)| {
                [120, 60, 59, 50, 48, 47]
                    .into_iter()
                    .map(move |refresh_rate| DisplayMode {
                        width,
                        height,
                        bpp,
                        refresh_rate,
                    })
            })
        })
        .collect();
    config.system.current_driver = 0;
    // Player.ini uses 1024 x 640 x 16. GameSettings[0,1] stores mode 138.
    config.system.current_mode = modes
        .iter()
        .position(|m| (m.width, m.height, m.bpp) == (1024, 640, 16))
        .unwrap() as i32;
    let name = b"NVIDIA GeForce 8800 GTX (T&L DX8)".to_vec();
    let texture_formats = config
        .system
        .drivers
        .first()
        .map(|d| d.texture_formats.clone())
        .unwrap_or_default();
    config.system.drivers = vec![DisplayDriver {
        description: name.clone(),
        name,
        modes,
        texture_formats,
    }];
    Ok(())
}

/// Native no-GUI playback skips presentation scripts, particles, HUD bindings and optional audio work.
pub fn load_for_headless_runtime(
    root: &Path,
    guest_directory: &[u8],
    level: u8,
    runtime: GameplayRuntime,
) -> Result<(ResourcePack, SimulationConfig)> {
    let (pack, mut config) = load_for_runtime(root, guest_directory, level, runtime)?;
    if runtime == GameplayRuntime::Rules {
        config.particles = ballance_core::simulation::ParticleMode::Skip;
        config.hud_render_bindings = false;
        config.visual_scripts = false;
        config.music_manager = false;
        config.sound_manager = false;
        config.wave_audio = false;
        config.sound_effects = false;
    }
    Ok((pack, config))
}
