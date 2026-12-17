//! Ballance score, life and clock rules.

pub fn deadline_reached(elapsed_ms: f32, deadline_ms: f32) -> bool {
    // The energy counter deducts on the first sample past the deadline.
    // At 250 Hz, for example, 500 ms is still before the first periodic
    // deduction. It appears on the following 504 ms sample.
    elapsed_ms > deadline_ms
}

/// Deadlines are advanced at most once per input, even on an unusually long
/// frame. The old running flag applies to this sample, the new one to the next.
#[derive(Clone, Default)]
pub(crate) struct ScoreClock {
    pub timer: ballance_host::scene::timing::Clock,
    interval_ms: f32,
    deadline_ms: f32,
}

impl ScoreClock {
    pub fn start(&mut self, interval_ms: f32) {
        self.timer = Default::default();
        self.interval_ms = interval_ms;
        self.deadline_ms = 0.;
    }

    pub fn tick(&mut self, dt: f32, started: bool, running: Option<bool>) -> bool {
        let elapsed = self.timer.sample(dt);
        if let Some(next) = running.or(started.then_some(false)) {
            self.timer.running = next;
        }
        if !deadline_reached(elapsed, self.deadline_ms) {
            return false;
        }
        self.deadline_ms += self.interval_ms;
        true
    }
}

use crate::{
    FrameInput, Result,
    host::{Host, LevelEvent},
    runtime::ActionHost,
};

pub(super) enum ScoreEffect {
    Start,
    AddIcon,
    RemoveIcon,
    Edge,
    Flash(f32, bool),
    Display(i32),
}

#[derive(Clone, Default)]
pub(super) struct EnergyState {
    pub active: bool,
    starting: bool,
    listening: bool,
    clock_running: Option<bool>,
    counter_event: Option<LevelEvent>,
    extra: bool,
    subtract: bool,
    ball_off: bool,
    points_flash: bool,
    lose_after: Option<f32>,
}

impl EnergyState {
    fn take_clock_command(&mut self) -> Option<bool> {
        let pending = self.clock_running.take();
        match self.counter_event {
            // Escape on the first controllable tick also triggers Counter
            // active. TT_Timer processes the stop first and then consumes the
            // pending start on the following tick. The host event is immediate.
            Some(LevelEvent::CounterActive) if pending == Some(false) => {
                self.clock_running = Some(true);
                Some(false)
            }
            Some(LevelEvent::CounterActive) => Some(true),
            Some(LevelEvent::CounterInactive) => Some(false),
            _ => pending,
        }
    }

    pub fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self {
                starting: true,
                ..Self::default()
            };
        }
        self.active = active;
    }
    pub fn receive(&mut self, signal: crate::Signal) -> bool {
        if !self.listening {
            return false;
        }
        use crate::Signal;
        match signal {
            Signal::LifeUp => self.extra = true,
            Signal::SubLife => self.subtract = true,
            Signal::BallOff => self.ball_off = true,
            Signal::Extrapoint => self.points_flash = true,
            Signal::PauseLevel => self.clock_running = Some(false),
            Signal::UnpauseLevel => self.clock_running = Some(true),
            Signal::CounterInactive => self.counter_event = Some(LevelEvent::CounterInactive),
            Signal::CounterActive => self.counter_event = Some(LevelEvent::CounterActive),
            _ => return false,
        }
        true
    }
}

impl EnergyState {
    pub fn advance<R: Host>(
        &mut self,
        input: &dyn FrameInput,
        game: &mut ActionHost<'_, R>,
        mut emit: impl FnMut(&mut ActionHost<'_, R>, ScoreEffect) -> Result<()>,
    ) -> Result<bool> {
        let started = std::mem::take(&mut self.starting);
        if started {
            game.run.clock.start(game.level().score_interval_ms);
            emit(game, ScoreEffect::Start)?;
            let lives = game.level().lives;
            for _ in 0..lives {
                emit(game, ScoreEffect::AddIcon)?;
            }
            emit(game, ScoreEffect::Edge)?;
            self.listening = true;
        }
        if std::mem::take(&mut self.extra) {
            game.update_level(crate::LevelProgress::grant_life);
            game.stats.energy_life_grants += 1;
            emit(game, ScoreEffect::AddIcon)?;
            emit(game, ScoreEffect::Edge)?;
        }
        if std::mem::take(&mut self.ball_off) {
            self.lose_after = Some(0.);
        }
        if let Some(elapsed) = &mut self.lose_after {
            *elapsed += input.delta_millis();
            if *elapsed >= 2000. {
                self.subtract = true;
                self.lose_after = None;
            }
        }
        if std::mem::take(&mut self.subtract) && game.level().lives >= 0 {
            game.stats.energy_life_losses += 1;
            emit(game, ScoreEffect::RemoveIcon)?;
            emit(game, ScoreEffect::Edge)?;
        }
        let trigger = std::mem::take(&mut self.points_flash);
        emit(game, ScoreEffect::Flash(input.delta_millis(), trigger))?;
        let clock_running = self.take_clock_command();
        if let Some(event) = self.counter_event.take() {
            if matches!(event, LevelEvent::CounterInactive) {
                game.run.counter_stopped(game.reward_mode());
            }
            game.host.level_event(event, &game.context())?;
        }
        let hud_sample = {
            // The very first text sample follows the initial deduction.
            // Subsequent updates display the score at the start of this tick.
            let before = game.level().score;
            let deduct =
                game.run
                    .clock
                    .tick(input.delta_millis(), started, clock_running);
            game.stats.energy_frames += 1;
            game.stats.energy_polls += 1;
            game.stats.delay_polls += 1;
            if deduct && before != 0 {
                game.update_level(|level| level.add_points(-1));
                game.stats.energy_deductions += 1;
            }
            if started { game.level().score } else { before }
        };
        emit(game, ScoreEffect::Display(hud_sample))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_score_boundaries_do_not_deduct_until_the_next_tick() {
        let mut score = ScoreClock::default();
        score.start(500.);
        assert!(score.tick(4., true, Some(true)));
        for n in 2..=251 {
            assert_eq!(score.tick(4., false, None), n == 126 || n == 251, "{n}");
        }
    }

    #[test]
    fn score_samples_before_pause_and_deducts_at_most_once_per_tick() {
        let mut score = ScoreClock::default();
        score.start(1000.);
        assert!(score.tick(4., true, None));
        assert!(!score.timer.running);
        assert!(!score.tick(4., false, Some(true)));
        assert_eq!(score.timer.elapsed_ms, 4.);
        assert!(!score.tick(996., false, Some(false)));
        assert_eq!(score.timer.elapsed_ms, 1000.);
        assert!(score.tick(4., false, Some(true)));
        assert!(score.tick(2010., false, None));
        assert!(score.tick(4., false, None));
        assert!(!score.tick(4., false, None));
    }
}

#[cfg(test)]
mod counter_tests {
    use super::{LevelEvent, EnergyState};
    use crate::Signal;

    #[test]
    fn pausing_on_wakeup_defers_only_the_countdown_start() {
        for messages in [
            [Signal::PauseLevel, Signal::CounterActive],
            [Signal::CounterActive, Signal::PauseLevel],
        ] {
            let mut score = EnergyState {
                listening: true,
                ..Default::default()
            };
            for message in messages {
                assert!(score.receive(message));
            }
            assert_eq!(score.take_clock_command(), Some(false));
            assert!(matches!(
                score.counter_event.take(),
                Some(LevelEvent::CounterActive)
            ));
            assert_eq!(score.take_clock_command(), Some(true));
            assert_eq!(score.take_clock_command(), None);
        }
    }
}
