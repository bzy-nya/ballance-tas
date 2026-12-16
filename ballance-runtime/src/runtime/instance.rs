//! Live state of one loaded or copied scene.
use super::ActionHost;
use crate::{
    Error, FrameInput, Result,
    game::BaseState,
    host::{Host, Lifecycle},
    level::{LevelState, setup::SetupState},
    mechanism::ActiveMechanism,
    scene::{DispatchTarget, NativeScene},
};
use ballance_host::scene::{
    SceneContext,
    parameters::{NativeParameters, ParameterGraph},
};
use std::sync::Arc;

#[derive(Clone)]
struct ReferenceState {
    active: bool,
    requested: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepOutcome {
    Active,
    SleepFrames(u32),
    SleepUntilSignal,
    Deactivate,
}

impl StepOutcome {
    #[inline]
    pub(crate) fn from_active_or_sleep(active: bool, sleep: u32) -> Self {
        if !active {
            Self::Deactivate
        } else if sleep > 0 {
            Self::SleepFrames(sleep)
        } else {
            Self::Active
        }
    }
}

#[derive(Clone)]
pub struct SceneInstance {
    status_sprite: Option<u32>,
    resource: Arc<NativeScene>,
    parameters: NativeParameters,
    mechanism: Option<Box<ActiveMechanism>>,
    ball: Option<Box<crate::ball::BallState>>,
    level: Option<Box<LevelState>>,
    setup: Option<Box<SetupState>>,
    menu: Option<crate::menu::MenuState>,
    music: Option<Box<crate::music::MusicState>>,
    sound: Option<Box<crate::sound::SoundState>>,
    base: Option<Box<BaseState>>,
    menu_background: Option<Box<crate::menu_background::BackgroundState>>,
    opening: Option<Box<crate::opening::OpeningState>>,
    emitters: std::collections::BTreeMap<u32, crate::particles::SourceState>,
    pending_references: std::collections::BTreeMap<u32, ReferenceState>,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SceneInstance>();
};

impl SceneInstance {
    /// Replace mutable state in place from a checkpointed `SceneInstance`,
    /// reusing owned `Box` allocations and skipping unchanged `Arc<NativeScene>`
    /// refcount updates to prevent cross-thread cache-line bouncing.
    pub(crate) fn restore_from(&mut self, src: &Self) {
        restore_fields!(self, src;
            status_sprite, resource => super::restore_shared, parameters => NativeParameters::restore_from,
            mechanism, ball, level, setup, menu, music, sound, base, menu_background,
            opening, emitters, pending_references,
        );
    }

    pub(crate) fn from_scene(
        scene: &SceneContext,
        key: &str,
        resource: Arc<NativeScene>,
        graph: &ParameterGraph,
        mapping: Vec<u32>,
    ) -> Result<Self> {
        let parameters = scene.bind_native_parameters(key, graph, mapping)?;
        Self::new(resource, parameters)
    }

    pub(crate) fn for_copied_objects(
        resource: Arc<NativeScene>,
        mapping: Vec<u32>,
    ) -> Result<Self> {
        let parameters = NativeParameters::from_mapping(&resource.parameters, mapping)?;
        Self::new(resource, parameters)
    }

    fn new(resource: Arc<NativeScene>, parameters: NativeParameters) -> Result<Self> {
        let mechanism = resource
            .mechanism
            .as_ref()
            .map(|d| Box::new(ActiveMechanism::new(d)));
        let pending_references = resource
            .references
            .iter()
            .map(|(&id, r)| {
                (
                    id,
                    ReferenceState {
                        active: false,
                        requested: r.initially_requested,
                    },
                )
            })
            .collect();
        Ok(Self {
            status_sprite: None,
            setup: resource.setup.as_ref().map(|_| Box::default()),
            level: resource.level_gameplay.as_ref().map(|_| Box::default()),
            sound: resource.sound.as_ref().map(|_| Box::default()),
            music: resource.music.as_ref().map(|_| Box::default()),
            menu: resource.menu.as_ref().map(|_| Default::default()),
            base: resource.base.as_ref().map(|_| Box::default()),
            ball: resource.ball.as_ref().map(|_| Box::default()),
            menu_background: resource.menu_background.as_ref().map(|_| Box::default()),
            opening: resource.opening.as_ref().map(|_| Box::default()),
            emitters: resource
                .emitters
                .iter()
                .map(|(&actor, e)| (actor, crate::particles::SourceState::new(e)))
                .collect(),
            resource,
            parameters,
            mechanism,
            pending_references,
        })
    }

    pub(crate) fn has_live_crystal(&self) -> bool {
        self.mechanism
            .as_deref()
            .is_some_and(ActiveMechanism::has_live_crystal)
    }

    pub(crate) fn receive_signal(&mut self, owner: u32, kind: super::Signal) -> Option<u32> {
        if let Some((d, s)) = self.resource.sound.as_ref().zip(self.sound.as_mut())
            && d.owner == owner
            && s.receive(kind)
        {
            return Some(d.controller);
        }
        if let Some((d, state)) = self.resource.music.as_ref().zip(self.music.as_mut())
            && d.owner == owner
            && state.receive(kind)
        {
            return Some(d.controller);
        }
        if let Some((d, state)) = self.resource.base.as_ref().zip(self.base.as_mut())
            && owner == d.owner
        {
            return state.receive(d, kind);
        }
        let (d, state) = self
            .resource
            .level_gameplay
            .as_ref()
            .zip(self.level.as_mut())?;
        state.receive(d, owner, kind)
    }

    pub(crate) fn close_main_menu(&mut self, actor: u32) -> Result<()> {
        let state = self
            .menu
            .as_mut()
            .filter(|_| {
                self.resource
                    .menu
                    .as_ref()
                    .is_some_and(|m| m.navigation.home.controller == actor)
            })
            .ok_or_else(|| Error("close target is not the main menu".into()))?;
        state.close_main();
        Ok(())
    }

    pub fn is_active(&self, object: u32) -> Result<bool> {
        if let Some((def, state)) = self.resource.setup.as_ref().zip(self.setup.as_ref())
            && object == def.controller
        {
            return Ok(state.active);
        }
        if let Some((d, s)) = self.resource.sound.as_ref().zip(self.sound.as_ref())
            && d.controller == object
        {
            return Ok(s.active);
        }
        if let Some((d, s)) = self.resource.music.as_ref().zip(self.music.as_ref())
            && d.controller == object
        {
            return Ok(s.active);
        }
        if let Some((d, s)) = self.resource.menu.as_ref().zip(self.menu.as_ref())
            && let Some(active) = s.active(d, object)
        {
            return Ok(active);
        }
        if let Some((d, state)) = self.resource.base.as_ref().zip(self.base.as_ref())
            && let Some(active) = state.active(d, object)
        {
            return Ok(active);
        }
        if let Some((state, def)) = self
            .level
            .as_ref()
            .zip(self.resource.level_gameplay.as_ref())
            && let Some(active) = state.active(def, object)
        {
            return Ok(active);
        }
        if let Some((state, def)) = self.ball.as_ref().zip(self.resource.ball.as_ref())
            && let Some(active) = state.active(def, object)
        {
            return Ok(active);
        }
        if let Some((state, def)) = self
            .menu_background
            .as_ref()
            .zip(self.resource.menu_background.as_ref())
            && let Some(active) = state.active(def, object)
        {
            return Ok(active);
        }
        if let Some((state, def)) = self.opening.as_ref().zip(self.resource.opening.as_ref())
            && let Some(active) = state.active(def, object)
        {
            return Ok(active);
        }
        if let Some(state) = self.emitters.get(&object) {
            return Ok(state.active);
        }
        if let Some(state) = self.pending_references.get(&object) {
            return Ok(state.active);
        }
        Ok(self
            .mechanism
            .as_deref()
            .is_some_and(|m| m.is_active(object)))
    }

    pub(crate) fn initialize(&mut self, host: &mut ActionHost<'_, impl Host>) -> Result<()> {
        if self.resource.base.is_some() || self.resource.level_gameplay.is_some() {
            let mut scene = host.scene.borrow_mut();
            let dynamic = self.resource.base.is_none();
            let id = scene.create(29, b"TextDisplay Sprite".to_vec(), host.key, dynamic)?;
            let sprite = scene.object_mut(id)?;
            sprite.hidden = true;
            sprite.properties.insert(
                "size_2d".into(),
                ballance_host::assets::parameter::Value::floats(
                    ballance_host::assets::parameter::VECTOR2,
                    [320., 25.],
                ),
            );
            sprite.properties.insert(
                "homogeneous_coordinates".into(),
                ballance_host::assets::parameter::Value::truth(false),
            );
            self.status_sprite = Some(id);
        }
        // Loading a particle source can allocate a shared mesh. Preserve its
        // place among the other loaded resources in this scene.
        let mut slots: std::collections::BTreeSet<_> =
            self.resource.emitters.values().map(|e| e.handle).collect();
        if let Some(sounds) = self.resource.sound.as_ref() {
            slots.extend(sounds.handles());
        }
        if let Some(pieces) = self.resource.ball.as_ref() {
            slots.extend(pieces.handles());
        }
        if let Some(base) = &self.resource.base {
            slots.insert(base.diagnostics.controller);
        }
        if let Some(mechanism) = self.mechanism.as_deref() {
            mechanism.handles(&mut slots);
        }
        self.notify_selected(Lifecycle::Load, host, slots)
    }

    pub(crate) fn notify_selected(
        &mut self,
        event: Lifecycle,
        host: &mut ActionHost<'_, impl Host>,
        selected: impl IntoIterator<Item = u32>,
    ) -> Result<()> {
        if matches!(event, Lifecycle::Delete)
            && let Some(state) = &mut self.level
        {
            state.release(&mut host.scene.borrow_mut());
        }
        if matches!(event, Lifecycle::Delete)
            && let Some(background) = self.menu_background.as_mut()
        {
            background.release_sky(&mut host.scene.borrow_mut());
        }
        for slot in selected {
            if matches!(event, Lifecycle::Delete)
                && (self
                    .resource
                    .base
                    .as_ref()
                    .is_some_and(|d| d.startup.controller == slot)
                    || self
                        .resource
                        .level_gameplay
                        .as_ref()
                        .is_some_and(|d| d.scoreboard.controller == slot))
                && let Some(sprite) = self.status_sprite.take()
            {
                host.scene.borrow_mut().delete(&[sprite].into());
            }

            if let Some((d, state)) = self.resource.base.as_ref().zip(self.base.as_mut())
                && state.notify(d, slot, event, host)?
            {
                continue;
            }
            if let Some(sounds) = self.resource.sound.as_ref()
                && sounds.notify(slot, event, host)?
            {
                continue;
            }
            if let Some((state, effects)) = self.ball.as_mut().zip(self.resource.ball.as_ref())
                && state.notify(effects, slot, event, host)?
            {
                continue;
            }
            if let Some(def) = self.resource.emitters.values().find(|e| e.handle == slot) {
                let mut p = self.parameters.view(host.parameters);
                def.notify(event, &mut p, &host.context())?;
                continue;
            }
            if let Some(mechanism) = self.mechanism.as_deref_mut() {
                mechanism.notify(
                    slot,
                    event,
                    &mut self.parameters.view(host.parameters),
                    host,
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn apply_activation(
        &mut self,
        slot: u32,
        active: bool,
        reset: bool,
        host: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        use DispatchTarget::*;
        let def = &self.resource;
        match self.dispatch(slot)? {
            Setup => self.setup.as_mut().unwrap().activate(active, reset),
            Sound => self.sound.as_mut().unwrap().activate(
                def.sound.as_ref().unwrap(),
                active,
                reset,
                host,
            )?,
            Music => self.music.as_mut().unwrap().activate(active, reset),
            Menu => self.menu.as_mut().unwrap().activate(
                def.menu.as_ref().unwrap(),
                slot,
                active,
                reset,
                host.key,
                &mut host.scene.borrow_mut(),
            ),
            Base(controller) => self.base.as_mut().unwrap().activate(
                controller,
                active,
                reset,
                &mut host.scene.borrow_mut(),
            ),
            Level(_) => self.level.as_mut().unwrap().activate(
                def.level_gameplay.as_ref().unwrap(),
                slot,
                active,
                reset,
                &mut host.scene.borrow_mut(),
            ),
            BallLightning | BallShadow | BallImpacts | BallFragments => self
                .ball
                .as_mut()
                .unwrap()
                .activate(def.ball.as_ref().unwrap(), slot, active, reset, host)?,
            MenuBackground => {
                let d = def.menu_background.as_ref().unwrap();
                let state = self.menu_background.as_mut().unwrap();
                if slot == d.initialize && reset {
                    state.release_sky(&mut host.scene.borrow_mut());
                }
                state.activate(d, slot, active, reset);
            }
            Opening => self.opening.as_mut().unwrap().activate(
                def.opening.as_ref().unwrap(),
                slot,
                active,
                reset,
            ),
            Emitter => self.emitters.get_mut(&slot).unwrap().activate(
                &def.emitters[&slot],
                active,
                reset,
                &mut self.parameters.view(host.parameters),
                &host.context(),
            )?,
            PendingReference => {
                let state = self.pending_references.get_mut(&slot).unwrap();
                state.active = active;
                state.requested |= reset;
            }
            Mechanism => self
                .mechanism
                .as_deref_mut()
                .expect("bound mechanism")
                .activate(
                    slot,
                    active,
                    reset,
                    &mut self.parameters.view(host.parameters),
                    host,
                )?,
        }
        Ok(())
    }

    pub(crate) fn dispatch(&self, slot: u32) -> Result<DispatchTarget> {
        self.resource
            .dispatch(slot)
            .ok_or_else(|| Error(format!("unknown native controller {slot}")))
    }

    pub(crate) fn fast_forward_sleep(&mut self, dispatch: DispatchTarget, skipped: u32) {
        if dispatch == DispatchTarget::Mechanism {
            self.mechanism
                .as_deref_mut()
                .expect("bound mechanism")
                .fast_forward_sleep(skipped);
        }
    }

    /// One mutable level state, one parameter view, no per-controller
    /// acquisition of the scene executor.
    pub(super) fn advance_level(
        &mut self,
        steps: &[super::tick::LevelStep],
        input: &dyn FrameInput,
        host: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let d = self.resource.level_gameplay.as_ref().expect("bound level");
        let state = self.level.as_mut().expect("bound level");
        let mut p = self.parameters.view(host.parameters);
        for step in steps {
            #[cfg(feature = "runtime-profile")]
            let _span = crate::profiling::script(host.key, step.slot, || {
                host.scene.borrow().object(step.actor.0).map_or_else(
                    |_| String::new(),
                    |o| String::from_utf8_lossy(&o.name).into_owned(),
                )
            });
            if !state.advance(step.system, d, input, &mut p, host)? {
                host.deactivate(step.actor);
            }
        }
        Ok(())
    }

    pub(crate) fn advance_dispatched(
        &mut self,
        dispatch: DispatchTarget,
        slot: u32,
        input: &dyn FrameInput,
        host: &mut ActionHost<'_, impl Host>,
    ) -> Result<StepOutcome> {
        let mut p = self.parameters.view(host.parameters);
        let definition = &self.resource;
        match dispatch {
            DispatchTarget::Setup => {
                let d = definition.setup.as_ref().unwrap();
                let state = self.setup.as_mut().unwrap();
                let active = state.advance(d, &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::Sound => {
                let d = definition.sound.as_ref().unwrap();
                let s = self.sound.as_mut().unwrap();
                let active = s.advance(d, input.delta_millis(), &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::Music => {
                let d = definition.music.as_ref().unwrap();
                let s = self.music.as_mut().unwrap();
                let active = s.advance(d, input.delta_millis(), &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::Menu => {
                let d = definition.menu.as_ref().unwrap();
                let s = self.menu.as_mut().unwrap();
                let active = s.advance(d, slot, input, &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::Base(controller) => {
                let d = definition.base.as_ref().unwrap();
                let state = self.base.as_mut().unwrap();
                let active = state.advance(d, controller, input, &p, host)?;
                if !active {
                    Ok(StepOutcome::Deactivate)
                } else if controller == crate::game::GameController::Flow && state.flow_is_dormant()
                {
                    Ok(StepOutcome::SleepUntilSignal)
                } else {
                    Ok(StepOutcome::Active)
                }
            }
            // Shared controllers must still check their live activity between owners.
            DispatchTarget::Level(system) => {
                let def = definition.level_gameplay.as_ref().expect("bound level");
                let state = self.level.as_mut().expect("bound level");
                Ok(if state.advance(system, def, input, &mut p, host)? {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::BallLightning => {
                let def = definition.ball.as_ref().unwrap();
                let state = self.ball.as_mut().unwrap();
                let active = state.advance_lightning(def, input.delta_millis(), &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::BallShadow => {
                let def = definition.ball.as_ref().unwrap();
                let state = self.ball.as_mut().unwrap();
                let active = state.advance_shadow(def, &p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::BallImpacts => {
                let def = definition.ball.as_ref().unwrap();
                let state = self.ball.as_mut().unwrap();
                let active = state.advance_impacts(def, input.delta_millis(), &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::BallFragments => {
                let def = definition.ball.as_ref().unwrap();
                let state = self.ball.as_mut().unwrap();
                let active =
                    state.advance_fragments(def, slot, input.delta_millis(), &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::MenuBackground => {
                let def = definition.menu_background.as_ref().unwrap();
                let state = self.menu_background.as_mut().unwrap();
                let active = state.advance(def, slot, input.delta_millis(), host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::Opening => {
                let def = definition.opening.as_ref().unwrap();
                let state = self.opening.as_mut().unwrap();
                let active = state.advance(def, slot, input.delta_millis(), &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::Emitter => {
                let state = self.emitters.get_mut(&slot).unwrap();
                let active =
                    state.advance(&definition.emitters[&slot], input, &mut p, &host.context())?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::PendingReference => {
                let state = self.pending_references.get_mut(&slot).unwrap();
                state.active = false;
                if std::mem::take(&mut state.requested) {
                    definition.references[&slot].bind(&mut p, host)?;
                }
                Ok(StepOutcome::Deactivate)
            }
            DispatchTarget::Mechanism => self
                .mechanism
                .as_deref_mut()
                .expect("bound mechanism")
                .tick(slot, input, &mut p, host),
        }
    }
}
