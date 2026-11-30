//! The finish platform, its suspended bridge and the balloon's lift.
use super::{
    moving_fixture::{Mount, Part},
    proximity::{DistanceRule, Sensor, Trigger},
};
use crate::{
    Error, Result,
    host::{Host, Lifecycle, Movement, RuntimeContext},
    runtime::ActionHost,
};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    rigid_body::AppliedForce,
    scene::{parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FinishBalloon {
    pub controller: u32,
    pub owner: u32,
    pub level: u32,
    pub player: u32,
    pub platform: u32,
    pub platform_channel: u32,
    pub wake_handle: u32,
    pub parts: Vec<Part>,
    pub mounts: Vec<Mount>,
    pub lift: [AppliedForce; 8],
    pub departure: AppliedForce,
    pub wake_range: DistanceRule,
    pub first_wake_check: i32,
    pub boarding_range: DistanceRule,
    pub first_boarding_check: i32,
    pub receivers: [u32; 2],
    pub ending: super::ending::Ending,
}
impl FinishBalloon {
    pub(crate) fn valid(&self, s: &SceneResource) -> bool {
        let parameter = |id| s.parameters.entries.contains_key(&id);
        s.owners
            .get(&self.owner)
            .is_some_and(|o| o.scripts.contains(&self.controller))
            && self.parts.len() == 18
            && self.mounts.len() == 20
            && self
                .handles()
                .chain([self.platform, self.wake_handle])
                .all(|id| (id as usize) < s.objects.len())
            && [self.level, self.player, self.platform_channel]
                .into_iter()
                .chain(self.receivers)
                .chain(self.parts.iter().map(|p| p.entity))
                .all(parameter)
            && self
                .mounts
                .iter()
                .all(|m| parameter(m.entity) && m.joint.channels().into_iter().all(parameter))
            && self
                .lift
                .iter()
                .chain([&self.departure])
                .all(|f| f.channels().into_iter().all(parameter))
            && self.ending.valid(s)
    }
    pub(crate) fn handles(&self) -> impl Iterator<Item = u32> + '_ {
        self.mounts
            .iter()
            .map(|m| m.handle)
            .chain(self.lift.iter().chain([&self.departure]).map(|f| f.handle))
    }
    pub(crate) fn release(
        &self,
        event: Lifecycle,
        keys: impl IntoIterator<Item = u32>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if !matches!(
            event,
            Lifecycle::Load | Lifecycle::Attach | Lifecycle::Delete | Lifecycle::Reset
        ) {
            return Ok(());
        }
        let r = RuntimeContext {
            scene: game.scene,
            resource: game.key,
            parameters: game.parameters,
        };
        for id in keys {
            if let Some(m) = self.mounts.iter().find(|m| m.handle == id) {
                game.host.mechanism_joint(m.handle, m.entity, None, &r)?;
            } else if let Some(f) = self
                .lift
                .iter()
                .chain([&self.departure])
                .find(|f| f.handle == id)
            {
                game.host.mechanism_force(*f, false, &r)?;
            }
        }
        Ok(())
    }
    fn parts(
        &self,
        enable: bool,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let r = RuntimeContext {
            scene: game.scene,
            resource: game.key,
            parameters: game.parameters,
        };
        for part in &self.parts {
            let id = p
                .read_with(part.entity, Value::object_id)?
                .ok_or_else(|| Error("missing balloon part".into()))?;
            game.host
                .mechanism_body(id, enable.then_some(&part.body), &r)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Idle,
    Watching,
    Boarding,
    CheckEnding,
    StartEnding,
    Departed,
    Restore,
}
#[derive(Clone, Default)]
pub(crate) struct BalloonState {
    pub(crate) active: bool,
    start: bool,
    phase: Phase,
    wake: Sensor,
    boarding: Sensor,
    movie: super::ending::EndingState,
}
impl BalloonState {
    pub(crate) fn new(def: &FinishBalloon) -> Self {
        Self {
            start: true,
            wake: Sensor::with_delay(def.first_wake_check),
            boarding: Sensor::with_delay(def.first_boarding_check),
            ..Default::default()
        }
    }
    pub(crate) fn activate(
        &mut self,
        def: &FinishBalloon,
        enable: bool,
        reset: bool,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.active = enable;
        if reset {
            self.start = true;
            self.phase = Phase::Idle;
            self.movie.reset();
            let mut handles = def.handles().collect::<Vec<_>>();
            handles.sort_unstable();
            def.release(Lifecycle::Reset, handles, game)?;
        }
        Ok(())
    }
    #[inline]
    pub(crate) fn sleep_frames(&self) -> u32 {
        if !self.active || self.start {
            return 0;
        }
        match self.phase {
            Phase::Watching => self.wake.sleep_frames(),
            Phase::Boarding => self.boarding.sleep_frames(),
            _ => 0,
        }
    }

    #[inline]
    pub(crate) fn fast_forward_sleep(&mut self, skipped: u32) {
        match self.phase {
            Phase::Watching => self.wake.fast_forward(skipped),
            Phase::Boarding => self.boarding.fast_forward(skipped),
            _ => {}
        }
    }

    pub(crate) fn advance(
        &mut self,
        def: &FinishBalloon,
        dt: f32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let r = RuntimeContext {
            resource: game.key,
            scene: game.scene,
            parameters: game.parameters,
        };
        let flag = |col| -> Result<Option<Value>> {
            let table = p
                .read_with(def.level, Value::object_id)?
                .ok_or_else(|| Error("missing finish level data".into()))?;
            r.scene
                .borrow()
                .tables
                .get(&table)
                .ok_or_else(|| Error("missing finish level table".into()))?
                .cell_value(0, col, r.parameters)
        };
        let start = std::mem::take(&mut self.start);
        if start {
            let Some(enabled) = flag(4)? else {
                self.active = false;
                return Ok(false);
            };
            let enabled = enabled.boolean()?;
            if enabled {
                def.parts(true, p, game)?;
            }
            for m in &def.mounts {
                game.host
                    .mechanism_joint(m.handle, m.entity, enabled.then_some(m.joint), &r)?;
            }
            if enabled {
                self.phase = Phase::Watching;
            } else {
                for f in def.lift.into_iter().chain([def.departure]) {
                    game.host.mechanism_force(f, false, &r)?;
                }
                def.parts(false, p, game)?;
                self.phase = Phase::Restore;
                return Ok(true);
            }
        }
        let mut board_start = false;
        if matches!(self.phase, Phase::Watching)
            && self
                .wake
                .tick_player(start, def.wake_range, def.player, def.platform, p, game)?
                == Some(Trigger::Enter)
        {
            game.host.movement(
                Movement::Wake {
                    handle: r.global(def.wake_handle)?,
                    ball: r.global(def.platform_channel)?,
                },
                game.scene,
                game.parameters,
            )?;
            for f in def.lift {
                game.host.mechanism_force(f, true, &r)?;
            }
            self.phase = Phase::Boarding;
            board_start = true;
        }
        match self.phase {
            Phase::Boarding
                if self.boarding.tick_player(
                    board_start,
                    def.boarding_range,
                    def.player,
                    def.platform,
                    p,
                    game,
                )? == Some(Trigger::Enter) =>
            {
                game.host.mechanism_force(def.departure, true, &r)?;
                for dest in def.receivers {
                    if let Some(id) = p.read_with(dest, Value::object_id)? {
                        game.send_to(crate::Signal::LevelFinish, id);
                    }
                }
                let last = def.mounts.last().expect("balloon bridge joint");
                game.host
                    .mechanism_joint(last.handle, last.entity, None, &r)?;
                self.phase = Phase::CheckEnding;
            }
            Phase::CheckEnding => {
                self.phase = if flag(0)?
                    .map(|v| v.as_int())
                    .transpose()?
                    .is_some_and(|n| n >= 12)
                {
                    Phase::StartEnding
                } else {
                    Phase::Idle
                };
            }
            Phase::StartEnding => {
                self.movie.start(&def.ending, dt, p, game)?;
                self.phase = Phase::Departed;
            }
            Phase::Departed => {
                self.movie.advance(&def.ending, dt, p, game)?;
            }
            Phase::Restore => {
                {
                    let mut s = game.scene.borrow_mut();
                    for slot in [def.owner, def.ending.craft] {
                        let id = s.resolve(game.key, slot)?;
                        let hierarchy = s.descendants(id)?;
                        s.restore_initial(id)?;
                        for child in hierarchy {
                            s.restore_initial(child)?;
                        }
                    }
                }
                game.request(r.global(def.controller)?, false, false, false)?;
                self.phase = Phase::Idle;
            }
            _ => {}
        }
        self.active = !matches!(self.phase, Phase::Idle);
        Ok(self.active)
    }
}
