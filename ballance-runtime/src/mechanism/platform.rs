//! Checkpoint and starting platform controllers.
use super::{Checkpoint, CheckpointState, StartFlames, proximity::Sensor};
use crate::{Result, host::Host, particles::ParticleSource, runtime::ActionHost};
use ballance_host::{assets::scene::SceneResource, scene::parameters::ParameterView};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformKind {
    Checkpoint(Checkpoint),
    Start(StartFlames),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Platform {
    pub controller: u32,
    pub kind: PlatformKind,
}
impl Platform {
    pub(crate) fn valid(
        &self,
        scene: &SceneResource,
        emitters: &BTreeMap<u32, ParticleSource>,
    ) -> bool {
        let parameter = |id| scene.parameters.entries.contains_key(&id);
        let object = |id: u32| (id as usize) < scene.objects.len();
        scene
            .owners
            .values()
            .any(|o| o.scripts.contains(&self.controller))
            && match &self.kind {
                PlatformKind::Checkpoint(c) => {
                    [
                        c.level_table,
                        c.ball_position,
                        c.gameplay_recipient,
                        c.sound_recipient,
                    ]
                    .into_iter()
                    .all(parameter)
                        && [c.platform, c.center].into_iter().all(object)
                        && c.side_flames
                            .iter()
                            .chain([&c.center_flame])
                            .all(|id| emitters.contains_key(id))
                }
                PlatformKind::Start(s) => {
                    [s.level_table, s.ball_position, s.texture]
                        .into_iter()
                        .all(parameter)
                        && object(s.platform)
                        && s.flames.iter().all(|id| emitters.contains_key(id))
                }
            }
    }
}
#[derive(Clone)]
enum Controller {
    Checkpoint(CheckpointState),
    Start(Sensor),
}
#[derive(Clone)]
pub(crate) struct PlatformState {
    pub active: bool,
    start: bool,
    controller: Controller,
}
impl PlatformState {
    pub(crate) fn new(def: &Platform) -> Self {
        Self {
            active: false,
            start: true,
            controller: match def.kind {
                PlatformKind::Checkpoint(_) => Controller::Checkpoint(Default::default()),
                PlatformKind::Start(_) => Controller::Start(Default::default()),
            },
        }
    }
    pub(crate) fn activate(&mut self, enabled: bool, reset: bool) {
        self.active = enabled;
        self.start |= reset;
    }

    #[inline]
    pub(crate) fn sleep_frames(&self) -> u32 {
        if !self.active || self.start {
            return 0;
        }
        match &self.controller {
            Controller::Checkpoint(state) => state.sleep_frames(),
            Controller::Start(sensor) => sensor.sleep_frames(),
        }
    }

    #[inline]
    pub(crate) fn fast_forward_sleep(&mut self, skipped: u32) {
        match &mut self.controller {
            Controller::Checkpoint(state) => state.fast_forward_sleep(skipped),
            Controller::Start(sensor) => sensor.fast_forward(skipped),
        }
    }
    pub(crate) fn advance(
        &mut self,
        def: &Platform,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let start = std::mem::take(&mut self.start);
        self.active = match (&mut self.controller, &def.kind) {
            (Controller::Checkpoint(state), PlatformKind::Checkpoint(c)) => {
                state.update(c, start, p, game)?
            }
            (Controller::Start(sensor), PlatformKind::Start(s)) => {
                s.update(sensor, start, p, game)?
            }
            _ => unreachable!("controller is created from this platform"),
        };
        Ok(self.active)
    }
}
