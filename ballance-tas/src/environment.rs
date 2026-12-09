//! Reference environment and headless replay configuration.
use ballance_core::{Result, SimulationConfig, resources::ResourcePack};
use ballance_host::scene::system::{DisplayDriver, DisplayMode};

pub use ballance_core::resources::{
    load, load_custom_level_for_runtime, load_for_headless_runtime, load_for_runtime,
};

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

/// Parse a stock level selector such as `1`, `12`, `Level_01`, or `Level_12.NMO`.
pub fn parse_level_number(raw: &str) -> std::result::Result<u8, String> {
    let trimmed = raw.trim();
    let without_ext = trimmed
        .strip_suffix(".NMO")
        .or_else(|| trimmed.strip_suffix(".nmo"))
        .unwrap_or(trimmed);
    let digits = without_ext
        .strip_prefix("Level_")
        .or_else(|| without_ext.strip_prefix("level_"))
        .unwrap_or(without_ext);
    let level: u8 = digits
        .parse()
        .map_err(|_| format!("invalid level '{raw}', expected 1..=13 or Level_01..=Level_13"))?;
    if !(1..=13).contains(&level) {
        return Err(format!("level {level} out of range 1..=13"));
    }
    Ok(level)
}
