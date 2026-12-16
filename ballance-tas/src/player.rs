//! Advance TAS recordings using host time for pacing and the recording's own
//! durations for simulation. Seeking replays inputs from the startup anchor.
use crate::tas::{KeyBindings, KeyboardSemantics, Recording};
use ballance_core::{
    Error, Result, Simulation, SimulationConfig,
    input::{InputFrame, InputState},
    observation::Observation,
    physics::DeltaTime,
    resources::{ResourcePack, player_hotfix},
    runtime::GameplayRuntime,
    tas_support::{BmlCompatibility, sr_timer::SrTimerVersion, startup_input},
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct FrameClock {
    credit_ms: f64,
}

impl FrameClock {
    pub fn clear(&mut self) {
        self.credit_ms = 0.;
    }

    pub fn accumulate(&mut self, host_ms: f64, speed: f64) {
        if host_ms.is_finite() && speed.is_finite() && host_ms >= 0. && speed >= 0. {
            self.credit_ms += host_ms.min(250.) * speed;
        }
    }

    pub fn consume(&mut self, delta_ms: f32) -> bool {
        let delta = f64::from(delta_ms);
        if delta > self.credit_ms {
            return false;
        }
        self.credit_ms -= delta;
        true
    }
}

pub struct Player {
    pub pack: ResourcePack,
    pub simulation: Option<Simulation<BmlCompatibility>>,
    pub movie: Option<Recording>,
    pub level: u8,
    /// Number of recording inputs completed after the startup anchor.
    pub cursor: usize,
    pub startup_frames: usize,
    pub starting: bool,
    pub playing: bool,
    pub speed: f64,
    pub error: Option<String>,
    pub seek_target: Option<usize>,
    config: SimulationConfig,
    #[cfg(feature = "gui")]
    pub generation: u64,
    #[cfg(feature = "gui")]
    #[doc(hidden)]
    pub skip_test_startup: bool,
    gameplay_runtime: GameplayRuntime,
    replay_pack: Option<ResourcePack>,
    startup_deltas: Vec<DeltaTime>,
    clock: FrameClock,
    pending_steps: usize,
}

#[cfg(feature = "gui")]
pub struct Step<'a> {
    pub completed_input: Option<usize>,
    pub simulation: &'a Simulation<BmlCompatibility>,
    pub delta_ms: f32,
    pub audible: bool,
    pub elapsed: Duration,
}

impl Player {
    pub fn new(pack: ResourcePack, config: SimulationConfig) -> Self {
        Self {
            pack,
            config,
            #[cfg(feature = "gui")]
            generation: 0,
            #[cfg(feature = "gui")]
            skip_test_startup: false,
            #[cfg(feature = "virtools")]
            gameplay_runtime: GameplayRuntime::Virtools,
            #[cfg(not(feature = "virtools"))]
            gameplay_runtime: GameplayRuntime::Rules,
            replay_pack: None,
            simulation: None,
            movie: None,
            level: 1,
            cursor: 0,
            startup_frames: 0,
            startup_deltas: Vec::new(),
            starting: false,
            playing: false,
            speed: 1.,
            error: None,
            seek_target: None,
            clock: FrameClock::default(),
            pending_steps: 0,
        }
    }

    pub fn with_gameplay_runtime(mut self, runtime: GameplayRuntime) -> Self {
        self.gameplay_runtime = runtime;
        self
    }

    /// Prepare the replay-specific startup graphs without modifying the original pack.
    pub fn with_replay_skip_opening(mut self) -> Result<Self> {
        self.replay_pack = Some(Self::prepare_replay_pack(self.pack.clone())?);
        Ok(self)
    }

    pub fn prepare_replay_pack(mut pack: ResourcePack) -> Result<ResourcePack> {
        player_hotfix::skip_opening(&mut pack)?;
        Ok(pack)
    }

    pub fn restart(&mut self, play: bool) -> Result<()> {
        #[cfg(feature = "gui")]
        {
            self.generation += 1;
        }
        let version = SrTimerVersion::from_env()?;
        let hooks = BmlCompatibility::with_tas_startup(version, self.level)?
            .with_replay_fixes(version.fixes_from_env(self.gameplay_runtime)?)
            .with_gameplay_runtime(self.gameplay_runtime)?;
        #[cfg(feature = "gui")]
        let hooks = hooks.with_physics_timing();
        let pack = self.replay_pack.as_ref().unwrap_or(&self.pack);
        self.simulation = Some(Simulation::with_hooks(
            pack.clone(),
            self.config.clone(),
            hooks,
        )?);
        self.cursor = 0;
        self.startup_frames = 0;
        self.starting = true;
        #[cfg(feature = "gui")]
        if self.skip_test_startup {
            self.starting = false;
        }
        self.pause();
        self.playing = play;
        self.error = None;
        Ok(())
    }

    pub fn stop(&mut self) {
        #[cfg(feature = "gui")]
        {
            self.generation += 1;
        }
        self.pause();
        self.simulation = None;
        self.startup_deltas.clear();
        self.starting = false;
        self.cursor = 0;
        self.error = None;
    }

    pub fn pause(&mut self) {
        self.playing = false;
        self.seek_target = None;
        self.pending_steps = 0;
        self.clock.clear();
    }

    pub fn step_once(&mut self) -> Result<()> {
        if self.simulation.is_none() || self.error.is_some() {
            self.restart(false)?;
        }
        self.pause();
        self.pending_steps = 1;
        Ok(())
    }

    #[cfg(feature = "gui")]
    pub fn queue_step(&mut self) -> Result<()> {
        let waiting = self.pending_steps;
        self.step_once()?;
        self.pending_steps = waiting.saturating_add(1);
        Ok(())
    }

    #[cfg(feature = "gui")]
    pub fn stepping(&self) -> bool {
        self.pending_steps != 0
    }

    pub fn seek(&mut self, target: usize) -> Result<()> {
        let movie = self
            .movie
            .as_ref()
            .ok_or_else(|| Error("Open a TAS recording first".into()))?;
        let target = target.min(movie.frames().len());
        if self.simulation.is_none() || target < self.cursor || self.error.is_some() {
            self.restart(false)?;
        }
        self.pause();
        self.seek_target = Some(target);
        Ok(())
    }

    pub fn observation(&self) -> Option<&Observation> {
        self.simulation.as_ref().and_then(Simulation::observation)
    }

    pub fn has_simulation(&self) -> bool {
        self.simulation.is_some()
    }

    pub fn ended(&self) -> bool {
        self.movie
            .as_ref()
            .is_some_and(|movie| self.cursor >= movie.frames().len())
    }

    pub fn needs_update(&self) -> bool {
        self.error.is_none()
            && self.simulation.is_some()
            && (self.playing
                || self.starting
                || self.seek_target.is_some()
                || self.pending_steps > 0)
    }

    #[cfg(feature = "gui")]
    pub fn replay_wait(&self) -> Option<Duration> {
        if !self.needs_update() {
            return None;
        }
        if self.starting || self.seek_target.is_some() || self.pending_steps != 0 || self.ended() {
            return Some(Duration::ZERO);
        }
        let input = self.input_at_cursor()?;
        let until_due_ms =
            (f64::from(input.delta.millis()) - self.clock.credit_ms).max(0.) / self.speed;
        Duration::try_from_secs_f64(until_due_ms / 1000.).ok()
    }

    #[cfg(feature = "gui")]
    pub fn pending_ms(&self) -> f64 {
        self.clock.credit_ms
    }

    pub fn update(&mut self, host_ms: f64, _manual: &InputState, budget: Duration) {
        let mut host_delta = Duration::try_from_secs_f64(host_ms / 1000.)
            .ok()
            .filter(|dt| !dt.is_zero())
            .map(|elapsed| startup_input(elapsed).delta);
        self.advance(
            host_ms,
            budget,
            || host_delta.take(),
            #[cfg(feature = "gui")]
            None::<fn(Step<'_>)>,
        );
    }

    pub fn advance(
        &mut self,
        host_ms: f64,
        budget: Duration,
        mut startup_delta: impl FnMut() -> Option<DeltaTime>,
        #[cfg(feature = "gui")] mut on_step: Option<impl FnMut(Step<'_>)>,
    ) {
        if !self.needs_update() {
            return;
        }
        if self.playing && !self.starting && self.seek_target.is_none() {
            self.clock.accumulate(host_ms, self.speed);
        }
        let begin = Instant::now();

        for _ in 0..512 {
            if begin.elapsed() >= budget {
                break;
            }
            let (input, cursor) = if self.starting {
                if self.startup_frames >= 20_000 {
                    self.fail("Startup did not reach the TAS anchor after 20000 frames".into());
                    break;
                }
                let delta = match self.startup_deltas.get(self.startup_frames) {
                    Some(&delta) => delta,
                    None => {
                        let Some(delta) = startup_delta() else {
                            break;
                        };
                        self.startup_deltas.push(delta);
                        delta
                    }
                };
                (
                    InputFrame {
                        delta,
                        state: Default::default(),
                    },
                    None,
                )
            } else {
                if self.seek_target.is_some_and(|target| self.cursor >= target) {
                    self.seek_target = None;
                    self.clock.clear();
                }
                let Some(input) = self.input_at_cursor() else {
                    self.pause();
                    break;
                };
                if self.seek_target.is_none()
                    && self.pending_steps == 0
                    && (!self.playing || !self.clock.consume(input.delta.millis()))
                {
                    break;
                }
                (input, Some(self.cursor + 1))
            };

            let sim = self.simulation.as_mut().unwrap();
            #[cfg(feature = "gui")]
            let step_started = on_step.is_some().then(Instant::now);
            if let Err(error) = sim.step(&input) {
                let error = if self.starting {
                    format!("Startup frame {}: {error}", self.startup_frames)
                } else {
                    format!("Input frame {}: {error}", self.cursor)
                };
                self.fail(error);
                break;
            }
            #[cfg(feature = "gui")]
            if let Some((on_step, started)) = on_step.as_mut().zip(step_started) {
                on_step(Step {
                    completed_input: cursor,
                    simulation: sim,
                    delta_ms: input.delta.millis(),
                    audible: cursor.is_some() && self.playing && self.seek_target.is_none(),
                    elapsed: started.elapsed(),
                });
            }
            if let Some(cursor) = cursor {
                self.cursor = cursor;
                self.pending_steps = self.pending_steps.saturating_sub(1);
            } else {
                self.startup_frames += 1;
                self.starting = !sim.hooks().ready();
            }
        }
    }

    fn input_at_cursor(&self) -> Option<InputFrame> {
        self.movie.as_ref()?.input_frame(
            self.cursor,
            KeyBindings::default(),
            KeyboardSemantics::LegacyHeldOnly,
        )
    }

    pub fn fail(&mut self, error: String) {
        self.pause();
        self.starting = false;
        self.error = Some(error);
    }
}

#[cfg(test)]
mod tests {
    use super::FrameClock;

    #[cfg(feature = "gui")]
    #[test]
    fn desktop_startup_and_seek_need_no_host_time() {
        use super::{GameplayRuntime, Player, Recording};
        use std::{path::Path, time::Duration};

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let movie =
            Recording::decode(include_bytes!("../../fixtures/tas/SR01_e51759cef1e6.tas")).unwrap();
        #[cfg(feature = "virtools")]
        let runtimes = [GameplayRuntime::Virtools, GameplayRuntime::Rules];
        #[cfg(not(feature = "virtools"))]
        let runtimes = [GameplayRuntime::Rules];
        for runtime in runtimes {
            let (pack, config) =
                crate::environment::load_for_runtime(&root, b"..", 1, runtime).unwrap();
            let mut player = Player::new(pack, config)
                .with_gameplay_runtime(runtime)
                .with_replay_skip_opening()
                .unwrap();
            player.movie = Some(movie.clone());
            player.restart(false).unwrap();
            assert_eq!(player.replay_wait(), Some(Duration::ZERO));

            let budget = Duration::from_millis(4);
            let mut startup = crate::replay::startup_inputs();
            for _ in 0..256 {
                if !player.starting {
                    break;
                }
                player.advance(
                    0.,
                    budget,
                    || startup.next().map(|input| input.delta),
                    None::<fn(super::Step<'_>)>,
                );
                assert!(player.error.is_none(), "{:?}", player.error);
            }
            assert!(!player.starting);
            assert_eq!(player.replay_wait(), None);
            assert_eq!(player.cursor, 0);

            let advance_to = |player: &mut Player, target| {
                for _ in 0..256 {
                    player.update(0., &Default::default(), budget);
                    assert!(player.error.is_none(), "{:?}", player.error);
                    if !player.needs_update() {
                        assert_eq!(player.cursor, target);
                        return;
                    }
                }
                panic!("failed to reach input {target}");
            };
            player.step_once().unwrap();
            advance_to(&mut player, 1);
            player.seek(1200).unwrap();
            advance_to(&mut player, 1200);
            let before = player.observation().cloned();
            assert!(before.as_ref().unwrap().ball.is_some());
            player.seek(0).unwrap();
            advance_to(&mut player, 0);
            player.seek(1200).unwrap();
            advance_to(&mut player, 1200);
            assert_eq!(player.observation(), before.as_ref());
        }
    }

    #[test]
    fn frame_clock_preserves_variable_and_zero_length_input_frames() {
        let mut c = FrameClock::default();
        c.accumulate(10., 0.5);
        assert!(c.consume(0.));
        assert!(c.consume(3.25));
        assert!(!c.consume(2.));
        c.accumulate(0.5, 0.5);
        assert!(c.consume(2.));
        assert!(!c.consume(f32::MIN_POSITIVE));
        c.accumulate(10., 1.);
        c.clear();
        assert!(!c.consume(1.));
    }
}
