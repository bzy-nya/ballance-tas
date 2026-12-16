use crate::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Trigger {
    Inside = 1,
    Outside = 2,
    Enter = 4,
    Leave = 8,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct DistanceRule {
    pub threshold: f32,
    pub axes: u32,
    pub squared: bool,
    pub min_distance: f32,
    pub max_distance: f32,
    pub min_delay: i32,
    pub max_delay: i32,
}

/// Point trigger used by checkpoints, collectibles, and mechanisms. The host
/// maintains the sampling countdown and last occupancy between calls.
#[derive(Clone, Copy, Debug)]
pub struct Proximity {
    previous: i32,
    pub delay: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct ProximitySample {
    pub distance: f32,
    pub offset: [f32; 3],
    pub inside: bool,
    pub trigger: Trigger,
}

impl Proximity {
    pub fn new(previous: i32, delay: i32, restart: bool) -> Self {
        Self {
            previous: if restart { 2 } else { previous },
            delay: delay.wrapping_sub(1),
        }
    }

    pub fn sampling_due(self) -> bool {
        self.delay <= 0
    }

    pub fn sample(&mut self, a: [f32; 3], b: [f32; 3], rule: DistanceRule) -> ProximitySample {
        // Preserve f32 accumulation order at the sampled boundary.
        let mut offset = [0.0; 3];
        let mut distance = 0.0;
        for axis in (0..3).rev() {
            if rule.axes & (1 << axis) != 0 {
                offset[axis] = b[axis] - a[axis];
                distance += offset[axis] * offset[axis];
            }
        }
        let (threshold, min, max) = if rule.squared {
            (
                rule.threshold * rule.threshold,
                rule.min_distance * rule.min_distance,
                rule.max_distance * rule.max_distance,
            )
        } else {
            distance = distance.powf(0.5);
            (rule.threshold, rule.min_distance, rule.max_distance)
        };
        self.delay = if distance < max {
            if distance > min {
                rule.min_delay.wrapping_add(
                    (f64::from(distance - min) / f64::from(max - min)
                        * f64::from(rule.max_delay.wrapping_sub(rule.min_delay)))
                        as i32,
                )
            } else {
                rule.min_delay
            }
        } else {
            rule.max_delay
        }
        .max(1);
        let inside = distance < threshold;
        let trigger = match (inside, self.previous) {
            (true, 0 | 2) => Trigger::Enter,
            (true, _) => Trigger::Inside,
            (false, 1 | 2) => Trigger::Leave,
            (false, _) => Trigger::Outside,
        };
        self.previous = i32::from(inside);
        ProximitySample {
            distance,
            offset,
            inside,
            trigger,
        }
    }
}

/// A short ray from a pickup to the level floor decides whether its shadow is visible.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FloorProbe {
    pub group: Vec<u8>,
    pub origin: [f32; 3],
    pub direction: [f32; 3],
    pub depth: f32,
}
impl FloorProbe {
    pub(crate) fn valid(&self) -> bool {
        self.depth.is_finite()
            && self.depth >= 0.0
            && self
                .origin
                .iter()
                .chain(&self.direction)
                .all(|v| v.is_finite())
    }
    pub(crate) fn hit(
        &self,
        scene: &ballance_host::scene::SceneContext,
        owner: u32,
        floors: Option<u32>,
    ) -> Result<bool> {
        use ballance_host::scene::{self, point, vector};
        let matrix = scene.matrix(owner)?;
        let origin = point(matrix, self.origin);
        let mut direction = vector(matrix, self.direction);
        let length = direction.iter().map(|v| v * v).sum::<f32>().sqrt();
        if length > 0. {
            direction.iter_mut().for_each(|v| *v /= length);
        }
        let objects = if let Some(group) = floors {
            scene.object(group)?.group.clone()
        } else {
            scene
                .objects()
                .filter(|o| {
                    [34, 40, 41]
                        .into_iter()
                        .any(|k| scene::value::is_child_class(o.class, k))
                })
                .map(|o| o.id)
                .collect()
        };
        Ok(scene
            .raycast(objects, origin, direction, self.depth, Some(owner), false)?
            .is_some())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Sensor {
    previous: i32,
    remaining: i32,
    cached_player: Option<u32>,
    cached_target: Option<u32>,
}

impl Default for Sensor {
    fn default() -> Self {
        Self {
            previous: 2,
            remaining: 1,
            cached_player: None,
            cached_target: None,
        }
    }
}

impl Sensor {
    pub(super) fn with_delay(remaining: i32) -> Self {
        Self {
            remaining,
            ..Default::default()
        }
    }

    #[inline]
    pub(crate) fn sleep_frames(&self) -> u32 {
        if self.remaining > 1 {
            (self.remaining - 1) as u32
        } else {
            0
        }
    }

    #[inline]
    pub(crate) fn fast_forward(&mut self, skipped: u32) {
        self.remaining = self.remaining.wrapping_sub(skipped as i32);
    }
    /// Sample the live player reference against an entity in this instance.
    pub(super) fn tick_player(
        &mut self,
        start: bool,
        rule: DistanceRule,
        player: u32,
        target: u32,
        parameters: &ballance_host::scene::parameters::ParameterView<'_>,
        game: &mut crate::runtime::ActionHost<'_, impl crate::host::Host>,
    ) -> Result<Option<Trigger>> {
        let mut cached_player = self.cached_player;
        let mut cached_target = self.cached_target;
        let result = self.tick(start, rule, || {
            let player_id = match cached_player {
                Some(id) => id,
                None => {
                    let id = parameters
                        .read_with(player, ballance_host::assets::parameter::Value::object_id)?
                        .ok_or_else(|| {
                            crate::Error("missing player reference for distance trigger".into())
                        })?;
                    cached_player = Some(id);
                    id
                }
            };
            let scene = game.scene.borrow();
            let target_id = match cached_target {
                Some(id) => id,
                None => {
                    let id = scene.resolve(game.key, target)?;
                    cached_target = Some(id);
                    id
                }
            };
            let position = |id| {
                scene.matrix(id).map(|m| {
                    let [x, y, z, _] = m[3];
                    [x, y, z]
                })
            };
            Ok((position(player_id)?, position(target_id)?))
        })?;
        self.cached_player = cached_player;
        self.cached_target = cached_target;
        game.stats.proximity_samples += u64::from(result.is_some());
        Ok(result)
    }

    pub(super) fn tick_objects(
        &mut self,
        start: bool,
        rule: DistanceRule,
        pair: [u32; 2],
        parameters: &ballance_host::scene::parameters::ParameterView<'_>,
        runtime: &ballance_host::host::RuntimeContext<'_>,
    ) -> Result<Option<Trigger>> {
        let mut cached_player = self.cached_player;
        let mut cached_target = self.cached_target;
        let result = self.tick(start, rule, || {
            let resolve = |slot: u32, cached: &mut Option<u32>| -> Result<u32> {
                if let Some(id) = *cached {
                    return Ok(id);
                }
                let id = parameters
                    .read_with(slot, ballance_host::assets::parameter::Value::object_id)?
                    .ok_or_else(|| crate::Error("missing distance sensor object".into()))?;
                *cached = Some(id);
                Ok(id)
            };
            let a = resolve(pair[0], &mut cached_player)?;
            let b = resolve(pair[1], &mut cached_target)?;
            Ok((
                runtime.object_position(a, false)?,
                runtime.object_position(b, false)?,
            ))
        })?;
        self.cached_player = cached_player;
        self.cached_target = cached_target;
        Ok(result)
    }

    pub(crate) fn tick(
        &mut self,
        start: bool,
        rule: DistanceRule,
        positions: impl FnOnce() -> Result<([f32; 3], [f32; 3])>,
    ) -> Result<Option<Trigger>> {
        if start {
            self.previous = 2;
        }
        let mut sample = Proximity::new(self.previous, self.remaining, false);
        self.remaining = sample.delay;
        if !sample.sampling_due() {
            return Ok(None);
        }
        let (a, b) = positions()?;
        let result = sample.sample(a, b, rule);
        self.remaining = sample.delay;
        self.previous = i32::from(result.inside);
        Ok(Some(result.trigger))
    }
}

/// Nested player triggers. The two sensors keep independent cooldowns even
/// when hidden or suspended. Only the armed sensors age while asleep.
#[derive(Clone, Default)]
pub(super) struct ContactZone {
    approach: Sensor,
    contact: Sensor,
    pub near: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ContactPriority {
    Approach,
    Touch,
}

pub(super) struct PlayerZone {
    pub player: u32,
    pub approach: (u32, DistanceRule),
    pub contact: (u32, DistanceRule),
    pub priority: ContactPriority,
}

impl ContactZone {
    pub fn sleep_frames(&self) -> u32 {
        if self.near {
            self.approach
                .sleep_frames()
                .min(self.contact.sleep_frames())
        } else {
            self.approach.sleep_frames()
        }
    }

    pub fn fast_forward(&mut self, frames: u32) {
        self.approach.fast_forward(frames);
        if self.near {
            self.contact.fast_forward(frames);
        }
    }

    /// Return the approach edge and contact independently. A checkpoint
    /// accepts an existing touch even on the frame the outer zone is left.
    pub fn sample(
        &mut self,
        start: bool,
        def: PlayerZone,
        p: &ballance_host::scene::parameters::ParameterView<'_>,
        game: &mut crate::runtime::ActionHost<'_, impl crate::host::Host>,
    ) -> Result<(Option<Trigger>, bool)> {
        let (target, rule) = def.contact;
        let touch_first = def.priority == ContactPriority::Touch;
        if touch_first
            && self.near
            && self
                .contact
                .tick_player(false, rule, def.player, target, p, game)?
                == Some(Trigger::Enter)
        {
            return Ok((None, true));
        }
        let edge = self.approach.tick_player(
            start,
            def.approach.1,
            def.player,
            def.approach.0,
            p,
            game,
        )?;
        let entered = edge == Some(Trigger::Enter);
        match edge {
            Some(Trigger::Enter) => self.near = true,
            Some(Trigger::Leave) => self.near = false,
            _ => {}
        }
        let touched = self.near
            && (entered || !touch_first)
            && self
                .contact
                .tick_player(entered, rule, def.player, target, p, game)?
                == Some(Trigger::Enter);
        Ok((edge, touched))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_triggers_obey_axes_threshold_and_sampling_interval() {
        let config = DistanceRule {
            threshold: 2.0,
            axes: 5,
            squared: true,
            min_distance: 2.0,
            max_distance: 5.0,
            min_delay: 1,
            max_delay: 5,
        };
        let mut check = Proximity::new(0, 1, true);
        let sample = check.sample([0., 0., 0.], [1., 100., 0.], config);
        assert_eq!(sample.trigger, Trigger::Enter);
        assert_eq!(sample.offset, [1., 0., 0.]);
        assert_eq!(check.delay, 1);
        let sample = check.sample([0., 0., 0.], [2., 100., 0.], config);
        assert_eq!(sample.trigger, Trigger::Leave);
        check.sample([0., 0., 0.], [7., 100., 0.], config);
        assert!(!Proximity::new(0, check.delay, false).sampling_due());
    }
}
