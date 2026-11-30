use ballance_client::gui::{Options, Renderer};
use ballance_core::runtime::GameplayRuntime;
use std::path::PathBuf;

mod desktop;
#[cfg(all(test, feature = "virtools"))]
mod game_flow_tests;
mod gameplay;
#[cfg(feature = "ballance-runtime")]
mod menu;
mod player_language;
mod player_menu;
mod player_settings;
mod ui;

fn main() {
    let runtime = if cfg!(feature = "ballance-runtime") {
        GameplayRuntime::Rules
    } else {
        GameplayRuntime::Virtools
    };
    let mut options = Options {
        profile: std::env::var_os("BALLANCE_PLAYER_FRAME_PROFILE").map(PathBuf::from),
        renderer: if cfg!(target_os = "macos") {
            Renderer::Metal
        } else {
            Renderer::Vulkan
        },
        ..Options::default()
    };
    let installation = |assets: &PathBuf| {
        if cfg!(feature = "ballance-runtime") {
            assets.join("player/Menu.scene.json.gz").is_file()
        } else {
            assets.join("base.cmo").is_file()
        }
    };
    if let Some(installation) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("assets")))
        .filter(installation)
        .or_else(|| {
            let assets = PathBuf::from("assets");
            installation(&assets).then_some(assets)
        })
    {
        options.assets = installation;
    }
    #[cfg(feature = "ballance-runtime")]
    {
        let menu = menu::Menu::new(&options.assets);
        desktop::run(options, runtime, Some(Box::new(menu)));
    }
    #[cfg(not(feature = "ballance-runtime"))]
    desktop::run(options, runtime, None);
}
