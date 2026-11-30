//! The suspension bridge releases its end hinge when a stone ball crosses it.
use super::{
    moving_fixture::MovingFixture,
    proximity::{DistanceRule, Sensor, Trigger},
};
use ballance_host::{
    Error, Result,
    assets::{parameter::Value, scene::SceneResource},
    host::RuntimeContext,
    scene::{media::WaveTimeline, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Breakaway {
    pub ball: u32,
    pub center: u32,
    pub distance: DistanceRule,
    pub level: u32,
    pub ball_kind: u32,
    pub required_name: u32,
    pub crack_sound: u32,
}

impl Breakaway {
    pub(super) fn valid(&self, fixture: &MovingFixture, scene: &SceneResource) -> bool {
        !fixture.mounts.is_empty()
            && [
                self.ball,
                self.center,
                self.level,
                self.ball_kind,
                self.required_name,
                self.crack_sound,
            ]
            .into_iter()
            .all(|id| scene.parameters.entries.contains_key(&id))
    }

    pub(super) fn crossed(
        &self,
        sensor: &mut Sensor,
        start: bool,
        params: &mut ParameterView<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<bool> {
        let sensed =
            sensor.tick_objects(start, self.distance, [self.ball, self.center], params, r)?;
        if !matches!(sensed, Some(Trigger::Enter)) {
            return Ok(false);
        }
        let scene = r.scene.borrow();
        let table = params
            .read_with(self.level, Value::object_id)?
            .and_then(|id| scene.tables.get(&id))
            .ok_or_else(|| Error("missing level table for bridge".into()))?;
        let Some(value) = table.cell_value(0, 1, r.parameters)? else {
            return Ok(false);
        };
        let ball = value.object_id()?;
        params.write(self.ball_kind, value)?;
        let Some(ball) = ball else { return Ok(false) };
        let name = &scene.object(ball)?.name;
        params.read_with(self.required_name, |v| Ok(v.string()? == name))
    }

    pub(super) fn play(
        &self,
        params: &ParameterView<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<Option<u32>> {
        let Some(id) = params.read_with(self.crack_sound, Value::object_id)? else {
            return Ok(None);
        };
        let mut scene = r.scene.borrow_mut();
        let Some((sound, timeline, audible)) = scene.wave_transport(id) else {
            return Ok(None);
        };
        *timeline = WaveTimeline {
            playing: sound.duration_ms > 0.,
            ..Default::default()
        };
        if audible {
            sound.set_timeline(*timeline);
        }
        Ok(Some(id))
    }
}
