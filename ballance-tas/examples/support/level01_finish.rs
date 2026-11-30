use ballance_core::{
    observation::GameEvent, simulation::ExtraRewardMode, tas_support::FrameEventFlags,
};

#[derive(Default)]
pub(crate) struct Level01Finish {
    pub finish: Option<usize>,
    pub counter_stop: Option<usize>,
    settled: bool,
}

impl Level01Finish {
    #[allow(dead_code)]
    pub fn observe(
        &mut self,
        frame: usize,
        events: &[GameEvent],
        rewards: ExtraRewardMode,
    ) -> bool {
        for event in events {
            match event.name.as_str() {
                "OnLevelFinish" => {
                    self.finish.get_or_insert(frame);
                }
                "OnCounterInactive" if self.finish.is_some() => {
                    self.counter_stop.get_or_insert(frame);
                    // Timed reward pieces can still reach the ball after the clock stops.
                    self.settled = rewards == ExtraRewardMode::Instant;
                }
                "OnPreEndLevel" if self.counter_stop.is_some() => self.settled = true,
                "OnGameOver" => return true,
                _ => {}
            }
        }
        self.settled
    }

    #[allow(dead_code)]
    pub fn observe_flags(
        &mut self,
        frame: usize,
        flags: FrameEventFlags,
        rewards: ExtraRewardMode,
    ) -> bool {
        if flags.contains(FrameEventFlags::FINISH_REACHED) {
            self.finish.get_or_insert(frame);
        }
        if flags.contains(FrameEventFlags::COUNTER_INACTIVE) && self.finish.is_some() {
            self.counter_stop.get_or_insert(frame);
            self.settled = rewards == ExtraRewardMode::Instant;
        }
        if flags.contains(FrameEventFlags::PRE_END) && self.counter_stop.is_some() {
            self.settled = true;
        }
        if flags.contains(FrameEventFlags::GAME_OVER) {
            return true;
        }
        self.settled
    }

    pub fn score(&self, energy: i32, lives: i32) -> Option<i32> {
        self.settled.then(|| energy + 200 * lives + 100)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn callback(name: &str) -> [GameEvent; 1] {
        [GameEvent {
            name: name.into(),
            data: String::new(),
        }]
    }

    #[test]
    fn crossing_the_second_before_counter_stop_costs_a_point() {
        let mut result = Level01Finish::default();
        let mode = ExtraRewardMode::Instant;
        assert!(!result.observe(12, &callback("OnCounterInactive"), mode));
        assert!(!result.observe(20, &callback("OnLevelFinish"), mode));
        assert_eq!(result.score(3241, 7), None);
        assert!(!result.observe(21, &[], mode));
        assert!(result.observe(23, &callback("OnCounterInactive"), mode));
        assert_eq!((result.finish, result.counter_stop), (Some(20), Some(23)));
        assert_eq!(result.score(3240, 7), Some(4740));
    }

    #[test]
    fn timed_rewards_can_arrive_after_counter_stop() {
        let mut result = Level01Finish::default();
        let mode = ExtraRewardMode::Simulate;
        assert!(!result.observe(20, &callback("OnLevelFinish"), mode));
        assert!(!result.observe(23, &callback("OnCounterInactive"), mode));
        assert_eq!(result.score(3000, 7), None);
        assert!(result.observe(2662, &callback("OnPreEndLevel"), mode));
        assert_eq!(result.score(3240, 7), Some(4740));
    }
}
