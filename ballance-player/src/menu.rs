use crate::player_menu::{PlayerMenu, PlayerMenuClick};
use ballance_core::resources::ResourcePack;
use serde::Deserialize;
use std::{fs, path::Path};

const BUNDLED_LAYOUT: &str = include_str!("../../assets/player/menu.json");

/// Authored object names in the original menu's JSON scene. Input picking and
/// rendering use that scene's own positions, materials, fonts and animations.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    main_start: String,
    level_back: String,
    level_button_prefix: String,
    level_count: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    Opening,
    Main,
    Levels,
    Loading,
    Game,
}

pub struct Menu {
    layout: Layout,
    screen: Screen,
}

impl Menu {
    pub fn new(assets: &Path) -> Self {
        let layout = fs::read_to_string(assets.join("player/menu.json"))
            .ok()
            .and_then(|data| serde_json::from_str(&data).ok())
            .unwrap_or_else(|| serde_json::from_str(BUNDLED_LAYOUT).expect("bundled menu layout"));
        Self {
            layout,
            screen: Screen::Opening,
        }
    }
}

impl PlayerMenu for Menu {
    fn scene_ready(&mut self) {
        if self.screen == Screen::Opening {
            self.screen = Screen::Main;
        }
    }

    fn click(&mut self, object: &[u8], assets: &Path) -> PlayerMenuClick {
        if self.screen == Screen::Loading {
            return PlayerMenuClick::Consume;
        }
        if object == self.layout.main_start.as_bytes() && self.screen == Screen::Main {
            self.screen = Screen::Levels;
        } else if object == self.layout.level_back.as_bytes() && self.screen == Screen::Levels {
            self.screen = Screen::Main;
        } else if let Some(number) = object.strip_prefix(self.layout.level_button_prefix.as_bytes())
            && let Ok(number) = std::str::from_utf8(number)
            && let Ok(level) = number.parse::<u8>()
            && (1..=self.layout.level_count).contains(&level)
        {
            if !ResourcePack::has_native_level(assets, level) {
                return PlayerMenuClick::MissingLevel(level);
            }
        }
        PlayerMenuClick::Forward
    }

    fn select_level(&mut self, level: u8, assets: &Path) -> PlayerMenuClick {
        if !matches!(self.screen, Screen::Main | Screen::Levels | Screen::Game) {
            return PlayerMenuClick::Consume;
        }
        if !(1..=self.layout.level_count).contains(&level)
            || !ResourcePack::has_native_level(assets, level)
        {
            self.screen = Screen::Levels;
            return PlayerMenuClick::MissingLevel(level);
        }
        self.screen = Screen::Loading;
        PlayerMenuClick::LoadLevel(level)
    }

    fn level_started(&mut self) {
        if self.screen == Screen::Loading {
            self.screen = Screen::Game;
        }
    }

    fn load_failed(&mut self) -> bool {
        if self.screen == Screen::Loading {
            self.screen = Screen::Levels;
            true
        } else {
            false
        }
    }

    fn reopen(&mut self) {
        self.screen = Screen::Opening;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_can_open_and_show_levels_without_level_assets() {
        let assets = tempfile::tempdir().unwrap();
        let mut menu = Menu::new(assets.path());
        assert_eq!(menu.screen, Screen::Opening);
        menu.scene_ready();
        assert_eq!(menu.screen, Screen::Main);
        assert!(matches!(
            menu.click(b"M_Main_But_1", assets.path()),
            PlayerMenuClick::Forward
        ));
        assert_eq!(menu.screen, Screen::Levels);
        assert!(matches!(
            menu.click(b"M_Start_But_01", assets.path()),
            PlayerMenuClick::MissingLevel(1)
        ));
        assert!(matches!(
            menu.click(b"M_Start_But_Back", assets.path()),
            PlayerMenuClick::Forward
        ));
        assert_eq!(menu.screen, Screen::Main);
    }

    #[test]
    fn selecting_an_installed_level_requests_its_load_once_and_can_retry() {
        let assets = tempfile::tempdir().unwrap();
        let runtime = assets.path().join("runtime");
        fs::create_dir(&runtime).unwrap();
        fs::write(runtime.join("Level_02.pack"), b"installation metadata").unwrap();

        let mut menu = Menu::new(assets.path());
        menu.scene_ready();
        menu.click(b"M_Main_But_1", assets.path());
        assert!(matches!(
            menu.select_level(2, assets.path()),
            PlayerMenuClick::MissingLevel(2)
        ));
        fs::write(runtime.join("shared.pack"), b"shared catalog").unwrap();
        assert!(matches!(
            menu.click(b"M_Start_But_01", assets.path()),
            PlayerMenuClick::MissingLevel(1)
        ));
        assert!(matches!(
            menu.select_level(2, assets.path()),
            PlayerMenuClick::LoadLevel(2)
        ));
        assert_eq!(menu.screen, Screen::Loading);
        assert!(matches!(
            menu.select_level(2, assets.path()),
            PlayerMenuClick::Consume
        ));
        menu.load_failed();
        assert!(matches!(
            menu.select_level(2, assets.path()),
            PlayerMenuClick::LoadLevel(2)
        ));
        menu.level_started();
        assert_eq!(menu.screen, Screen::Game);
        assert!(matches!(
            menu.select_level(2, assets.path()),
            PlayerMenuClick::LoadLevel(2)
        ));
        assert_eq!(menu.screen, Screen::Loading);
        menu.reopen();
        assert_eq!(menu.screen, Screen::Opening);
    }
}
