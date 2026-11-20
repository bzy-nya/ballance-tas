//! Presentation state for the desktop host.
#[cfg(test)]
use ballance_core::runtime::GameplayRuntime;
#[cfg(test)]
use ballance_core::{Simulation, input::InputState, tas_support::BmlCompatibility};
use ballance_core::{SimulationConfig, observation::Observation, resources::ResourcePack};
#[cfg(test)]
use ballance_core::{input::InputFrame, utility::DeltaTime};
#[cfg(any(feature = "gui", test))]
use std::time::Duration;
#[cfg(test)]
mod fixture;
#[cfg(test)]
use fixture::GameClock;

/// The desktop's recording document, owned by the frontend.
pub trait ReplaySource: Clone + Send + 'static {
    fn frame_count(&self) -> usize;
    #[cfg(test)]
    fn input_at(&self, index: usize) -> Option<InputFrame>;
}

/// Standalone gameplay has no recording.
#[derive(Clone)]
pub enum NoReplay {}

impl ReplaySource for NoReplay {
    fn frame_count(&self) -> usize {
        match *self {}
    }

    #[cfg(test)]
    fn input_at(&self, _: usize) -> Option<InputFrame> {
        match *self {}
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Replay,
    Game,
}

#[cfg(feature = "gui")]
#[derive(Clone, Default, serde::Serialize)]
pub struct UpdateTimings {
    inputs: usize,
    step_ms: f64,
    physics_ms: f64,
    runtime_and_observation_ms: f64,
    max_step_ms: f64,
    max_step_input: Option<usize>,
    max_step_physics_ms: f64,
    audio_capture_ms: f64,
    pub pending_ms: f64,
}

#[cfg(feature = "gui")]
impl UpdateTimings {
    pub fn record_step(&mut self, input: Option<usize>, elapsed: Duration, physics: Duration) {
        let ms = elapsed.as_secs_f64() * 1000.;
        let physics = physics.as_secs_f64() * 1000.;
        self.inputs += 1;
        self.step_ms += ms;
        self.physics_ms += physics;
        self.runtime_and_observation_ms += (ms - physics).max(0.);
        if ms > self.max_step_ms {
            self.max_step_ms = ms;
            self.max_step_input = input;
            self.max_step_physics_ms = physics;
        }
    }

    pub fn record_audio(&mut self, elapsed: Duration) {
        self.audio_capture_ms += elapsed.as_secs_f64() * 1000.;
    }
}

pub struct Player<R: ReplaySource = NoReplay> {
    pub pack: ResourcePack,
    #[cfg(test)]
    replay_pack: Option<ResourcePack>,
    #[cfg(test)]
    startup_deltas: Vec<DeltaTime>,
    #[cfg(test)]
    config: SimulationConfig,
    #[cfg(test)]
    gameplay_runtime: GameplayRuntime,
    #[cfg(test)]
    pub simulation: Option<Simulation<BmlCompatibility>>,
    pub movie: Option<R>,
    #[cfg(test)]
    pub(crate) mode: Mode,
    pub level: u8,
    /// Number of movie/manual inputs completed after the startup anchor.
    pub cursor: usize,
    #[cfg(test)]
    pub startup_frames: usize,
    pub starting: bool,
    pub playing: bool,
    pub speed: f64,
    pub error: Option<String>,
    pub seek_target: Option<usize>,
    #[cfg(feature = "gui")]
    pub(crate) presentation: Option<crate::gui::replay::Presentation>,
    #[cfg(feature = "gui")]
    pub transport_pending: bool,
    #[cfg(test)]
    clock: GameClock,
    #[cfg(test)]
    pending_steps: usize,
    #[cfg(test)]
    pending_manual: InputState,
    #[cfg(feature = "gui")]
    pub(crate) audio: crate::playback_audio::AudioCapture,
    #[cfg(feature = "gui")]
    pub(crate) timings: UpdateTimings,
}
impl<R: ReplaySource> Player<R> {
    pub fn new(
        pack: ResourcePack,
        #[cfg_attr(not(test), allow(unused_variables))] config: SimulationConfig,
    ) -> Self {
        Self {
            pack,
            #[cfg(test)]
            replay_pack: None,
            #[cfg(test)]
            startup_deltas: Vec::new(),
            #[cfg(test)]
            config,
            #[cfg(test)]
            gameplay_runtime: GameplayRuntime::Virtools,
            #[cfg(test)]
            simulation: None,
            movie: None,
            #[cfg(test)]
            mode: Mode::Replay,
            level: 1,
            cursor: 0,
            #[cfg(test)]
            startup_frames: 0,
            starting: false,
            playing: false,
            speed: 1.,
            error: None,
            seek_target: None,
            #[cfg(feature = "gui")]
            presentation: None,
            #[cfg(feature = "gui")]
            transport_pending: false,
            #[cfg(test)]
            clock: GameClock::default(),
            #[cfg(test)]
            pending_steps: 0,
            #[cfg(test)]
            pending_manual: Default::default(),
            #[cfg(feature = "gui")]
            audio: Default::default(),
            #[cfg(feature = "gui")]
            timings: Default::default(),
        }
    }
    pub fn stop(&mut self) {
        #[cfg(feature = "gui")]
        {
            self.audio.clear();
            self.presentation = None;
        }
        #[cfg(test)]
        {
            self.pending_manual = Default::default();
            self.simulation = None;
            self.startup_deltas.clear();
            self.pending_steps = 0;
            self.clock.clear();
        }
        self.starting = false;
        self.playing = false;
        self.seek_target = None;
        self.cursor = 0;
        self.error = None;
    }
    pub fn observation(&self) -> Option<&Observation> {
        #[cfg(feature = "gui")]
        if let Some(presentation) = &self.presentation {
            return presentation.observation.as_ref();
        }
        #[cfg(test)]
        return self.simulation.as_ref().and_then(Simulation::observation);
        #[cfg(not(test))]
        None
    }

    pub fn has_simulation(&self) -> bool {
        #[cfg(feature = "gui")]
        if self.presentation.is_some() {
            return true;
        }
        #[cfg(test)]
        return self.simulation.is_some();
        #[cfg(not(test))]
        false
    }

    #[cfg(feature = "gui")]
    pub fn presentation_scene(&self) -> Option<virtools_runtime::session::SharedScene> {
        if let Some(p) = &self.presentation {
            return Some(p.scene.clone());
        }
        #[cfg(test)]
        return self.simulation.as_ref().map(|sim| sim.session().scene());
        #[cfg(not(test))]
        None
    }

    #[cfg(feature = "gui")]
    pub(crate) fn presentation_parameters(
        &self,
    ) -> Option<virtools_runtime::parameters::ParameterContext> {
        if let Some(p) = &self.presentation {
            return Some(p.parameters.clone());
        }
        #[cfg(test)]
        return self
            .simulation
            .as_ref()
            .map(|sim| sim.session().parameters());
        #[cfg(not(test))]
        None
    }

    /// Publish handles from a simulation owned by a frontend on the window thread.
    /// Worker threads use the snapshot channel instead.
    #[cfg(feature = "gui")]
    pub fn present_live<H: ballance_core::simulation::SimulationHooks>(
        &mut self,
        simulation: &ballance_core::Simulation<H>,
    ) {
        let scene = simulation.session().scene();
        let counts = crate::gui::replay::FrameCounts::capture(simulation, &scene.borrow());
        self.presentation = Some(crate::gui::replay::Presentation {
            scene,
            parameters: simulation.session().parameters(),
            observation: simulation.observation().cloned(),
            counts,
        });
    }

    #[cfg(feature = "gui")]
    pub fn present_audio(&mut self, capture: &mut crate::gui::replay::AudioCapture) {
        self.audio
            .receive(capture.take_starts(), capture.take_instances());
    }

    #[cfg(feature = "gui")]
    pub fn present_timings(&mut self, timings: UpdateTimings) {
        self.timings = timings;
    }

    pub fn ended(&self) -> bool {
        #[cfg(test)]
        if self.mode == Mode::Game {
            return false;
        }
        self.movie
            .as_ref()
            .is_some_and(|r| self.cursor >= r.frame_count())
    }
}
