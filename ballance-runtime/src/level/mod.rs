//! Assemble a map and run the rules of the current level.
use crate::{FrameInput, Result, host::Host, runtime::ActionHost};
use ballance_host::scene::{SceneContext, parameters::ParameterView};

mod camera;
pub mod checks;
pub mod energy;
pub mod events;
pub mod ingame;
pub mod load;
pub mod placement;
pub mod scoreboard;
pub mod sectors;
pub mod setup;
pub mod terrain;
pub mod tutorial;
pub mod weather;

/// Bindings of the shared in-game scene. Different levels supply their own objects and table rows.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct LevelGameplay {
    pub events: events::LevelEvents,
    pub sectors: sectors::Sectors,
    pub weather: weather::Weather,
    pub controls: crate::player::InputSettings,
    pub ingame: ingame::Ingame,
    pub tutorial: tutorial::Tutorial,
    pub scoreboard: scoreboard::Scoreboard,
}
impl LevelGameplay {
    pub fn controllers(&self) -> [u32; 8] {
        [
            self.events.controller,
            self.sectors.controller,
            self.weather.sky,
            self.weather.storm,
            self.controls.controller,
            self.scoreboard.controller,
            self.tutorial.controller,
            self.ingame.controller,
        ]
    }
    pub(crate) fn valid(&self, scene: &ballance_host::assets::scene::SceneResource) -> bool {
        let ids = self.controllers();
        self.events.owner == self.weather.owner
            && self.events.sector_manager == self.sectors.controller
            && self.ingame.valid(scene)
            && self.scoreboard.valid(scene)
            && self.events.valid(scene)
            && self.sectors.valid(scene)
            && self.weather.valid(scene)
            && self.controls.valid(scene)
            && scene
                .owners
                .get(&self.events.owner)
                .is_some_and(|o| ids.iter().all(|id| o.scripts.contains(id)))
            && ids.iter().enumerate().all(|(i, id)| !ids[..i].contains(id))
    }
}

#[derive(Clone, Default)]
pub(crate) struct LevelState {
    events: events::EventState,
    ingame: ingame::PlayState,
    tutorial: tutorial::LessonState,
    score: scoreboard::ScoreState,
    sectors: sectors::SectorState,
    weather: weather::WeatherState,
    controls_active: bool,
    controls_requested: bool,
}
impl LevelState {
    pub(crate) fn receive(
        &mut self,
        d: &LevelGameplay,
        owner: u32,
        kind: crate::Signal,
    ) -> Option<u32> {
        if owner != d.events.owner {
            return None;
        }
        self.ingame.receive(kind);
        self.tutorial.receive(kind);
        if self.score.receive(kind) {
            return Some(d.scoreboard.controller);
        }
        if kind == crate::Signal::Refresh {
            self.weather.refresh().then_some(d.weather.sky)
        } else {
            self.events.receive(kind).then_some(d.events.controller)
        }
    }

    pub(crate) fn release(&mut self, scene: &mut SceneContext) {
        self.weather.release_sky(scene);
    }

    pub(crate) fn active(&self, d: &LevelGameplay, id: u32) -> Option<bool> {
        if id == d.ingame.controller {
            return Some(self.ingame.active);
        }
        if id == d.tutorial.controller {
            return Some(self.tutorial.active);
        }
        if id == d.scoreboard.controller {
            return Some(self.score.active);
        }
        if id == d.events.controller {
            Some(self.events.active)
        } else if id == d.sectors.controller {
            Some(self.sectors.active)
        } else if id == d.controls.controller {
            Some(self.controls_active)
        } else {
            self.weather.active(&d.weather, id)
        }
    }
    pub(crate) fn activate(
        &mut self,
        d: &LevelGameplay,
        id: u32,
        active: bool,
        reset: bool,
        scene: &mut SceneContext,
    ) {
        if id == d.ingame.controller {
            self.ingame.activate(active, reset);
        } else if id == d.tutorial.controller {
            self.tutorial.activate(active, reset);
        } else if id == d.scoreboard.controller {
            self.score.activate(active, reset);
        } else if id == d.events.controller {
            self.events.activate(active, reset);
        } else if id == d.sectors.controller {
            self.sectors.activate(active, reset);
        } else if id == d.controls.controller {
            self.controls_active = active;
            self.controls_requested |= reset;
        } else {
            self.weather.activate(&d.weather, id, active, reset, scene);
        }
    }
    pub(crate) fn advance_ingame(
        &mut self,
        d: &LevelGameplay,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.ingame.advance(d, input, p, game)
    }
    pub(crate) fn advance_tutorial(
        &mut self,
        d: &LevelGameplay,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.tutorial.advance(d, input, p, game)
    }
    pub(crate) fn advance_scoreboard(
        &mut self,
        d: &LevelGameplay,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.score.advance(&d.scoreboard, input, p, game)
    }
    pub(crate) fn advance_events(
        &mut self,
        d: &LevelGameplay,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.events.advance(&d.events, input, p, game)
    }
    pub(crate) fn advance_sectors(
        &mut self,
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.sectors.advance(&d.sectors, p, game)
    }
    pub(crate) fn advance_controls(
        &mut self,
        d: &LevelGameplay,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if std::mem::take(&mut self.controls_requested) {
            d.controls
                .refresh(game.context().global(d.events.owner)?, p, game)?;
        }
        self.controls_active = false;
        Ok(false)
    }
    pub(crate) fn advance_weather(
        &mut self,
        d: &LevelGameplay,
        id: u32,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.weather
            .advance(&d.weather, id, input.delta_millis(), p, game)
    }
}
