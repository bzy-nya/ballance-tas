//! Selects a gameplay engine at construction. Inside a frame each engine calls its own scheduler.
use crate::{Result, input::InputFrame};
use ballance_host::{
    assets::parameter::Value,
    frame::ExtraRewardMode,
    host::{GameplayRuntimeStats, Host},
    scene::{
        Matrix, SceneContext,
        parameters::ParameterGraph,
        particles::ParticleMode,
    },
};
use std::cell::RefCell;

enum Backend {
    #[cfg(feature = "virtools")]
    Virtools(virtools_runtime::session::Session),
    #[cfg(feature = "ballance-runtime")]
    Native(ballance_runtime::Runtime),
}

/// Access the running scene and inspect scripts without assuming an engine's storage layout.
pub struct RuntimeState(Backend);

#[cfg(feature = "ballance-runtime")]
#[derive(Clone)]
pub(super) struct RuntimeStateSnapshot(ballance_runtime::RuntimeSnapshot);

#[cfg(feature = "ballance-runtime")]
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
#[cfg(feature = "ballance-runtime")]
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
            #[cfg(feature = "ballance-runtime")]
            Backend::Native($scene) => $value,
        }
    };
}

impl RuntimeState {
    pub(super) fn new(native: bool) -> Result<Self> {
        match native {
            #[cfg(feature = "virtools")]
            false => Ok(Self(Backend::Virtools(Default::default()))),
            #[cfg(not(feature = "virtools"))]
            false => Err(crate::Error(
                "this ballance-core build requires a native scene archive".into(),
            )),
            #[cfg(feature = "ballance-runtime")]
            true => Ok(Self(Backend::Native(Default::default()))),
            #[cfg(not(feature = "ballance-runtime"))]
            true => Err(crate::Error(
                "the native runtime requires the ballance-core/ballance-runtime feature".into(),
            )),
        }
    }

    pub fn scene(&self) -> &RefCell<SceneContext> {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(engine) => engine.scene_ref(),
            #[cfg(feature = "ballance-runtime")]
            Backend::Native(engine) => engine.scene(),
        }
    }
    pub fn parameters(&self) -> &ParameterGraph {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(engine) => engine.parameters_ref(),
            #[cfg(feature = "ballance-runtime")]
            Backend::Native(engine) => engine.parameters(),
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
            #[cfg(feature = "ballance-runtime")]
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
            #[cfg(feature = "ballance-runtime")]
            Backend::Native(scene) => Some(scene.gameplay_runtime_stats()),
        }
    }

    #[cfg(feature = "ballance-runtime")]
    pub fn level_progress(&self) -> Option<&ballance_runtime::LevelProgress> {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => None,
            Backend::Native(scene) => Some(scene.level_progress()),
        }
    }

    #[cfg(feature = "ballance-runtime")]
    pub fn game_settings(&self) -> Option<&ballance_runtime::GameSettings> {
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
            #[cfg(feature = "ballance-runtime")]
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
            #[cfg(feature = "ballance-runtime")]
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
            #[cfg(feature = "ballance-runtime")]
            Backend::Native(engine) => {
                engine.register(&entry.namespace, entry.native()?.clone())?
            }
        }
        Ok(())
    }
    pub(super) fn suppress_script(
        &mut self,
        key: &str,
        name: &[u8],
    ) -> ballance_host::Result<bool> {
        with_engine!(&mut self.0, |engine| engine.suppress_script(key, name))
    }
    pub(super) fn suppress_script_body(
        &mut self,
        key: &str,
        name: &[u8],
    ) -> ballance_host::Result<bool> {
        with_engine!(&mut self.0, |engine| engine.suppress_script_body(key, name))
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

    #[cfg(feature = "ballance-runtime")]
    pub(super) fn snapshot(&self) -> Result<RuntimeStateSnapshot> {
        match &self.0 {
            #[cfg(feature = "virtools")]
            Backend::Virtools(_) => Err(self.snapshot_unavailable()),
            Backend::Native(scene) => Ok(RuntimeStateSnapshot(scene.snapshot()?)),
        }
    }

    #[cfg(feature = "ballance-runtime")]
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
            #[cfg(feature = "ballance-runtime")]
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
            #[cfg(feature = "ballance-runtime")]
            Backend::Native(scene) => scene.tick(start_entry, input, host),
        }
    }
}
