//! Presentation state for the desktop host.
#[cfg(test)]
use ballance_core::input::InputFrame;
use ballance_core::{SimulationConfig, observation::Observation, resources::ResourcePack};
use std::time::Duration;
#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
pub(crate) use fixture::Mode;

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
    pub movie: Option<R>,
    pub level: u8,
    /// Number of movie/manual inputs completed after the startup anchor.
    pub cursor: usize,
    pub starting: bool,
    pub playing: bool,
    pub speed: f64,
    pub error: Option<String>,
    pub seek_target: Option<usize>,
    pub(crate) presentation: Option<crate::gui::replay::Presentation>,
    pub transport_pending: bool,
    pub(crate) audio: crate::playback_audio::AudioCapture,
    pub(crate) timings: UpdateTimings,
    pub(crate) live_fraction: Option<f32>,
    #[cfg(test)]
    pub(crate) fixture: fixture::LocalFixture,
}

impl Player<NoReplay> {
    /// Blend the two latest live poses for display only. Recorded input
    /// cursors and simulation snapshots always refer to exact ticks.
    pub fn set_live_fraction(&mut self, fraction: Option<f32>) {
        self.live_fraction = fraction;
    }
}

impl<R: ReplaySource> Player<R> {
    pub fn new(
        pack: ResourcePack,
        #[cfg_attr(not(test), allow(unused_variables))] config: SimulationConfig,
    ) -> Self {
        #[cfg(test)]
        let native = pack.native_sha256().is_some();
        Self {
            pack,
            movie: None,
            level: 1,
            cursor: 0,
            starting: false,
            playing: false,
            speed: 1.,
            error: None,
            seek_target: None,
            presentation: None,
            transport_pending: false,
            audio: Default::default(),
            timings: Default::default(),
            live_fraction: None,
            #[cfg(test)]
            fixture: fixture::LocalFixture::new(config, native),
        }
    }

    pub fn stop(&mut self) {
        self.live_fraction = None;
        self.audio.clear();
        self.presentation = None;
        #[cfg(test)]
        self.fixture.clear();
        self.starting = false;
        self.playing = false;
        self.seek_target = None;
        self.cursor = 0;
        self.error = None;
    }

    pub fn observation(&self) -> Option<&Observation> {
        self.presentation
            .as_ref()
            .and_then(|presentation| presentation.observation.as_ref())
    }

    pub fn has_simulation(&self) -> bool {
        self.presentation.is_some()
    }

    /// Input cursor corresponding to the currently presented 3D scene and observation.
    pub fn presented_cursor(&self) -> usize {
        self.presentation
            .as_ref()
            .map_or(self.cursor, |presentation| presentation.cursor)
    }

    pub fn presentation_scene(&self) -> Option<ballance_host::scene::SharedScene> {
        self.presentation.as_ref().map(|p| p.scene.clone())
    }

    pub(crate) fn presentation_parameters(
        &self,
    ) -> Option<ballance_host::scene::parameters::ParameterContext> {
        self.presentation.as_ref().map(|p| p.parameters.clone())
    }

    /// Publish a presentation snapshot from a simulation owned by a frontend on the window thread.
    /// Worker threads use the snapshot channel instead.
    pub fn present_live<H: ballance_core::simulation::SimulationHooks>(
        &mut self,
        simulation: &ballance_core::Simulation<H>,
    ) {
        let state = simulation.runtime_state();
        let scene_ref = state.scene().borrow();
        let counts = crate::gui::replay::FrameCounts::capture(simulation, &scene_ref);
        let parameters = capture_presentation_parameters(&scene_ref, state.parameters());
        if let Some(presentation) = self.presentation.as_mut() {
            presentation.cursor = self.cursor;
            scene_ref.sync_live_presentation_into(&mut presentation.scene.borrow_mut());
            presentation.parameters = parameters;
            presentation.observation = simulation.observation().cloned();
            presentation.counts = counts;
        } else {
            let scene =
                std::rc::Rc::new(std::cell::RefCell::new(scene_ref.live_presentation_scene()));
            self.presentation = Some(crate::gui::replay::Presentation {
                cursor: self.cursor,
                scene,
                parameters,
                observation: simulation.observation().cloned(),
                counts,
            });
        }
    }

    pub fn present_audio(&mut self, capture: &mut crate::gui::replay::AudioCapture) {
        self.audio
            .receive(capture.take_starts(), capture.take_instances());
    }

    pub fn present_timings(&mut self, timings: UpdateTimings) {
        self.timings = timings;
    }

    pub fn ended(&self) -> bool {
        #[cfg(test)]
        if self.fixture.mode == Mode::Game {
            return false;
        }
        self.movie
            .as_ref()
            .is_some_and(|r| self.cursor >= r.frame_count())
    }
}

pub fn capture_presentation_parameters(
    scene: &ballance_host::scene::SceneContext,
    source: &dyn ballance_host::scene::parameters::ParameterReader,
) -> ballance_host::scene::parameters::ParameterContext {
    let parameters = ballance_host::scene::parameters::ParameterContext::default();
    let mut seen = std::collections::BTreeSet::new();
    for binding in scene.render_bindings.values() {
        for &id in binding
            .inputs
            .iter()
            .chain(&binding.outputs)
            .chain(&binding.locals)
        {
            if seen.insert(id)
                && let Ok(value) = source.read(id)
            {
                let _ = parameters.insert(id, value);
            }
        }
    }
    for &id in scene.emitters.keys() {
        for slot in [32, 34, 35] {
            if let Some(param) = crate::render::particles::parameter_id(scene, id, slot)
                && seen.insert(param)
                && let Ok(value) = source.read(param)
            {
                let _ = parameters.insert(param, value);
            }
        }
    }
    parameters
}
