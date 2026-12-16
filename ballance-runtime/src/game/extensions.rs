//! Deterministic extension point for trusted, statically linked map mechanics.
//! A registration contains code and immutable configuration only. All mutable
//! data must live in the per-simulation words passed to each callback.
use crate::{FixtureId, GameplayAction, LevelProgress, MechanismEvent};

/// Each instance has a distinct key, even if several use the same Rust type.
/// Change version whenever behavior or the interpretation of state changes.
#[derive(Clone, Debug, serde::Serialize)]
pub struct MechanismSpec {
    pub key: String,
    pub version: u32,
    pub level: i32,
    pub sector: Option<i32>,
    pub source: Option<FixtureId>,
    pub initial_state: Vec<i64>,
}

pub(crate) struct MechanismFrame<'a> {
    pub frame: u64,
    pub delta_ms: f32,
    pub progress: LevelProgress,
    pub ball_position: Option<[f32; 3]>,
    pub contacts: &'a [MechanismEvent],
}

pub struct MechanismContext<'a> {
    pub frame: u64,
    pub delta_ms: f32,
    pub progress: LevelProgress,
    pub ball_position: Option<[f32; 3]>,
    pub state: &'a mut [i64],
    pub source: Option<FixtureId>,
    pub(crate) contacts: &'a [MechanismEvent],
    pub(crate) enqueue: &'a mut dyn FnMut(GameplayAction),
}

impl MechanismContext<'_> {
    pub fn events(&self) -> impl Iterator<Item = MechanismEvent> + '_ {
        self.contacts
            .iter()
            .copied()
            .filter(|e| self.source.is_none_or(|id| e.source == Some(id)))
    }

    pub fn emit(&mut self, action: GameplayAction) {
        (self.enqueue)(action);
    }
}

/// Implementations have no mutable receiver or handle to the world. The host
/// calls activate before the first tick in scope and deactivate once on exit.
pub trait Mechanism: 'static {
    fn activate(_context: &mut MechanismContext<'_>) {}
    fn tick(context: &mut MechanismContext<'_>);
    fn deactivate(_context: &mut MechanismContext<'_>) {}
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct MechanismRegistration {
    pub(crate) spec: MechanismSpec,
    implementation: &'static str,
    #[serde(skip)]
    activate: fn(&mut MechanismContext<'_>),
    #[serde(skip)]
    tick: fn(&mut MechanismContext<'_>),
    #[serde(skip)]
    deactivate: fn(&mut MechanismContext<'_>),
}

impl MechanismRegistration {
    pub fn new<M: Mechanism>(spec: MechanismSpec) -> Self {
        Self {
            spec,
            implementation: std::any::type_name::<M>(),
            activate: M::activate,
            tick: M::tick,
            deactivate: M::deactivate,
        }
    }
    pub fn key(&self) -> &str {
        &self.spec.key
    }
}

#[derive(Clone, Default)]
pub(crate) struct MechanismState {
    active: bool,
    pub words: Vec<i64>,
}

impl MechanismState {
    pub fn step(
        &mut self,
        registration: &MechanismRegistration,
        enabled: bool,
        frame: &MechanismFrame<'_>,
        enqueue: &mut dyn FnMut(GameplayAction),
    ) {
        if !enabled && !self.active {
            return;
        }
        if enabled && !self.active {
            self.words.clone_from(&registration.spec.initial_state);
        }
        let mut context = MechanismContext {
            state: &mut self.words,
            frame: frame.frame,
            delta_ms: frame.delta_ms,
            progress: frame.progress,
            ball_position: frame.ball_position,
            contacts: frame.contacts,
            source: registration.spec.source,
            enqueue,
        };
        match (self.active, enabled) {
            (false, true) => (registration.activate)(&mut context),
            (true, false) => (registration.deactivate)(&mut context),
            _ => {}
        }
        self.active = enabled;
        if enabled {
            (registration.tick)(&mut context);
        }
    }
}
