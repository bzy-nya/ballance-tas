#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Trigger {
    Inside = 1,
    Outside = 2,
    Enter = 4,
    Leave = 8,
}

impl Trigger {
    /// Resolve a condition against the compact set of exported trigger ports.
    pub fn port(self, enabled: u32) -> Option<usize> {
        let bit = self as u32;
        (enabled & bit != 0).then(|| (enabled & (bit - 1)).count_ones() as usize)
    }
}

#[derive(Clone, Copy, Debug)]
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
        assert_eq!(sample.trigger.port(12), Some(0));
        assert_eq!(sample.offset, [1., 0., 0.]);
        assert_eq!(check.delay, 1);
        let sample = check.sample([0., 0., 0.], [2., 100., 0.], config);
        assert_eq!(sample.trigger, Trigger::Leave);
        assert_eq!(sample.trigger.port(12), Some(1));
        check.sample([0., 0., 0.], [7., 100., 0.], config);
        assert!(!Proximity::new(0, check.delay, false).sampling_due());
    }
}
