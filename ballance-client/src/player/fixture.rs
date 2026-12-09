//! Local simulation fixtures for desktop rendering, timing and audio tests.
use super::*;
#[cfg(feature = "gui")]
use ballance_core::resources::player_hotfix;
use ballance_core::{
    Error, Result, Simulation,
    input::InputState,
    physics::DeltaTime,
    runtime::GameplayRuntime,
    tas_support::{BmlCompatibility, sr_timer::SrTimerVersion},
};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Replay,
    Game,
}

#[derive(Default)]
pub(super) struct GameClock {
    credit_ms: f64,
}
impl GameClock {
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

/// Encapsulated synchronous simulation state used only by `ballance-client` unit tests.
pub(crate) struct LocalFixture {
    replay_pack: Option<ResourcePack>,
    startup_deltas: Vec<DeltaTime>,
    pub(crate) config: SimulationConfig,
    gameplay_runtime: GameplayRuntime,
    pub(crate) simulation: Option<Simulation<BmlCompatibility>>,
    pub(crate) mode: Mode,
    pub(crate) startup_frames: usize,
    clock: GameClock,
    pending_steps: usize,
    pending_manual: InputState,
}

impl LocalFixture {
    pub(crate) fn new(config: SimulationConfig, native: bool) -> Self {
        Self {
            replay_pack: None,
            startup_deltas: Vec::new(),
            config,
            gameplay_runtime: if native {
                GameplayRuntime::Rules
            } else {
                GameplayRuntime::Virtools
            },
            simulation: None,
            mode: Mode::Replay,
            startup_frames: 0,
            clock: GameClock::default(),
            pending_steps: 0,
            pending_manual: Default::default(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.pending_manual = Default::default();
        self.simulation = None;
        self.startup_deltas.clear();
        self.pending_steps = 0;
        self.clock.clear();
    }

    #[cfg(not(feature = "gui"))]
    pub(crate) fn observation(&self) -> Option<&Observation> {
        self.simulation.as_ref().and_then(Simulation::observation)
    }
}

impl<R: ReplaySource> Player<R> {
    #[cfg(feature = "gui")]
    pub(crate) fn sync_fixture_presentation(&mut self) {
        if let Some(sim) = self.fixture.simulation.as_ref() {
            let state = sim.runtime_state();
            let scene_ref = state.scene().borrow();
            let counts = crate::gui::replay::FrameCounts::capture(sim, &scene_ref);
            let parameters =
                crate::player::capture_presentation_parameters(&scene_ref, state.parameters());
            if let Some(presentation) = self.presentation.as_mut() {
                scene_ref.sync_live_presentation_into(&mut presentation.scene.borrow_mut());
                presentation.parameters = parameters;
                presentation.observation = sim.observation().cloned();
                presentation.counts = counts;
            } else {
                let scene =
                    std::rc::Rc::new(std::cell::RefCell::new(scene_ref.live_presentation_scene()));
                self.presentation = Some(crate::gui::replay::Presentation {
                    scene,
                    parameters,
                    observation: sim.observation().cloned(),
                    counts,
                });
            }
        } else {
            self.presentation = None;
        }
    }

    #[cfg(feature = "gui")]
    pub(crate) fn set_fixture_simulation(&mut self, simulation: Simulation<BmlCompatibility>) {
        self.fixture.simulation = Some(simulation);
        self.sync_fixture_presentation();
    }

    #[cfg(feature = "gui")]
    pub(crate) fn fixture_simulation(&self) -> Option<&Simulation<BmlCompatibility>> {
        self.fixture.simulation.as_ref()
    }

    #[cfg(feature = "gui")]
    pub fn with_gameplay_runtime(mut self, runtime: GameplayRuntime) -> Self {
        self.fixture.gameplay_runtime = runtime;
        self
    }

    /// Match Player's SkipOpening startup for replay, preserving the original
    /// pack for previews and manual game startup. Bypassing the intro graphs
    /// is observably different from executing them before the TAS anchor.
    #[cfg(feature = "gui")]
    pub fn with_replay_skip_opening(mut self) -> Result<Self> {
        let mut pack = self.pack.clone();
        player_hotfix::skip_opening(&mut pack)?;
        self.fixture.replay_pack = Some(pack);
        Ok(self)
    }

    pub fn restart(&mut self, play: bool) -> Result<()> {
        #[cfg(feature = "gui")]
        {
            self.audio.clear();
        }
        let hooks = match self.fixture.mode {
            Mode::Replay => {
                BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, self.level)?
            }
            Mode::Game => {
                BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlusA6300084, self.level)?
            }
        }
        .with_gameplay_runtime(self.fixture.gameplay_runtime)?;
        #[cfg(feature = "gui")]
        let hooks = hooks.with_physics_timing();
        let pack = if self.fixture.mode == Mode::Replay {
            self.fixture.replay_pack.as_ref().unwrap_or(&self.pack)
        } else {
            &self.pack
        };
        let simulation = Simulation::with_hooks(pack.clone(), self.fixture.config.clone(), hooks)?;
        self.fixture.simulation = Some(simulation);
        self.cursor = 0;
        self.fixture.startup_frames = 0;
        self.starting = true;
        self.playing = play;
        self.error = None;
        self.seek_target = None;
        self.fixture.pending_steps = 0;
        self.fixture.clock.clear();
        self.fixture.pending_manual = Default::default();
        #[cfg(feature = "gui")]
        self.sync_fixture_presentation();
        Ok(())
    }

    pub fn pause(&mut self) {
        #[cfg(feature = "gui")]
        self.audio.mute();
        self.fixture.pending_manual = Default::default();
        self.playing = false;
        self.seek_target = None;
        self.fixture.pending_steps = 0;
        self.fixture.clock.clear();
    }

    pub fn step_once(&mut self) -> Result<()> {
        if self.fixture.simulation.is_none() || self.error.is_some() {
            self.restart(false)?;
        }
        self.pause();
        self.fixture.pending_steps = 1;
        Ok(())
    }

    #[cfg(feature = "gui")]
    pub(crate) fn queue_step(&mut self) -> Result<()> {
        let waiting = self.fixture.pending_steps;
        self.step_once()?;
        self.fixture.pending_steps = waiting.saturating_add(1);
        Ok(())
    }

    #[cfg(feature = "gui")]
    pub(crate) fn stepping(&self) -> bool {
        self.fixture.pending_steps != 0
    }

    pub fn seek(&mut self, target: usize) -> Result<()> {
        if self.fixture.mode != Mode::Replay {
            return Err(Error("Seeking requires TAS replay mode".into()));
        }
        let count = self
            .movie
            .as_ref()
            .ok_or_else(|| Error("Open a TAS recording first".into()))?
            .frame_count();
        let target = target.min(count);
        if self.fixture.simulation.is_none() || target < self.cursor || self.error.is_some() {
            self.restart(false)?;
        }
        self.pause();
        self.seek_target = Some(target);
        Ok(())
    }

    #[cfg(feature = "gui")]
    pub(crate) fn replay_wait(&self) -> Option<Duration> {
        if !self.needs_update() {
            return None;
        }
        if self.starting {
            return Some(
                if self.fixture.startup_frames < self.fixture.startup_deltas.len() {
                    Duration::ZERO
                } else {
                    Duration::from_secs_f64(1. / 120.)
                },
            );
        }
        if self.seek_target.is_some() || self.fixture.pending_steps != 0 || self.ended() {
            return Some(Duration::ZERO);
        }
        let input = self.movie.as_ref()?.input_at(self.cursor)?;
        let until_due_ms =
            (f64::from(input.delta.millis()) - self.fixture.clock.credit_ms).max(0.) / self.speed;
        Duration::try_from_secs_f64(until_due_ms / 1000.).ok()
    }

    /// Whether another host update can advance the simulation.
    pub fn needs_update(&self) -> bool {
        self.error.is_none()
            && self.fixture.simulation.is_some()
            && (self.playing
                || self.starting
                || self.seek_target.is_some()
                || self.fixture.pending_steps > 0)
    }

    /// Bounded work per render tick. Seeking reconstructs from the initial state
    /// when needed; observations are not falsely treated as save states.
    pub fn update(&mut self, host_ms: f64, manual: &InputState, budget: Duration) {
        self.update_observed(host_ms, manual, budget, |_, _| {});
    }

    pub(crate) fn update_observed(
        &mut self,
        host_ms: f64,
        manual: &InputState,
        budget: Duration,
        mut replay_input: impl FnMut(usize, &Observation),
    ) {
        #[cfg(feature = "gui")]
        {
            self.timings = Default::default();
        }
        if !self.needs_update() {
            return;
        }
        if self.playing && !self.starting && self.seek_target.is_none() {
            self.fixture.clock.accumulate(host_ms, self.speed);
        }
        let begin = Instant::now();
        if self.fixture.mode == Mode::Game
            && !self.starting
            && (self.playing || self.fixture.pending_steps > 0)
        {
            self.fixture.pending_manual.keyboard.held = manual.keyboard.held;
            for i in 0..4 {
                self.fixture.pending_manual.keyboard.released[i] |= manual.keyboard.released[i];
            }
            self.fixture.pending_manual.mouse.buttons = manual.mouse.buttons;
            self.fixture.pending_manual.mouse.released_buttons |= manual.mouse.released_buttons;
            self.fixture.pending_manual.mouse.absolute_position = manual.mouse.absolute_position;
            for i in 0..2 {
                self.fixture.pending_manual.mouse.relative_motion[i] +=
                    manual.mouse.relative_motion[i];
            }
            self.fixture.pending_manual.mouse.wheel += manual.mouse.wheel;
            self.fixture.pending_manual.joysticks = manual.joysticks.clone();
        }
        let mut completed = 0;
        let mut host_delta = Duration::try_from_secs_f64(host_ms / 1000.)
            .ok()
            .filter(|dt| !dt.is_zero())
            .map(|elapsed| ballance_core::tas_support::startup_input(elapsed).delta);
        while completed < 512 && begin.elapsed() < budget {
            if self.starting {
                if self.fixture.startup_frames >= 20_000 {
                    self.fail("Startup did not reach the TAS anchor after 20000 frames".into());
                    break;
                }
                let input = InputFrame {
                    delta: match self.fixture.mode {
                        Mode::Replay => {
                            match self.fixture.startup_deltas.get(self.fixture.startup_frames) {
                                Some(&delta) => delta,
                                None => {
                                    let Some(delta) = host_delta.take() else {
                                        break;
                                    };
                                    self.fixture.startup_deltas.push(delta);
                                    delta
                                }
                            }
                        }
                        Mode::Game => DeltaTime::from_hz(120.).unwrap(),
                    },
                    state: Default::default(),
                };
                match self.step_input(&input) {
                    Ok(_) => (),
                    Err(e) => {
                        self.fail(format!(
                            "Startup frame {}: {e}",
                            self.fixture.startup_frames
                        ));
                        break;
                    }
                }
                self.fixture.startup_frames += 1;
                #[cfg(feature = "gui")]
                self.capture_audio(input.delta.millis(), false);
                completed += 1;
                self.starting = !self.fixture.simulation.as_ref().unwrap().hooks().ready();
                continue;
            }
            if self.seek_target.is_some_and(|target| self.cursor >= target) {
                self.seek_target = None;
                self.fixture.clock.clear();
            }
            if self.ended() {
                self.pause();
                self.seek_target = None;
                break;
            }
            let input = match self.fixture.mode {
                Mode::Replay => match self.movie.as_ref().and_then(|r| r.input_at(self.cursor)) {
                    Some(input) => input,
                    None => {
                        self.pause();
                        break;
                    }
                },
                Mode::Game => InputFrame {
                    delta: DeltaTime::from_hz(120.).unwrap(),
                    state: self.fixture.pending_manual.clone(),
                },
            };
            let single = self.fixture.pending_steps > 0;
            if self.seek_target.is_none()
                && !single
                && (!self.playing || !self.fixture.clock.consume(input.delta.millis()))
            {
                break;
            }
            match self.step_input(&input) {
                Ok(_) => (),
                Err(e) => {
                    self.fail(format!("Input frame {}: {e}", self.cursor));
                    break;
                }
            }
            self.cursor += 1;
            if self.fixture.mode == Mode::Replay {
                replay_input(self.cursor, self.observation().unwrap());
            }
            #[cfg(feature = "gui")]
            self.capture_audio(
                input.delta.millis(),
                self.playing && self.seek_target.is_none(),
            );
            self.fixture.pending_manual.keyboard.released = [0; 4];
            self.fixture.pending_manual.mouse.released_buttons = 0;
            self.fixture.pending_manual.mouse.relative_motion = [0.; 2];
            self.fixture.pending_manual.mouse.wheel = 0.;
            completed += 1;
            self.fixture.pending_steps = self.fixture.pending_steps.saturating_sub(1);
        }
        #[cfg(feature = "gui")]
        {
            self.timings.pending_ms = self.fixture.clock.credit_ms;
        }
    }

    fn step_input(&mut self, input: &InputFrame) -> Result<()> {
        #[cfg(feature = "gui")]
        let start = Instant::now();
        let result = self
            .fixture
            .simulation
            .as_mut()
            .unwrap()
            .step(input)
            .map(|_| ());
        #[cfg(feature = "gui")]
        {
            let physics = self
                .fixture
                .simulation
                .as_ref()
                .unwrap()
                .hooks()
                .physics_elapsed();
            self.timings.record_step(
                (!self.starting).then_some(self.cursor),
                start.elapsed(),
                physics,
            );
            self.sync_fixture_presentation();
        }
        result
    }

    pub fn fail(&mut self, error: String) {
        self.pause();
        self.starting = false;
        self.seek_target = None;
        self.error = Some(error);
    }

    #[cfg(feature = "gui")]
    fn capture_audio(&mut self, delta_ms: f32, audible: bool) {
        let start = Instant::now();
        if let Some(sim) = &self.fixture.simulation {
            let shared = sim.runtime_state().scene();
            self.audio
                .observe_scene(&shared.borrow(), delta_ms, audible);
        }
        self.timings.record_audio(start.elapsed());
    }
}

mod tests {
    use super::*;
    use crate::test_recording::TestRecording as Recording;
    type Player = super::Player<Recording>;
    fn fixture() -> Player {
        let pack = ResourcePack::empty_native(["test", "Level_01"]);
        let mut p = Player::new(
            pack,
            SimulationConfig {
                entry_resource: "test".into(),
                ..Default::default()
            },
        );
        p.movie = Some(
            Recording::new(
                [0., 1., 2.5, 0., 4.]
                    .into_iter()
                    .enumerate()
                    .map(|(i, ms)| (DeltaTime::from_millis(ms).unwrap(), 1 << i))
                    .collect(),
            )
            .unwrap(),
        );
        p.restart(false).unwrap();
        // This fixture has no game startup graph. Playback contracts start at
        // its explicit initial state, independently of the Ballance bootstrap.
        p.starting = false;
        p
    }
    #[test]
    fn pause_step_and_bidirectional_seek_reproduce_direct_core_inputs() {
        let mut p = fixture();
        let mut direct = Simulation::with_hooks(
            p.pack.clone(),
            p.fixture.config.clone(),
            BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 1).unwrap(),
        )
        .unwrap();
        let expected = p
            .movie
            .as_ref()
            .unwrap()
            .0
            .iter()
            .cloned()
            .map(|i| direct.step(&i).unwrap().clone())
            .collect::<Vec<_>>();
        p.playing = true;
        p.update(3.5, &InputState::default(), Duration::from_secs(1));
        assert_eq!(p.cursor, 4);
        assert_eq!(p.observation(), Some(&expected[3]));
        p.pause();
        p.update(1000., &InputState::default(), Duration::from_secs(1));
        assert_eq!(p.cursor, 4);
        p.step_once().unwrap();
        p.update(1000., &InputState::default(), Duration::from_secs(1));
        assert_eq!(p.cursor, 5);
        assert!(p.ended());
        assert_eq!(p.observation(), Some(&expected[4]));
        p.seek(2).unwrap();
        p.starting = false;
        p.update(0., &InputState::default(), Duration::from_secs(1));
        assert_eq!(p.cursor, 2);
        assert_eq!(p.observation(), Some(&expected[1]));
        p.seek(4).unwrap();
        let mut observed = Vec::new();
        p.update_observed(
            0.,
            &InputState::default(),
            Duration::from_secs(1),
            |cursor, observation| {
                assert_eq!(observation, &expected[cursor - 1]);
                observed.push(cursor);
            },
        );
        assert_eq!(observed, [3, 4]);
        assert_eq!(p.cursor, 4);
        assert_eq!(p.observation(), Some(&expected[3]));
        p.seek(5).unwrap();
        p.pause();
        p.update(1000., &InputState::default(), Duration::from_secs(1));
        assert_eq!(p.cursor, 4);
    }
}
