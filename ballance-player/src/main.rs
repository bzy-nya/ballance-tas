use ballance_client::gui::{Options, Renderer};
use ballance_core::runtime::GameplayRuntime;
use std::path::PathBuf;

mod desktop;
#[cfg(all(test, feature = "virtools"))]
mod game_flow_tests;
mod gameplay;
#[cfg(all(feature = "ballance-runtime", any(not(feature = "virtools"), test)))]
mod menu;
mod player_language;
mod player_menu;
mod player_scores;
mod player_settings;
mod ui;

fn main() {
    let runtime = if cfg!(feature = "virtools") {
        GameplayRuntime::Virtools
    } else {
        GameplayRuntime::Rules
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
        if cfg!(feature = "virtools") {
            assets.join("base.cmo").is_file()
        } else {
            assets.join("player/Menu.scene.json.gz").is_file()
                && assets.join("runtime/resource.pack").is_file()
        }
    };
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from));
    if let Some(installation) = exe_dir
        .as_ref()
        .map(|dir| dir.join("assets"))
        .filter(installation)
        .or_else(|| {
            // macOS `.app` bundle layout: `Ballance.app/Contents/MacOS/ballance-player`
            // -> `Ballance.app/Contents/Resources/assets`
            exe_dir
                .as_ref()
                .and_then(|dir| dir.parent())
                .map(|contents| contents.join("Resources/assets"))
                .filter(installation)
        })
        .or_else(|| {
            let assets = PathBuf::from("assets");
            installation(&assets).then_some(assets)
        })
    {
        options.assets = installation;
    }
    #[cfg(all(feature = "ballance-runtime", not(feature = "virtools")))]
    {
        let menu = menu::Menu::new(&options.assets);
        desktop::run(options, runtime, Some(Box::new(menu)));
    }
    #[cfg(feature = "virtools")]
    desktop::run(options, runtime, None);
}
