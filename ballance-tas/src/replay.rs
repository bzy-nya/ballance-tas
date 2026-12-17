//! Frame pacing, headless bootstrap, and level-finish settlement helpers.

use std::ops::ControlFlow;
use std::path::Path;
use std::time::{Duration, Instant};

use ballance_core::{
    Error, Result, Simulation, SimulationConfig,
    input::InputFrame,
    observation::GameEvent,
    resources::ResourcePack,
    runtime::GameplayRuntime,
    simulation::ExtraRewardMode,
    tas_support::{
        BmlCompatibility, BmlVersion, FrameEventFlags, PlayMinionMode, ReplayFixes, advance_to_tas_start,
    },
};

use crate::{compat::player_hotfix, environment};

/// Default per-life bonus from `Gameplay.nmo` (`Energy.LifeBonus`).
pub const DEFAULT_LIFE_BONUS: i32 = 200;

/// Per-level completion bonus from `Levelinit.nmo` (`AllLevel.LevelBonus`),
/// which equals `level * 100` for stock Levels 1–13.
pub const fn stock_level_bonus(level: u8) -> i32 {
    level as i32 * 100
}

/// Native timing markers. Only LevelProgress.result determines settlement.
/// A game-over terminates the worker without generating a result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FinishFrames {
    pub finish: Option<usize>,
    pub counter_stop: Option<usize>,
}

impl FinishFrames {
    pub fn record_flags(&mut self, frame: usize, flags: FrameEventFlags) -> bool {
        if flags.contains(FrameEventFlags::FINISH_REACHED) {
            self.finish.get_or_insert(frame);
        }
        if flags.contains(FrameEventFlags::COUNTER_INACTIVE) && self.finish.is_some() {
            self.counter_stop.get_or_insert(frame);
        }
        flags.contains(FrameEventFlags::GAME_OVER)
    }

    pub fn record(&mut self, frame: usize, events: &[GameEvent]) -> bool {
        for event in events {
            match event.name.as_str() {
                "OnLevelFinish" => {
                    self.finish.get_or_insert(frame);
                }
                "OnCounterInactive" if self.finish.is_some() => {
                    self.counter_stop.get_or_insert(frame);
                }
                "OnGameOver" => return true,
                _ => {}
            }
        }
        false
    }
}

/// Compatibility fallback for a legacy graph with no native LevelResult.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LevelFinish {
    pub finish: Option<usize>,
    pub counter_stop: Option<usize>,
    level_bonus: i32,
    life_bonus: i32,
    settled: bool,
}

impl LevelFinish {
    /// Construct a finish state machine using stock bonuses for `level` (1..=13).
    pub const fn for_level(level: u8) -> Self {
        Self::with_bonuses(stock_level_bonus(level), DEFAULT_LIFE_BONUS)
    }

    /// Construct a finish state machine with explicit `AllLevel.LevelBonus` and `Energy.LifeBonus`.
    pub const fn with_bonuses(level_bonus: i32, life_bonus: i32) -> Self {
        Self {
            finish: None,
            counter_stop: None,
            level_bonus,
            life_bonus,
            settled: false,
        }
    }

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
        self.settled
            .then(|| energy + self.life_bonus * lives + self.level_bonus)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pacing {
    /// Pace to the sum of input durations. No dropped ticks when behind.
    RealTime,
    /// Execute the same ticks and input durations without waiting.
    Unlimited,
}

#[derive(Debug, Clone)]
pub struct ReplayReport {
    pub processed_frames: u64,
    pub simulation_ms: f64,
    pub host_elapsed: Duration,
    pub interrupted: bool,
}

/// Caller-side real-time or unthrottled playback of the shared simulation.
/// Startup frames, plugin selection and movie decoding remain explicit.
pub fn play<H: ballance_core::simulation::SimulationHooks>(
    simulation: &mut Simulation<H>,
    inputs: impl IntoIterator<Item = InputFrame>,
    pacing: Pacing,
    mut sink: impl FnMut(&ballance_core::observation::Observation) -> ControlFlow<()>,
) -> Result<ReplayReport> {
    let start = Instant::now();
    let mut report = ReplayReport {
        processed_frames: 0,
        simulation_ms: 0.0,
        host_elapsed: Duration::ZERO,
        interrupted: false,
    };
    for input in inputs {
        let next_ms = report.simulation_ms + f64::from(input.delta.millis());
        let target = Duration::try_from_secs_f64(next_ms / 1000.0)
            .map_err(|_| Error("replay duration exceeds host clock range".into()))?;
        let control = sink(simulation.step(&input)?);
        report.processed_frames += 1;
        report.simulation_ms = next_ms;
        if control.is_break() {
            report.interrupted = true;
            break;
        }
        if pacing == Pacing::RealTime {
            // Relative elapsed arithmetic avoids Instant overflow and does
            // not accumulate the scheduler's oversleep from each tick.
            if let Some(wait) = target.checked_sub(start.elapsed()) {
                std::thread::sleep(wait);
            }
        }
    }
    report.host_elapsed = start.elapsed();
    Ok(report)
}

/// Startup ticks for a headless player. The clock starts when the first tick is
/// requested, so loading resources does not become part of the first delta.
pub fn startup_inputs() -> impl Iterator<Item = InputFrame> {
    let mut previous = None;
    std::iter::from_fn(move || {
        let now = Instant::now();
        let elapsed = previous
            .replace(now)
            .map_or(Duration::ZERO, |last| now - last);
        Some(ballance_core::tas_support::startup_input(elapsed))
    })
}

/// Construct a headless `Simulation<BmlCompatibility>` from already-loaded
/// assets and advance it through the startup sequence to the TAS anchor.
pub fn bootstrap_headless_loaded(
    assets: ResourcePack,
    config: SimulationConfig,
    level: u8,
    runtime: GameplayRuntime,
    play_minion: PlayMinionMode,
) -> Result<(Simulation<BmlCompatibility>, u64)> {
    bootstrap_headless_loaded_with_bml(
        assets,
        config,
        level,
        runtime,
        play_minion,
        BmlVersion::from_env()?,
    )
}

/// Same bootstrap with a per-simulation BML+ release. This bypasses
/// BALLANCE_BML_VERSION, so two versions can safely share one process.
pub fn bootstrap_headless_loaded_with_bml(
    assets: ResourcePack,
    config: SimulationConfig,
    level: u8,
    runtime: GameplayRuntime,
    play_minion: PlayMinionMode,
    version: BmlVersion,
) -> Result<(Simulation<BmlCompatibility>, u64)> {
    bootstrap_headless_loaded_with_fixes(
        assets,
        config,
        level,
        runtime,
        play_minion,
        version,
        version.fixes_from_env(runtime)?,
    )
}

/// Construct an independent session without reading process-wide compatibility settings.
pub fn bootstrap_headless_loaded_with_fixes(
    assets: ResourcePack,
    config: SimulationConfig,
    level: u8,
    runtime: GameplayRuntime,
    play_minion: PlayMinionMode,
    version: BmlVersion,
    fixes: ReplayFixes,
) -> Result<(Simulation<BmlCompatibility>, u64)> {
    let hooks = BmlCompatibility::with_tas_startup(version, level)?
        .with_replay_fixes(fixes)
        .with_play_minion_mode(play_minion)
        .with_gameplay_runtime(runtime)?;
    let mut simulation = Simulation::with_hooks(assets, config, hooks)?;
    let startup_frames =
        advance_to_tas_start(&mut simulation, startup_inputs().take(100_000), |_| {})?;
    Ok((simulation, startup_frames))
}

/// Load a level for headless execution, optionally skip the opening intro,
/// build a `Simulation<BmlCompatibility>`, and advance it to the TAS anchor.
pub fn bootstrap_headless(
    assets: &Path,
    level: u8,
    runtime: GameplayRuntime,
    rewards: ExtraRewardMode,
    play_minion: PlayMinionMode,
    skip_opening: bool,
) -> Result<(Simulation<BmlCompatibility>, u64)> {
    bootstrap_headless_with_bml(
        assets,
        level,
        runtime,
        rewards,
        play_minion,
        skip_opening,
        BmlVersion::from_env()?,
    )
}

/// Load the level and build a replay for an explicit BML+ version.
pub fn bootstrap_headless_with_bml(
    assets: &Path,
    level: u8,
    runtime: GameplayRuntime,
    rewards: ExtraRewardMode,
    play_minion: PlayMinionMode,
    skip_opening: bool,
    version: BmlVersion,
) -> Result<(Simulation<BmlCompatibility>, u64)> {
    let (mut pack, mut config) =
        environment::load_for_headless_runtime(assets, b"..", level, runtime)?;
    config.extra_rewards = rewards;
    if skip_opening {
        player_hotfix::skip_opening(&mut pack)?;
    }
    bootstrap_headless_loaded_with_bml(pack, config, level, runtime, play_minion, version)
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
        let mut result = LevelFinish::for_level(1);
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
        let mut result = LevelFinish::for_level(1);
        let mode = ExtraRewardMode::Simulate;
        assert!(!result.observe(20, &callback("OnLevelFinish"), mode));
        assert!(!result.observe(23, &callback("OnCounterInactive"), mode));
        assert_eq!(result.score(3000, 7), None);
        assert!(result.observe(2662, &callback("OnPreEndLevel"), mode));
        assert_eq!(result.score(3240, 7), Some(4740));
    }

    #[test]
    fn stock_and_custom_level_bonuses_scale_score() {
        let mut level12 = LevelFinish::for_level(12);
        assert!(level12.observe_flags(
            100,
            FrameEventFlags::FINISH_REACHED.union(FrameEventFlags::COUNTER_INACTIVE),
            ExtraRewardMode::Instant,
        ));
        assert_eq!(level12.score(3000, 5), Some(3000 + 200 * 5 + 1200));

        let mut custom = LevelFinish::with_bonuses(1500, 250);
        assert!(custom.observe_flags(
            50,
            FrameEventFlags::FINISH_REACHED.union(FrameEventFlags::COUNTER_INACTIVE),
            ExtraRewardMode::Instant,
        ));
        assert_eq!(custom.score(1000, 4), Some(1000 + 250 * 4 + 1500));
    }
}
