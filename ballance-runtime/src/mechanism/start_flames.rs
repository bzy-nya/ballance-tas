use super::proximity::{DistanceRule, Sensor};
use crate::{Result, host::Host, runtime::ActionHost};
use ballance_host::{assets::parameter::Value, scene::parameters::ParameterView};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StartFlames {
    pub level_table: u32,
    pub ball_position: u32,
    pub platform: u32,
    pub texture_name: Vec<u8>,
    pub texture: u32,
    pub flames: [u32; 4],
    pub approach: DistanceRule,
}

impl StartFlames {
    pub(crate) fn update(
        &self,
        sensor: &mut Sensor,
        enter: bool,
        params: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if enter {
            if !game.flames_enabled(params, self.level_table)? {
                return Ok(false);
            }
            let texture = game.scene.borrow().find_global(&self.texture_name, 31);
            let kind = params.read_with(self.texture, |v| Ok(v.guid))?;
            params.write(self.texture, Value::object(kind, texture))?;
        }
        let trigger = sensor.tick_player(
            enter,
            self.approach,
            self.ball_position,
            self.platform,
            params,
            game,
        )?;
        game.update_flames(self.flames, trigger)?;
        Ok(true)
    }
}
