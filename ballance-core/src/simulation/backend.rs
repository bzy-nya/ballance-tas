//! Selects a gameplay engine at construction. Inside a frame each engine calls its own scheduler.
use crate::{Result, input::InputFrame};
use ballance_host::scene::{WorldEdit, WorldView, parameters::ParameterReader};
use ballance_host::{
    assets::parameter::Value,
    frame::ExtraRewardMode,
    host::{GameplayRuntimeStats, Host},
    scene::{Matrix, particles::ParticleMode},
};

enum Backend {
    #[cfg(feature = "virtools")]
    Virtools(virtools_runtime::session::Session),
    Native(ballance_runtime::Runtime),
}

/// Access the running scene and inspect scripts without assuming an engine's storage layout.
pub struct RuntimeState(Backend);

#[derive(Clone)]
pub(super) struct RuntimeStateSnapshot(ballance_runtime::RuntimeSnapshot);

impl RuntimeStateSnapshot {
    pub(super) fn frame(&self) -> u64 {
        self.0.frame()
    }

    pub(super) fn into_state(self) -> RuntimeState {
        RuntimeState(Backend::Native(self.0.into_runtime()))
    }

    pub(super) fn to_state(&self) -> RuntimeState {
        RuntimeState(Backend::Native(self.0.to_runtime()))
    }
}

/// Read-only diagnostics for the active gameplay engine.
pub trait ScriptState {
    fn is_active(&self, node: u32) -> ballance_host::Result<bool>;
    fn port_active(&self, _port: u32) -> ballance_host::Result<bool> {
        Err(ballance_host::Error(
            "this runtime has no behavior ports".into(),
        ))
    }
    fn executed_blocks(&self) -> u64 {
        0
    }
}

#[cfg(feature = "virtools")]
impl ScriptState for virtools_runtime::behavior::Executor<'_> {
    fn is_active(&self, node: u32) -> ballance_host::Result<bool> {
        self.is_active(node)
    }
    fn port_active(&self, port: u32) -> ballance_host::Result<bool> {
        self.port_active(port)
    }
    fn executed_blocks(&self) -> u64 {
        self.executed_blocks()
    }
}
impl ScriptState for ballance_runtime::SceneInstance {
    fn is_active(&self, node: u32) -> ballance_host::Result<bool> {
        self.is_active(node)
    }
}

macro_rules! with_engine {
    ($backend:expr, |$scene:ident| $value:expr) => {
        match $backend {
            #[cfg(feature = "virtools")]
            Backend::Virtools($scene) => $value,
            Backend::Native($scene) => $value,
        }
    };
}

impl RuntimeState {
    pub(crate) fn set_replay_fixes(&mut self, fixes: ballance_runtime::ReplayFixes) -> Result<()> {
        match &mut self.0 {
            Backend::Native(engine) => engine.set_replay_fixes(fixes),
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) if fixes == ballance_runtime::ReplayFixes::default() => Ok(()),
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => Err(crate::Error(
                "replay force and turn fixes require the Rules runtime".into(),
            )),
        }
    }

    pub(super) fn new(
        native: bool,
        rules: std::sync::Arc<[ballance_runtime::MapRule]>,
        mechanisms: std::sync::Arc<[ballance_runtime::MechanismRegistration]>,
    ) -> Result<Self> {
        match native {
            #[cfg(feature = "virtools")]
            false => Ok(Self(Backend::Virtools(Default::default()))),
            #[cfg(not(feature = "virtools"))]
            false => Err(crate::Error(
                "this ballance-core build requires a native scene archive".into(),
            )),
            true => Ok(Self(Backend::Native(
                ballance_runtime::Runtime::with_mechanisms(rules, mechanisms),
            ))),
        }
    }

    /// Read-only frame view. Use `Simulation::set_script_active` for script requests.
    ///
    /// ```compile_fail
    /// fn mutate(state: &ballance_core::simulation::RuntimeState) {
    ///     state.scene().borrow_mut();
    /// }
    /// ```
    pub fn scene(&self) -> WorldView<'_> {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(engine) => WorldView::new(engine.scene_ref()),
            Backend::Native(engine) => engine.scene(),
        }
    }
    pub fn parameters(&self) -> &dyn ParameterReader {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(engine) => engine.parameters_ref(),
            Backend::Native(engine) => engine.parameters(),
        }
    }
    /// Exclusive compatibility edit. Gameplay changes normally use typed commands.
    pub fn edit_world(&mut self) -> WorldEdit<'_> {
        match &mut self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(engine) => {
                WorldEdit::new(engine.scene_ref(), engine.parameters_ref())
            }
            Backend::Native(engine) => engine.edit_world(),
        }
    }
    pub fn frame(&self) -> u64 {
        with_engine!(&self.0, |engine| engine.frame())
    }
    pub fn is_active(&self, script: u32) -> bool {
        with_engine!(&self.0, |engine| engine.is_active(script))
    }
    pub fn received_kind_count(&self, object: u32, kind: &[u8]) -> usize {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(engine) => engine
                .received(object)
                .iter()
                .filter(|m| m.kind == kind)
                .count(),
            Backend::Native(engine) => engine.received_kind_count(object, kind),
        }
    }
    pub fn parameter(&self, id: u32) -> ballance_host::Result<Value> {
        with_engine!(&self.0, |engine| engine.parameter(id))
    }
    pub fn executor(&self, key: &str) -> ballance_host::Result<&dyn ScriptState> {
        with_engine!(&self.0, |engine| engine
            .executor(key)
            .map(|executor| executor as &dyn ScriptState))
    }
    pub fn has_registered_resource(&self, key: &str) -> bool {
        with_engine!(&self.0, |engine| engine.has_registered_resource(key))
    }
    pub fn gameplay_runtime_stats(&self) -> Option<&GameplayRuntimeStats> {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => None,
            Backend::Native(scene) => Some(scene.gameplay_runtime_stats()),
        }
    }

    /// Ordered native trigger contacts on the last completed frame.
    pub fn mechanism_events(&self) -> &[ballance_runtime::MechanismEvent] {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => &[],
            Backend::Native(scene) => scene.mechanism_events(),
        }
    }

    pub fn mechanism_state(&self, key: &str) -> Option<&[i64]> {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => None,
            Backend::Native(scene) => scene.mechanism_state(key),
        }
    }

    /// Read a native fixture pickup flag by placement index.
    pub fn is_collected(&self, index: u32) -> bool {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => false,
            Backend::Native(scene) => scene.fixture_collected(ballance_runtime::FixtureId(index)),
        }
    }

    /// Return stable map placement indices for a native fixture pool.
    pub fn placement_indices(&self, pool: &str) -> Option<Vec<u32>> {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => None,
            Backend::Native(scene) => scene.placement_indices(pool),
        }
    }

    pub fn fixture_count(&self) -> usize {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => 0,
            Backend::Native(scene) => scene.fixture_count(),
        }
    }

    /// Clear derived native dispatch data. The next tick rebuilds it from the schedule.
    pub fn discard_execution_plan(&mut self) {
        match &mut self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => {}
            Backend::Native(scene) => scene.discard_execution_plan(),
        }
    }

    /// Read the clock driving point deductions in the selected runtime.
    pub fn score_timer(&self) -> ballance_host::scene::timing::Clock {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(session) => session.scene().borrow().toolbox_timer.clone(),
            Backend::Native(scene) => scene.score_timer().clone(),
        }
    }

    pub fn level_progress(&self) -> Option<ballance_runtime::LevelProgress> {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => None,
            Backend::Native(scene) => Some(scene.level_progress()),
        }
    }

    pub fn game_settings(&self) -> Option<ballance_runtime::GameSettings> {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => None,
            Backend::Native(scene) => Some(scene.game_settings()),
        }
    }

    /// Apply a menu language change natively when backed by `ballance-runtime`.
    /// Returns `Ok(true)` if handled natively, or `Ok(false)` when Virtools fallback should run.
    pub fn apply_menu_language(&mut self, column_name: &[u8], registry_index: u32) -> Result<bool> {
        match &mut self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => {
                let _ = (column_name, registry_index);
                Ok(false)
            }
            Backend::Native(scene) => {
                scene.apply_menu_language(column_name, registry_index)?;
                Ok(true)
            }
        }
    }

    /// Inspect the original graph executor when using the Virtools backend.
    #[cfg(feature = "virtools")]
    pub fn virtools(&self) -> Option<&virtools_runtime::session::Session> {
        match &self.0 {
            Backend::Virtools(session) => Some(session),
            Backend::Native(_) => None,
        }
    }

    pub(super) fn set_particle_mode(&mut self, mode: ParticleMode) -> ballance_host::Result<()> {
        with_engine!(&mut self.0, |engine| engine.set_particle_mode(mode))
    }
    pub(super) fn set_hud_render_bindings(&mut self, enabled: bool) -> ballance_host::Result<()> {
        with_engine!(&mut self.0, |engine| engine
            .set_hud_render_bindings(enabled))
    }
    pub(super) fn set_headless_presentation(&mut self, enabled: bool) -> ballance_host::Result<()> {
        with_engine!(&mut self.0, |engine| engine
            .set_headless_presentation(enabled))
    }
    pub(super) fn set_wave_audio(&mut self, enabled: bool) -> ballance_host::Result<()> {
        with_engine!(&mut self.0, |engine| engine.set_wave_audio(enabled))
    }
    pub(super) fn set_extra_reward_mode(
        &mut self,
        mode: ExtraRewardMode,
    ) -> ballance_host::Result<()> {
        with_engine!(&mut self.0, |engine| engine.set_extra_reward_mode(mode))
    }
    pub(super) fn register(&mut self, entry: &crate::resources::Resource) -> Result<()> {
        match &mut self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(engine) => {
                engine.register(&entry.namespace, entry.original()?.clone())?
            }
            Backend::Native(engine) => {
                engine.register(&entry.namespace, entry.native()?.clone())?
            }
        }
        Ok(())
    }
    pub(super) fn disable_presentation(
        &mut self,
        system: ballance_runtime::PresentationSystem,
    ) -> ballance_host::Result<bool> {
        match &mut self.0 {
            Backend::Native(engine) => engine.disable_presentation(system),
            #[cfg(feature = "virtools")]
            Backend::Virtools(engine) => {
                use ballance_runtime::PresentationSystem::*;
                let (resource, script) = match system {
                    Sky => ("Gameplay", b"Gameplay_Sky".as_slice()),
                    Shadow => ("Balls", b"Ball_Shadow".as_slice()),
                    SceneMotion => return Ok(false),
                    LifeAnimation => ("P_Extra_Life", b"P_Extra_Life Anim Script".as_slice()),
                    Music => ("Sound", b"Music_Manager".as_slice()),
                    Sound => ("Sound", b"Sound_Manager".as_slice()),
                };
                if !engine.has_registered_resource(resource) {
                    return Ok(false);
                }
                if system == Sound {
                    engine.suppress_script_body(resource, script)
                } else {
                    engine.suppress_script(resource, script)
                }
            }
        }
    }
    pub(super) fn load_registered(&mut self, key: &str) -> ballance_host::Result<()> {
        with_engine!(&mut self.0, |engine| engine.load_registered(key))
    }
    pub(super) fn instantiate_registered(
        &mut self,
        key: &str,
        instance: &str,
        placement: Option<Matrix>,
    ) -> ballance_host::Result<()> {
        with_engine!(&mut self.0, |engine| engine
            .instantiate_registered(key, instance, placement))
    }
    pub(super) fn activate(
        &mut self,
        id: u32,
        active: bool,
        reset: bool,
        awake: bool,
    ) -> ballance_host::Result<()> {
        with_engine!(&mut self.0, |engine| engine
            .activate(id, active, reset, awake))
    }

    pub(super) fn snapshot(&self) -> Result<RuntimeStateSnapshot> {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => Err(self.snapshot_unavailable()),
            Backend::Native(scene) => Ok(RuntimeStateSnapshot(scene.snapshot()?)),
        }
    }

    pub(super) fn restore_snapshot(&mut self, snapshot: &RuntimeStateSnapshot) -> Result<()> {
        match &mut self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => Err(self.snapshot_unavailable()),
            Backend::Native(scene) => scene.restore_snapshot(&snapshot.0),
        }
    }

    pub(super) fn snapshot_unavailable(&self) -> crate::Error {
        let message = match self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => "Virtools Simulation dump/load is unimplemented",
            Backend::Native(_) => "native Simulation dump/load cannot yet restore all live state",
        };
        crate::Error(message.into())
    }

    pub(super) fn step(
        &mut self,
        start_entry: bool,
        input: &InputFrame,
        host: &mut impl Host,
    ) -> Result<()> {
        match &mut self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(session) => {
                if start_entry {
                    session.play(input, host)?;
                }
                session.step(input, host)
            }
            Backend::Native(scene) => scene.tick(start_entry, input, host),
        }
    }
}
