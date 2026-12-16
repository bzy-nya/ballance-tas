use super::proximity::{ContactPriority, ContactZone, DistanceRule, PlayerZone, Sensor};
use crate::{Result, host::Host, runtime::ActionHost};
use ballance_host::{assets::parameter::Value, scene::parameters::ParameterView};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub platform: u32,
    pub ball_position: u32,
    pub level_table: u32,
    pub gameplay_recipient: u32,
    pub sound_recipient: u32,
    pub center: u32,
    pub center_flame: u32,
    pub side_flames: [u32; 2],
    pub approach: DistanceRule,
    pub touch: DistanceRule,
    pub after_touch: DistanceRule,
}

#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Disabled,
    Armed,
    Reached,
}

#[derive(Clone, Default)]
pub(crate) struct CheckpointState {
    phase: Phase,
    zone: ContactZone,
    after_touch: Sensor,
}

impl CheckpointState {
    #[inline]
    pub(crate) fn sleep_frames(&self) -> u32 {
        match self.phase {
            Phase::Armed => self.zone.sleep_frames(),
            Phase::Reached => self.after_touch.sleep_frames(),
            Phase::Disabled => 0,
        }
    }

    #[inline]
    pub(crate) fn fast_forward_sleep(&mut self, skipped: u32) {
        match self.phase {
            Phase::Armed => self.zone.fast_forward(skipped),
            Phase::Reached => self.after_touch.fast_forward(skipped),
            Phase::Disabled => {}
        }
    }

    pub(crate) fn update(
        &mut self,
        def: &Checkpoint,
        enter: bool,
        params: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if enter {
            if !game.level().fixtures_enabled {
                self.phase = Phase::Disabled;
                game.flames(def.side_flames, false)?;
                game.flames([def.center_flame], false)?;
                return Ok(false);
            }
            self.phase = Phase::Armed;
            self.zone.near = false;
        }
        let mut touched = false;
        if let Phase::Armed = self.phase {
            let zone = PlayerZone {
                player: def.ball_position,
                approach: (def.platform, def.approach),
                contact: (def.center, def.touch),
                priority: ContactPriority::Touch,
            };
            let (edge, hit) = self.zone.sample(enter, zone, params, game)?;
            game.update_flames([def.center_flame], edge)?;
            touched = hit;
        }
        if touched {
            self.phase = Phase::Reached;
            game.flames([def.center_flame], false)?;
            game.trigger(
                crate::MechanismTrigger::CheckpointTouched,
                game.run.checkpoint_id(game.level().sector),
                [
                    params.read_with(def.gameplay_recipient, Value::object_id)?,
                    params.read_with(def.sound_recipient, Value::object_id)?,
                ],
            );
            game.flames(def.side_flames, true)?;
        }
        if let Phase::Reached = self.phase {
            let trigger = self.after_touch.tick_player(
                touched,
                def.after_touch,
                def.ball_position,
                def.platform,
                params,
                game,
            )?;
            game.update_flames(def.side_flames, trigger)?;
        }
        Ok(!matches!(self.phase, Phase::Disabled))
    }
}
