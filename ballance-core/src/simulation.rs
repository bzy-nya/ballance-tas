//! One explicit engine frame per call; no playback, pacing or plugin policy.
use std::{borrow::Borrow, ops::ControlFlow};

use crate::{
    Error, Result,
    error::physics_error,
    input::InputFrame,
    level::host::LevelHost,
    observation::{FrameOutput, Observation, ObservationCache, ObservationMode},
    physics::world::{
        BodyDefinition, ConstraintId, JointDefinition, PhysicsDriver, PhysicsWorld, Spring,
        WorldConfig,
    },
    resources::ResourcePack,
    runtime::{GameplayRuntimeStats, RuntimeIdentity},
};
use ballance_host::{
    FrameInput,
    action::{BlockContext, BlockResult, FlowPoint},
    host::{Command, Host, LevelEvent, Lifecycle, RuntimeContext},
    scene::{SceneContext, parameters::ParameterGraph, system::VirtualSystem},
};
use std::cell::RefCell;

pub use ballance_host::frame::ExtraRewardMode;
pub use ballance_host::scene::particles::ParticleMode;

mod backend;
pub use backend::{RuntimeState, ScriptState};

#[derive(Debug, Clone)]
pub struct SimulationConfig {
    /// Resource whose saved scene descriptors choose the initial scripts.
    /// Selecting a game level is a separate caller/script operation.
    pub entry_resource: String,
    /// Load and start the authored entry scene automatically. Disable this
    /// for a caller that explicitly instances resources and activates scripts.
    pub auto_start: bool,
    pub physics: WorldConfig,
    pub particles: ParticleMode,
    /// Register 2D HUD text for rendering, independently of behavior scheduling.
    pub hud_render_bindings: bool,
    /// Skip allocating and snapshotting presentation-only scene tables (sounds,
    /// 2D overlays, HUD bindings, wave timelines, pickup UV animations).
    pub headless_presentation: bool,
    /// Run attached scripts that update only scene presentation.
    pub visual_scripts: bool,
    /// Run the Sound resource's background music controller.
    pub music_manager: bool,
    /// Schedule the Sound resource's collision, rolling and cue effects.
    pub sound_manager: bool,
    /// Expose native wave cues to audio output. Script timing always runs.
    pub wave_audio: bool,
    /// Compute collision and rolling sound effects in the Sound resource.
    pub sound_effects: bool,
    pub extra_rewards: ExtraRewardMode,
    pub system: VirtualSystem,
}
impl Default for SimulationConfig {
    fn default() -> Self {
        Self {
            entry_resource: "base".into(),
            auto_start: true,
            physics: WorldConfig::default(),
            particles: ParticleMode::default(),
            hud_render_bindings: true,
            headless_presentation: false,
            visual_scripts: true,
            music_manager: true,
            sound_manager: true,
            wave_audio: true,
            sound_effects: true,
            extra_rewards: ExtraRewardMode::default(),
            system: VirtualSystem::default(),
        }
    }
}

impl SimulationConfig {
    /// Disable presentation-only scripts, particles, HUD bindings and optional audio work
    /// while preserving gameplay/physics determinism for headless TAS replay and search.
    pub fn with_headless_search(mut self) -> Self {
        self.particles = ParticleMode::Skip;
        self.hud_render_bindings = false;
        self.headless_presentation = true;
        self.visual_scripts = false;
        self.music_manager = false;
        self.sound_manager = false;
        self.wave_audio = false;
        self.sound_effects = false;
        self
    }

    /// Default configuration tuned for headless TAS search.
    pub fn headless_search() -> Self {
        Self::default().with_headless_search()
    }
}

/// Explicit integration points for caller-selected engine extensions. These
/// callbacks never advance the session themselves. Plugin timers and recorded
/// playback compatibility can use these phases without entering core policy.
pub trait SimulationHooks {
    /// Apply per-session settings before registering scenes. Record settings
    /// that affect replay in the identity used to validate checkpoints.
    fn configure_runtime(
        &self,
        _runtime: &mut RuntimeState,
        _settings: &mut std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        Ok(())
    }
    /// Instrument or suppress a native overlapping sound cue.
    fn allow_sound_instance(&mut self) -> bool {
        true
    }
    /// Apply caller-selected resource edits before registration and fingerprinting.
    fn prepare_resources(&mut self, _resources: &mut ResourcePack) -> Result<()> {
        Ok(())
    }
    fn loaded(&mut self, _runtime: &RuntimeContext<'_>) -> Result<()> {
        Ok(())
    }
    /// Observe the completed resource load, before its first script execution.
    fn after_load(&mut self, _runtime: &RuntimeContext<'_>) -> Result<()> {
        Ok(())
    }
    /// Observe individual signals beyond the events declared in the native asset.
    fn trace_unbound_flow(&self) -> bool {
        true
    }
    fn select_menu_level(&mut self, _level: i32) -> bool {
        false
    }
    fn level_event(&mut self, _event: LevelEvent, _runtime: &RuntimeContext<'_>) -> Result<()> {
        Ok(())
    }
    fn flow(&mut self, _point: FlowPoint, _runtime: &RuntimeContext<'_>) -> Result<()> {
        Ok(())
    }
    /// Match a primitive by its prototype, version, and resource instance.
    /// Returning None leaves dispatch unchanged. A replacement owns the
    /// primitive's parameter, port, and scheduling effects for this execution.
    fn override_block(
        &mut self,
        _context: &mut BlockContext<'_>,
        _runtime: &RuntimeContext<'_>,
    ) -> Result<Option<BlockResult>> {
        Ok(None)
    }
    fn before_scripts(&mut self, _frame: FrameContext<'_>) -> Result<()> {
        Ok(())
    }
    /// After scripts/messages and immediately before the physics manager.
    fn before_physics(&mut self, _frame: FrameContext<'_>) -> Result<()> {
        Ok(())
    }
    fn after_physics(&mut self, _frame: FrameContext<'_>) -> Result<()> {
        Ok(())
    }
    /// Return false only if draining commands would do nothing. Existing hooks
    /// that implement just commands() keep their original polling behavior.
    fn has_commands(&self) -> bool {
        true
    }
    fn commands(&mut self) -> Vec<Command> {
        Vec::new()
    }
    /// Commit events and phase once per successful tick, regardless of observation mode.
    fn finish_frame(&mut self, _frame: u64, _output: &mut FrameOutput) -> Result<()> {
        Ok(())
    }
}
impl SimulationHooks for () {
    fn has_commands(&self) -> bool {
        false
    }
    fn trace_unbound_flow(&self) -> bool {
        false
    }
}

pub struct FrameContext<'a> {
    pub input: &'a dyn FrameInput,
    pub scene: ballance_host::scene::FrameScene<'a>,
    pub parameters: &'a ParameterGraph,
    pub physics: &'a mut PhysicsWorld,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BatchReport {
    pub processed_frames: u64,
    /// Sum of the original input durations; independent of host elapsed time.
    pub simulation_ms: f64,
    pub interrupted: bool,
}
#[derive(Debug)]
pub struct BatchError {
    pub completed: BatchReport,
    /// Absolute input frame index in this simulation, starting at zero.
    pub failed_frame: u64,
    pub source: Error,
}
impl std::fmt::Display for BatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "frame {} after {} completed frames: {}",
            self.failed_frame, self.completed.processed_frames, self.source
        )
    }
}
impl std::error::Error for BatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

pub struct Simulation<H = ()> {
    identity: std::sync::Arc<RuntimeIdentity>,
    backend: RuntimeState,
    physics: LevelHost,
    hooks: H,
    sound_effects: bool,
    auto_start: bool,
    playing: bool,
    valid: bool,
    observation: ObservationCache,
}

#[cfg(not(feature = "virtools"))]
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Simulation<crate::tas_support::SearchTracker>>();
};
/// A thread-safe (`Send + Sync` when `H: Send + Sync`) in-memory snapshot of a
/// completed native simulation frame. Shared scene definitions stay reference-counted
/// while live state can be cloned onto any worker thread for parallel branching.
pub struct SimulationCheckpoint<H> {
    identity: std::sync::Arc<RuntimeIdentity>,
    backend: backend::RuntimeStateSnapshot,
    physics: crate::level::host::LevelHostSnapshot,
    hooks: H,
    sound_effects: bool,
    auto_start: bool,
    playing: bool,
    observation: ObservationCache,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SimulationCheckpoint<()>>();
    assert_send_sync::<SimulationCheckpoint<crate::tas_support::BmlCompatibility>>();
    assert_send_sync::<SimulationCheckpoint<crate::tas_support::SearchTracker>>();
};

impl<H> SimulationCheckpoint<H> {
    pub fn identity(&self) -> &RuntimeIdentity {
        &self.identity
    }

    pub fn hooks(&self) -> &H {
        &self.hooks
    }

    pub fn next_frame(&self) -> u64 {
        self.backend.frame()
    }

    /// Resume this checkpoint directly on the current thread, consuming it without a second copy.
    pub fn into_simulation(self) -> Simulation<H> {
        Simulation {
            identity: self.identity,
            backend: self.backend.into_state(),
            physics: self.physics.into_host(),
            hooks: self.hooks,
            sound_effects: self.sound_effects,
            auto_start: self.auto_start,
            playing: self.playing,
            valid: true,
            observation: self.observation,
        }
    }
}

impl<H: Clone> SimulationCheckpoint<H> {
    /// Materialize an independent live `Simulation<H>` on the current thread from
    /// this reusable checkpoint without consuming it. Safe to call concurrently
    /// across worker threads from `&SimulationCheckpoint<H>`.
    pub fn clone_simulation(&self) -> Result<Simulation<H>> {
        Ok(Simulation {
            identity: self.identity.clone(),
            backend: self.backend.to_state(),
            physics: self.physics.to_host()?,
            hooks: self.hooks.clone(),
            sound_effects: self.sound_effects,
            auto_start: self.auto_start,
            playing: self.playing,
            valid: true,
            observation: self.observation.clone(),
        })
    }

    /// Duplicate this checkpoint.
    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            identity: self.identity.clone(),
            backend: self.backend.clone(),
            physics: self.physics.try_clone()?,
            hooks: self.hooks.clone(),
            sound_effects: self.sound_effects,
            auto_start: self.auto_start,
            playing: self.playing,
            observation: self.observation.clone(),
        })
    }
}

impl<H: SimulationHooks + Clone> Simulation<H> {
    /// Capture a thread-safe snapshot of the live scene, physics and hooks.
    /// Hook clones must own their mutable state independently.
    pub fn checkpoint(&self) -> Result<SimulationCheckpoint<H>> {
        self.check_valid()?;
        Ok(SimulationCheckpoint {
            identity: self.identity.clone(),
            backend: self.backend.snapshot()?,
            physics: self.physics.snapshot()?,
            hooks: self.hooks.clone(),
            sound_effects: self.sound_effects,
            auto_start: self.auto_start,
            playing: self.playing,
            observation: self.observation.clone(),
        })
    }

    /// Replace this simulation in place from a compatible, reusable checkpoint.
    pub fn restore_checkpoint(&mut self, checkpoint: &SimulationCheckpoint<H>) -> Result<()> {
        if !std::sync::Arc::ptr_eq(&self.identity, &checkpoint.identity)
            && self.identity != checkpoint.identity
        {
            return Err(Error("simulation checkpoint identity mismatch".into()));
        }
        self.valid = false;
        self.backend.restore_snapshot(&checkpoint.backend)?;
        self.physics.restore_snapshot(&checkpoint.physics)?;
        self.hooks.clone_from(&checkpoint.hooks);
        self.sound_effects = checkpoint.sound_effects;
        self.auto_start = checkpoint.auto_start;
        self.playing = checkpoint.playing;
        self.observation.restore_from(&checkpoint.observation);
        self.valid = true;
        Ok(())
    }
}

impl Simulation {
    pub fn new(resources: ResourcePack, config: SimulationConfig) -> Result<Self> {
        Self::with_hooks(resources, config, ())
    }
}
impl<H: SimulationHooks> Simulation<H> {
    pub fn with_hooks(resources: ResourcePack, config: SimulationConfig, hooks: H) -> Result<Self> {
        let world = PhysicsWorld::new(config.physics.clone()).map_err(physics_error)?;
        Self::with_world(
            resources,
            config,
            hooks,
            world,
            "Rust functional contact world; IVP trajectory parity pending",
        )
    }
    /// Use an explicit external physics solver with the same resource/script
    /// lifecycle. Intended for controlled comparisons, with no solver fallback.
    pub fn with_physics_driver(
        resources: ResourcePack,
        config: SimulationConfig,
        hooks: H,
        driver: Box<dyn PhysicsDriver>,
    ) -> Result<Self> {
        let name = driver.name().to_owned();
        let world =
            PhysicsWorld::with_driver(config.physics.clone(), driver).map_err(physics_error)?;
        Self::with_world(resources, config, hooks, world, &name)
    }
    fn with_world(
        mut resources: ResourcePack,
        config: SimulationConfig,
        mut hooks: H,
        mut world: PhysicsWorld,
        solver_name: &str,
    ) -> Result<Self> {
        hooks.prepare_resources(&mut resources)?;
        world.set_inertia_cache(resources.inertia_cache.clone());
        let native = resources.native_sha256().is_some();
        let entry = config.entry_resource.as_str();
        let mut identity = resources.identity("authored-scene-lifecycle", solver_name);
        identity
            .settings
            .insert("entry_resource".into(), entry.to_owned());
        if let Some(hash) = resources.native_sha256() {
            identity
                .settings
                .insert("control_flow".into(), "native".into());
            identity
                .settings
                .insert("scheduler".into(), "state_machines".into());
            identity
                .settings
                .insert("native_scene_sha256".into(), hash.into());
        }
        if !config.auto_start {
            identity
                .settings
                .insert("scene_start".into(), "explicit".into());
        }
        identity
            .settings
            .insert("virtual_guest".into(), format!("{:?}", config.system));
        identity
            .settings
            .insert("physics".into(), format!("{:?}", config.physics));
        for (name, hash) in config.system.files.fingerprints() {
            identity.settings.insert(
                format!("guest_file:{}", String::from_utf8_lossy(name)),
                hash.to_owned(),
            );
        }
        let entry = entry.to_owned();
        let mut backend = RuntimeState::new(
            native,
            resources.map_rules.clone(),
            resources.mechanisms.clone(),
        )?;
        let session = &mut backend;
        hooks.configure_runtime(session, &mut identity.settings)?;
        match config.particles {
            ParticleMode::Full => {}
            ParticleMode::Headless => {
                identity
                    .settings
                    .insert("particles".into(), "headless".into());
            }
            ParticleMode::Skip => {
                identity.settings.insert("particles".into(), "skip".into());
            }
        }
        session.set_particle_mode(config.particles)?;
        if !config.hud_render_bindings {
            identity
                .settings
                .insert("hud_render_bindings".into(), "skip".into());
        }
        session.set_hud_render_bindings(config.hud_render_bindings)?;
        if config.headless_presentation {
            identity
                .settings
                .insert("headless_presentation".into(), "skip".into());
        }
        session.set_headless_presentation(config.headless_presentation)?;
        session.set_wave_audio(config.wave_audio)?;
        if !config.wave_audio {
            identity.settings.insert("wave_audio".into(), "skip".into());
        }
        if config.extra_rewards == ExtraRewardMode::Instant {
            identity
                .settings
                .insert("extra_rewards".into(), "instant".into());
        }
        session.set_extra_reward_mode(config.extra_rewards)?;
        for resource in resources.entries() {
            session.register(resource)?;
        }
        use ballance_runtime::PresentationSystem;
        if !config.visual_scripts {
            if native && config.headless_presentation {
                session.disable_presentation(PresentationSystem::SceneMotion)?;
            }
            for system in [
                PresentationSystem::Sky,
                PresentationSystem::Shadow,
                PresentationSystem::LifeAnimation,
            ] {
                session.disable_presentation(system)?;
            }
            identity
                .settings
                .insert("visual_scripts".into(), "skip".into());
        }
        if !config.music_manager && session.disable_presentation(PresentationSystem::Music)? {
            identity
                .settings
                .insert("music_manager".into(), "skip".into());
        }
        if !config.sound_manager && session.disable_presentation(PresentationSystem::Sound)? {
            identity
                .settings
                .insert("sound_manager".into(), "skip".into());
        }
        if !config.sound_effects {
            identity
                .settings
                .insert("sound_effects".into(), "skip".into());
        }
        session.edit_world().scene.system = config.system;
        if config.auto_start {
            if resources.resource(&entry)?.lifecycle.level.is_some() {
                session.edit_world().scene.initialize_player_renderer()?;
            }
            session.load_registered(&entry)?;
        }
        let mut physics = LevelHost::with_world(world);
        physics.surface_cache = resources.surface_cache.clone();
        Ok(Self {
            identity: std::sync::Arc::new(identity),
            backend,
            physics,
            hooks,
            sound_effects: config.sound_effects,
            auto_start: config.auto_start,
            playing: false,
            valid: true,
            observation: ObservationCache::default(),
        })
    }
    pub fn identity(&self) -> &RuntimeIdentity {
        &self.identity
    }
    pub fn next_frame(&self) -> u64 {
        self.runtime_state().frame()
    }
    pub fn gameplay_runtime_stats(&self) -> Option<&GameplayRuntimeStats> {
        self.runtime_state().gameplay_runtime_stats()
    }
    /// Provide the live native sphere allocations for the upcoming physics
    /// step, keyed by scene name. This also covers bodies created by scripts.
    pub fn set_sphere_entity_addresses(
        &mut self,
        addresses: std::collections::BTreeMap<Vec<u8>, u32>,
    ) {
        self.physics.sphere_addresses = addresses.into();
    }
    pub fn physics_world(&self) -> &PhysicsWorld {
        &self.physics.world
    }
    /// Export a restorable frame-end snapshot as JSON. Snapshot export is
    /// currently unavailable.
    pub fn dump(&self) -> Result<String> {
        Err(self.backend.snapshot_unavailable())
    }
    /// Restore a frame-end JSON snapshot. Snapshot restore is currently
    /// unavailable and leaves this simulation unchanged.
    pub fn load(&mut self, _json: &str) -> Result<()> {
        Err(self.backend.snapshot_unavailable())
    }
    /// Inspect the state of the selected gameplay runtime at a frame boundary.
    pub fn runtime_state(&self) -> &RuntimeState {
        &self.backend
    }

    pub fn runtime_state_mut(&mut self) -> &mut RuntimeState {
        &mut self.backend
    }

    /// Compatibility accessor for clients built with the original backend.
    #[cfg(feature = "virtools")]
    pub fn session(&self) -> &RuntimeState {
        self.runtime_state()
    }
    pub fn hooks(&self) -> &H {
        &self.hooks
    }

    /// Replace the active hook at a frame boundary without recreating the simulation.
    pub fn into_hooks<H2: SimulationHooks>(self, hooks: H2) -> Simulation<H2> {
        Simulation {
            identity: self.identity,
            backend: self.backend,
            physics: self.physics,
            hooks,
            sound_effects: self.sound_effects,
            auto_start: self.auto_start,
            playing: self.playing,
            valid: self.valid,
            observation: self.observation,
        }
    }
    /// Instance a registered scene resource without advancing time or creating
    /// rigid bodies. Its load callbacks run on the next step. In explicit
    /// mode its attached scripts run only after an activation request.
    pub fn instantiate_resource(
        &mut self,
        source: &str,
        instance: &str,
        placement: Option<[[f32; 4]; 4]>,
    ) -> Result<()> {
        self.check_valid()?;
        if instance.trim().is_empty()
            || self
                .runtime_state()
                .scene()
                .borrow()
                .resources
                .contains_key(instance)
        {
            return Err(Error(format!(
                "empty or duplicate scene instance {instance:?}"
            )));
        }
        if !self.runtime_state().has_registered_resource(source) {
            return Err(Error(format!("resource {source} is not registered")));
        }
        if let Err(error) = self
            .backend
            .instantiate_registered(source, instance, placement)
        {
            self.valid = false;
            return Err(error);
        }
        Ok(())
    }
    /// Resolve an authored object in a particular scene instance to its live ID.
    pub fn instance_entity(&self, instance: &str, local: u32) -> Result<u32> {
        self.check_valid()?;
        self.runtime_state()
            .scene()
            .borrow()
            .resolve(instance, local)
    }
    /// Request an attached script to start or stop at the next script phase.
    pub fn set_script_active(&mut self, script: u32, active: bool, reset: bool) -> Result<()> {
        self.check_valid()?;
        self.backend.activate(script, active, reset, active)
    }
    /// Register a body for an existing scene entity before the next physics
    /// advance. The caller supplies its shape, pose, and material.
    pub fn activate_body(&mut self, definition: BodyDefinition) -> Result<()> {
        self.check_valid()?;
        let scene = self.backend.scene().borrow();
        self.physics.activate_body(&scene, definition)
    }
    /// Remove a body and its physics registrations, retaining the scene entity.
    pub fn deactivate_body(&mut self, entity: u32) -> Result<()> {
        self.check_valid()?;
        self.physics.remove_body(entity)
    }
    pub fn add_constraint(&mut self, definition: JointDefinition) -> Result<ConstraintId> {
        self.check_valid()?;
        self.physics
            .world
            .add_constraint(definition)
            .map_err(physics_error)
    }
    pub fn add_spring(&mut self, spring: Spring) -> Result<ConstraintId> {
        self.check_valid()?;
        self.physics.world.add_spring(spring).map_err(physics_error)
    }
    pub fn remove_constraint(&mut self, id: ConstraintId) -> Result<()> {
        self.check_valid()?;
        self.physics.world.remove_constraint(id);
        Ok(())
    }
    fn check_valid(&self) -> Result<()> {
        if self.valid {
            Ok(())
        } else {
            Err(Error(
                "simulation is invalid after an execution failure".into(),
            ))
        }
    }
    /// Last completed frame, borrowed from reusable simulation-owned storage.
    /// None before the first successful step, after step_headless or after an execution failure.
    pub fn observation(&self) -> Option<&Observation> {
        self.valid.then(|| self.observation.get()).flatten()
    }

    /// Executes exactly one simulation frame with this input's unmodified dt.
    /// First-call lifecycle initialization performs no additional process ticks.
    /// A failure after execution starts invalidates this instance; construct a
    /// fresh simulation rather than continuing a partially advanced world.
    /// Clone the borrowed result explicitly to retain it across further steps.
    pub fn step(&mut self, input: &InputFrame) -> Result<&Observation> {
        self.step_with_observation(input, ObservationMode::Full)
    }

    /// Advance a frame and borrow a projection of its committed output.
    pub fn step_with_observation(
        &mut self,
        input: &InputFrame,
        mode: ObservationMode,
    ) -> Result<&Observation> {
        self.advance_frame(input, Some(mode))?;
        Ok(self.observation.get().unwrap())
    }

    /// Advance a frame without building an observation. Hooks still run exactly once.
    pub fn step_headless(&mut self, input: &InputFrame) -> Result<()> {
        self.advance_frame(input, None)
    }

    fn advance_frame(&mut self, input: &InputFrame, mode: Option<ObservationMode>) -> Result<()> {
        self.check_valid()?;
        input.state.validate()?;
        self.valid = false;
        let frame = self.next_frame();
        let mut host = CombinedHost {
            physics: &mut self.physics,
            hooks: &mut self.hooks,
            sound_effects: self.sound_effects,
        };
        let start_entry = self.auto_start && !self.playing;
        self.backend.step(start_entry, input, &mut host)?;
        self.playing |= start_entry;
        self.observation.delta = Some(input.delta);
        let output = &mut self.observation.output;
        output.phase = None;
        output.events.clear();
        self.hooks.finish_frame(frame, output)?;
        if let Some(mode) = mode {
            Self::collect(
                &mut self.observation,
                &self.backend,
                &self.physics,
                frame,
                input,
                mode,
            )?;
            self.observation.publish();
        } else {
            self.observation.clear();
        }
        self.valid = true;
        Ok(())
    }

    fn collect(
        cache: &mut ObservationCache,
        backend: &RuntimeState,
        physics: &LevelHost,
        frame: u64,
        input: &InputFrame,
        mode: ObservationMode,
    ) -> Result<()> {
        let scene = backend.scene().borrow();
        if let Some(progress) = backend.level_progress() {
            cache.refresh_native(&progress, &scene, &physics.world, frame, input, mode)
        } else {
            cache.refresh(
                &scene,
                backend.parameters(),
                &physics.world,
                frame,
                input,
                mode,
            )
        }
    }

    /// Read the last completed tick without running hooks or replacing a full observation.
    pub fn sample_gameplay(&self) -> Result<Observation> {
        self.check_valid()?;
        let delta = self
            .observation
            .delta
            .ok_or_else(|| Error("no completed frame to sample".into()))?;
        // Gameplay projections omit device state. Keep just the committed dt.
        let input = InputFrame {
            delta,
            state: Default::default(),
        };
        let mut cache = ObservationCache::default();
        Self::collect(
            &mut cache,
            &self.backend,
            &self.physics,
            self.next_frame().saturating_sub(1),
            &input,
            ObservationMode::Gameplay,
        )?;
        let mut sample = cache.into_value();
        self.observation.output.project(&mut sample);
        Ok(sample)
    }

    /// Immutable events produced by the most recent step in either mode.
    pub fn events(&self) -> &[crate::observation::GameEvent] {
        if self.valid {
            &self.observation.output.events
        } else {
            &[]
        }
    }

    /// Exactly repeated `step` calls, followed by the sink for every completed
    /// frame. Break stops before obtaining another input. No observations are
    /// retained by the batch driver, and no real-time waits are performed.
    pub fn step_batch<I, F>(
        &mut self,
        inputs: I,
        mut sink: F,
    ) -> std::result::Result<BatchReport, BatchError>
    where
        I: IntoIterator,
        I::Item: Borrow<InputFrame>,
        F: FnMut(&Observation) -> ControlFlow<()>,
    {
        let mut report = BatchReport::default();
        for input in inputs {
            let input = input.borrow();
            let failed_frame = self.next_frame();
            let observation = self.step(input).map_err(|source| BatchError {
                completed: report.clone(),
                failed_frame,
                source,
            })?;
            report.processed_frames += 1;
            report.simulation_ms += f64::from(input.delta.millis());
            if sink(observation).is_break() {
                report.interrupted = true;
                break;
            }
        }
        Ok(report)
    }
}

impl Simulation<crate::tas_support::BmlCompatibility> {
    /// Switch a native simulation from `BmlCompatibility` to the allocation-free
    /// `SearchTracker` once TAS startup has reached the recording anchor.
    pub fn into_search(self) -> Result<Simulation<crate::tas_support::SearchTracker>> {
        self.check_valid()?;
        let tracker = self.hooks.to_search_tracker()?;
        Ok(self.into_hooks(tracker))
    }
}

struct CombinedHost<'a, H> {
    physics: &'a mut LevelHost,
    hooks: &'a mut H,
    sound_effects: bool,
}
impl<H: SimulationHooks> ballance_host::host::Services for CombinedHost<'_, H> {
    fn allow_sound_instance(&mut self) -> bool {
        self.hooks.allow_sound_instance()
    }
    fn listen_impacts(
        &mut self,
        handle: u32,
        body: Option<(u32, ballance_host::rigid_body::ImpactFilter)>,
    ) -> Result<()> {
        self.physics.listen_impacts(handle, body)
    }
    fn listen_roll_contacts(
        &mut self,
        handle: u32,
        body: Option<u32>,
        delays: [f32; 2],
    ) -> Result<()> {
        self.physics.listen_roll_contacts(handle, body, delays)
    }
    fn take_roll_contacts(&mut self, handle: u32) -> Vec<(usize, bool)> {
        self.physics.take_roll_contacts(handle)
    }
    fn take_impact(&mut self, handle: u32) -> Option<(usize, f32)> {
        self.physics.take_impact(handle)
    }
    fn impulse_at(
        &mut self,
        id: u32,
        position: [f32; 3],
        direction: [f32; 3],
        magnitude: f32,
    ) -> Result<()> {
        self.physics.impulse_at(id, position, direction, magnitude)
    }
    fn set_physics_globals(&mut self, gravity: [f32; 3], time_factor: f32) -> Result<()> {
        self.physics.set_physics_globals(gravity, time_factor)
    }
    fn mechanism_body(
        &mut self,
        id: u32,
        body: Option<&ballance_host::rigid_body::RigidBody>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        self.physics.mechanism_body(id, body, r)
    }
    fn mechanism_force(
        &mut self,
        force: ballance_host::rigid_body::AppliedForce,
        enabled: bool,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        self.physics.mechanism_force(force, enabled, r)
    }
    fn mechanism_joint(
        &mut self,
        handle: u32,
        target: u32,
        joint: Option<ballance_host::rigid_body::Joint>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        self.physics.mechanism_joint(handle, target, joint, r)
    }
    fn movement(
        &mut self,
        command: ballance_host::host::Movement,
        scene: &RefCell<SceneContext>,
        parameters: &ParameterGraph,
    ) -> Result<()> {
        self.physics.movement(command, scene, parameters)
    }

    fn loaded(&mut self, r: &RuntimeContext<'_>) -> Result<()> {
        self.hooks.loaded(r)
    }
    fn after_load(&mut self, r: &RuntimeContext<'_>) -> Result<()> {
        self.hooks.after_load(r)
    }
    fn trace_unbound_flow(&self) -> bool {
        self.hooks.trace_unbound_flow()
    }
    fn select_menu_level(&mut self, level: i32) -> bool {
        self.hooks.select_menu_level(level)
    }
    fn level_event(&mut self, event: LevelEvent, r: &RuntimeContext<'_>) -> Result<()> {
        self.hooks.level_event(event, r)
    }
    fn flow(&mut self, point: FlowPoint, r: &RuntimeContext<'_>) -> Result<()> {
        self.hooks.flow(point, r)
    }
    fn has_commands(&self) -> bool {
        self.physics.has_commands() || self.hooks.has_commands()
    }
    fn commands(&mut self) -> Vec<Command> {
        let mut commands = self.physics.commands();
        commands.extend(self.hooks.commands());
        commands
    }
    fn preprocess(
        &mut self,
        input: &dyn FrameInput,
        scene: &RefCell<SceneContext>,
        parameters: &ParameterGraph,
    ) -> Result<()> {
        self.hooks.before_scripts(FrameContext {
            input,
            scene: ballance_host::scene::FrameScene::new(scene),
            parameters,
            physics: &mut self.physics.world,
        })
    }
    fn postprocess(
        &mut self,
        input: &dyn FrameInput,
        scene: &RefCell<SceneContext>,
        parameters: &ParameterGraph,
    ) -> Result<()> {
        self.hooks.before_physics(FrameContext {
            input,
            scene: ballance_host::scene::FrameScene::new(scene),
            parameters,
            physics: &mut self.physics.world,
        })?;
        self.physics.postprocess(input, scene, parameters)?;
        self.hooks.after_physics(FrameContext {
            input,
            scene: ballance_host::scene::FrameScene::new(scene),
            parameters,
            physics: &mut self.physics.world,
        })
    }
    fn destroyed(
        &mut self,
        ids: &[u32],
        scene: &RefCell<SceneContext>,
        p: &ParameterGraph,
    ) -> Result<()> {
        self.physics.destroyed(ids, scene, p)
    }
}
impl<H: SimulationHooks> Host for CombinedHost<'_, H> {
    fn execute(&mut self, c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<BlockResult> {
        self.physics.execute(c, r)
    }
    fn override_block(
        &mut self,
        c: &mut BlockContext<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<Option<BlockResult>> {
        let replacement = self.hooks.override_block(c, r)?;
        if replacement.is_some() || self.sound_effects || r.resource != "Sound" {
            return Ok(replacement);
        }
        use ballance_host::binding::Effect;
        match c.effect() {
            // These listeners feed only sound effects. Consuming their
            // controls without arming them also removes their idle polls.
            Some(Effect::PhysicsCollDetection | Effect::PhysicsContinuousContact) => {
                c.consume_input(0)?;
                c.consume_input(1)?;
            }
            // The roll controller starts its message watchers through a
            // separate output, so the speed-to-volume loop can stay idle.
            Some(Effect::SpeedOMeter) => c.consume_input(0)?,
            Some(Effect::PlaySoundInstance) => {
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            _ => return Ok(None),
        }
        Ok(Some(BlockResult::Done))
    }
    fn lifecycle(
        &mut self,
        e: Lifecycle,
        c: &mut BlockContext<'_>,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        self.physics.lifecycle(e, c, r)
    }
}
