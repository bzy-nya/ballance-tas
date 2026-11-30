use super::proximity::{DistanceRule, Sensor, Trigger};
use crate::{Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::parameter::Value,
    scene::{parameters::ParameterView},
};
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
    Armed {
        near: bool,
    },
    Reached,
}

#[derive(Clone, Default)]
pub(crate) struct CheckpointState {
    phase: Phase,
    approach: Sensor,
    touch: Sensor,
    after_touch: Sensor,
}

impl CheckpointState {
    #[inline]
    pub(crate) fn sleep_frames(&self) -> u32 {
        match self.phase {
            Phase::Armed { near: false } => self.approach.sleep_frames(),
            Phase::Armed { near: true } => self
                .approach
                .sleep_frames()
                .min(self.touch.sleep_frames()),
            Phase::Reached => self.after_touch.sleep_frames(),
            Phase::Disabled => 0,
        }
    }

    #[inline]
    pub(crate) fn fast_forward_sleep(&mut self, skipped: u32) {
        match self.phase {
            Phase::Armed { near: false } => self.approach.fast_forward(skipped),
            Phase::Armed { near: true } => {
                self.approach.fast_forward(skipped);
                self.touch.fast_forward(skipped);
            }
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
            if !game.flames_enabled(params, def.level_table)? {
                self.phase = Phase::Disabled;
                game.flames(def.side_flames, false)?;
                game.flames([def.center_flame], false)?;
                return Ok(false);
            }
            self.phase = Phase::Armed { near: false };
        }
        let mut touched = false;
        if let Phase::Armed { mut near } = self.phase {
            if near {
                touched = matches!(
                    self.touch.tick_player(
                        false,
                        def.touch,
                        def.ball_position,
                        def.center,
                        params,
                        game
                    )?,
                    Some(Trigger::Enter)
                );
            }
            // A touch wins over leaving the approach area on the same input.
            if !touched {
                match self.approach.tick_player(
                    enter,
                    def.approach,
                    def.ball_position,
                    def.platform,
                    params,
                    game,
                )? {
                    Some(Trigger::Enter) => {
                        near = true;
                        touched = matches!(
                            self.touch.tick_player(
                                true,
                                def.touch,
                                def.ball_position,
                                def.center,
                                params,
                                game
                            )?,
                            Some(Trigger::Enter)
                        );
                        game.flames([def.center_flame], true)?;
                    }
                    Some(Trigger::Leave) => {
                        near = false;
                        game.flames([def.center_flame], false)?;
                    }
                    _ => {}
                }
                self.phase = Phase::Armed { near };
            }
        }
        if touched {
            self.phase = Phase::Reached;
            game.flames([def.center_flame], false)?;
            let _ = game.scene.borrow().resolve(game.key, def.platform)?;
            for destination in [def.gameplay_recipient, def.sound_recipient] {
                if let Some(id) = params.read_with(destination, Value::object_id)? {
                    game.send_to(crate::Signal::CheckpointReached, id);
                }
            }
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
