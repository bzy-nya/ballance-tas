//! Live state of one loaded or copied scene.
use super::ActionHost;
use crate::{
    Error, FrameInput, Result,
    game::BaseState,
    host::{Host, Lifecycle},
    level::{LevelState, setup::SetupState},
    mechanism::{
        extra_life::{ExtraLife, LifeState},
        fan::{Fan, FanState},
        finish::{BalloonState, FinishBalloon},
        moving_fixture::{FixtureState, MovingFixture},
        platform::{Platform, PlatformState},
        point::{PointCrystal, PointState},
        transformation::{Transformation, TransformationState},
    },
    scene::{Mechanism, NativeScene},
};
use ballance_host::scene::{
    SceneContext,
    parameters::{NativeParameters, ParameterGraph},
};
use std::sync::Arc;

#[derive(Clone)]
enum ActiveMechanism {
    Platform(Arc<Platform>, PlatformState),
    Fixture(Arc<MovingFixture>, FixtureState),
    Finish(Arc<FinishBalloon>, BalloonState),
    Transformation(Arc<Transformation>, TransformationState),
    Life(Arc<ExtraLife>, LifeState),
    Point(Arc<PointCrystal>, PointState),
    Fan(Arc<Fan>, FanState),
}

impl ActiveMechanism {
    fn new(def: &Mechanism) -> Self {
        match def {
            Mechanism::Platform(d) => Self::Platform(d.clone(), PlatformState::new(d)),
            Mechanism::MovingFixture(d) => Self::Fixture(d.clone(), FixtureState::default()),
            Mechanism::Finish(d) => Self::Finish(d.clone(), BalloonState::new(d)),
            Mechanism::Transformation(d) => {
                Self::Transformation(d.clone(), TransformationState::default())
            }
            Mechanism::ExtraLife(d) => Self::Life(d.clone(), LifeState::new()),
            Mechanism::PointCrystal(d) => Self::Point(d.clone(), PointState::default()),
            Mechanism::Fan(d) => Self::Fan(d.clone(), FanState::new(d)),
        }
    }

    fn is_active(&self, actor: u32) -> bool {
        match self {
            Self::Platform(d, s) => actor == d.controller && s.active,
            Self::Fixture(d, s) => actor == d.controller && s.active,
            Self::Finish(d, s) => actor == d.controller && s.active,
            Self::Transformation(d, s) => actor == d.controller && s.active,
            Self::Point(d, s) => actor == d.controller && s.active,
            Self::Life(d, s) => s.active(d, actor),
            Self::Fan(d, s) => s.active(d, actor),
        }
    }
}
#[derive(Clone)]
struct ReferenceState {
    active: bool,
    requested: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DispatchTarget {
    Setup,
    Sound,
    Music,
    Menu,
    Base(u8),
    LevelIngame,
    LevelTutorial,
    LevelScoreboard,
    LevelEvents,
    LevelSectors,
    LevelControls,
    LevelWeatherSky,
    LevelWeatherStorm,
    BallLightning,
    BallShadow,
    BallImpacts,
    BallFragments,
    MenuBackground,
    Opening,
    Emitter,
    PendingReference,
    MechanismPlatform,
    MechanismFixture,
    MechanismFinish,
    MechanismTransformation,
    MechanismPoint,
    MechanismLifeController,
    MechanismLifeAnimation,
    MechanismFan,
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
    fn from_active_or_sleep(active: bool, sleep: u32) -> Self {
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
        #[inline]
        fn restore_opt_box<T: Clone>(dst: &mut Option<Box<T>>, src: &Option<Box<T>>) {
            match (dst.as_mut(), src.as_ref()) {
                (Some(d), Some(s)) => (**d).clone_from(s),
                (None, None) => {}
                _ => dst.clone_from(src),
            }
        }
        self.status_sprite = src.status_sprite;
        if !Arc::ptr_eq(&self.resource, &src.resource) {
            self.resource = Arc::clone(&src.resource);
        }
        self.parameters.restore_from(&src.parameters);
        restore_opt_box(&mut self.mechanism, &src.mechanism);
        restore_opt_box(&mut self.ball, &src.ball);
        restore_opt_box(&mut self.level, &src.level);
        restore_opt_box(&mut self.setup, &src.setup);
        if self.menu.is_some() || src.menu.is_some() {
            self.menu.clone_from(&src.menu);
        }
        restore_opt_box(&mut self.music, &src.music);
        restore_opt_box(&mut self.sound, &src.sound);
        restore_opt_box(&mut self.base, &src.base);
        restore_opt_box(&mut self.menu_background, &src.menu_background);
        restore_opt_box(&mut self.opening, &src.opening);
        if !self.emitters.is_empty() || !src.emitters.is_empty() {
            self.emitters.clone_from(&src.emitters);
        }
        if !self.pending_references.is_empty() || !src.pending_references.is_empty() {
            self.pending_references.clone_from(&src.pending_references);
        }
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
        matches!(self.mechanism.as_deref(), Some(ActiveMechanism::Point(_, s)) if s.initialized())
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
        match self.mechanism.as_deref() {
            Some(ActiveMechanism::Fan(d, _)) => slots.extend(d.handles()),
            Some(ActiveMechanism::Fixture(d, _)) => slots.extend(d.handles()),
            Some(ActiveMechanism::Finish(d, _)) => slots.extend(d.handles()),
            Some(ActiveMechanism::Point(d, _)) => {
                slots.insert(d.pieces_handle);
            }
            _ => {}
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
            match self.mechanism.as_deref_mut() {
                Some(ActiveMechanism::Fixture(d, _)) => d.release_selected(event, [slot], host)?,
                Some(ActiveMechanism::Finish(d, _)) => d.release(event, [slot], host)?,
                Some(ActiveMechanism::Fan(d, _)) => {
                    let mut p = self.parameters.view(host.parameters);
                    d.notify(slot, event, &mut p, host)?
                }
                Some(ActiveMechanism::Point(d, s)) if slot == d.pieces_handle => {
                    s.notify(event, host)?
                }
                _ => {}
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
        if let Some((d, state)) = self.resource.setup.as_ref().zip(self.setup.as_mut())
            && slot == d.controller
        {
            state.activate(active, reset);
            return Ok(());
        }
        if let Some((d, s)) = self.resource.sound.as_ref().zip(self.sound.as_mut())
            && d.controller == slot
        {
            return s.activate(d, active, reset, host);
        }
        if let Some((d, s)) = self.resource.music.as_ref().zip(self.music.as_mut())
            && d.controller == slot
        {
            s.activate(active, reset);
            return Ok(());
        }
        if let Some((d, s)) = self.resource.menu.as_ref().zip(self.menu.as_mut())
            && d.controllers().contains(&slot)
        {
            s.activate(
                d,
                slot,
                active,
                reset,
                host.key,
                &mut host.scene.borrow_mut(),
            );
            return Ok(());
        }
        if let Some((d, state)) = self.resource.base.as_ref().zip(self.base.as_mut())
            && d.controllers().contains(&slot)
        {
            state.activate(d, slot, active, reset, &mut host.scene.borrow_mut());
            return Ok(());
        }
        if let Some((state, def)) = self
            .level
            .as_mut()
            .zip(self.resource.level_gameplay.as_ref())
            && def.controllers().contains(&slot)
        {
            state.activate(def, slot, active, reset, &mut host.scene.borrow_mut());
            return Ok(());
        }
        if let Some((state, def)) = self.ball.as_mut().zip(self.resource.ball.as_ref())
            && def.actors().any(|id| id == slot)
        {
            return state.activate(def, slot, active, reset, host);
        }
        if let Some((state, def)) = self
            .menu_background
            .as_mut()
            .zip(self.resource.menu_background.as_ref())
            && def.actors().contains(&slot)
        {
            if slot == def.initialize && reset {
                state.release_sky(&mut host.scene.borrow_mut());
            }
            state.activate(def, slot, active, reset);
            return Ok(());
        }
        if let Some((state, def)) = self.opening.as_mut().zip(self.resource.opening.as_ref())
            && def.actors().contains(&slot)
        {
            state.activate(def, slot, active, reset);
            return Ok(());
        }
        if let Some(state) = self.emitters.get_mut(&slot) {
            let mut p = self.parameters.view(host.parameters);
            return state.activate(
                &self.resource.emitters[&slot],
                active,
                reset,
                &mut p,
                &host.context(),
            );
        }
        if let Some(state) = self.pending_references.get_mut(&slot) {
            state.active = active;
            state.requested |= reset;
            return Ok(());
        }
        if let Some(m) = self.mechanism.as_deref_mut() {
            if !self.resource.is_entry(slot) {
                return Err(Error("unknown mechanism controller".into()));
            }
            match m {
                ActiveMechanism::Platform(_, s) => s.activate(active, reset),
                ActiveMechanism::Fixture(d, s) => s.activate(active, reset, d, host)?,
                ActiveMechanism::Finish(d, s) => s.activate(d, active, reset, host)?,
                ActiveMechanism::Transformation(_, s) => s.activate(active, reset),
                ActiveMechanism::Point(_, s) => s.activate(active, reset, host)?,
                ActiveMechanism::Life(d, s) => s.activate(d, slot, active, reset)?,
                ActiveMechanism::Fan(d, s) => {
                    let mut p = self.parameters.view(host.parameters);
                    s.activate(d, slot, active, reset, &mut p, host)?
                }
            }
            return Ok(());
        }
        Err(Error(format!("unknown native controller {slot}")))
    }

    pub(crate) fn classify(&self, slot: u32) -> Result<DispatchTarget> {
        let definition = &self.resource;
        if let Some(d) = definition.setup.as_ref()
            && self.setup.is_some()
            && slot == d.controller
        {
            return Ok(DispatchTarget::Setup);
        }
        if let Some(d) = definition.sound.as_ref()
            && self.sound.is_some()
            && d.controller == slot
        {
            return Ok(DispatchTarget::Sound);
        }
        if let Some(d) = definition.music.as_ref()
            && self.music.is_some()
            && d.controller == slot
        {
            return Ok(DispatchTarget::Music);
        }
        if let Some(d) = definition.menu.as_ref()
            && self.menu.is_some()
            && d.controllers().contains(&slot)
        {
            return Ok(DispatchTarget::Menu);
        }
        if let Some(d) = definition.base.as_ref()
            && self.base.is_some()
            && let Some(index) = d.controllers().iter().position(|&c| c == slot)
        {
            return Ok(DispatchTarget::Base(index as u8));
        }
        if let Some(def) = definition.level_gameplay.as_ref()
            && self.level.is_some()
            && def.controllers().contains(&slot)
        {
            return Ok(if slot == def.ingame.controller {
                DispatchTarget::LevelIngame
            } else if slot == def.tutorial.controller {
                DispatchTarget::LevelTutorial
            } else if slot == def.scoreboard.controller {
                DispatchTarget::LevelScoreboard
            } else if slot == def.events.controller {
                DispatchTarget::LevelEvents
            } else if slot == def.sectors.controller {
                DispatchTarget::LevelSectors
            } else if slot == def.controls.controller {
                DispatchTarget::LevelControls
            } else if slot == def.weather.sky {
                DispatchTarget::LevelWeatherSky
            } else {
                DispatchTarget::LevelWeatherStorm
            });
        }
        if let Some(def) = definition.ball.as_ref()
            && self.ball.is_some()
            && def.actors().any(|id| id == slot)
        {
            return Ok(if slot == def.lightning.controller {
                DispatchTarget::BallLightning
            } else if slot == def.shadow.controller {
                DispatchTarget::BallShadow
            } else if slot == def.impacts.controller {
                DispatchTarget::BallImpacts
            } else {
                DispatchTarget::BallFragments
            });
        }
        if let Some(def) = definition.menu_background.as_ref()
            && self.menu_background.is_some()
            && def.actors().contains(&slot)
        {
            return Ok(DispatchTarget::MenuBackground);
        }
        if let Some(def) = definition.opening.as_ref()
            && self.opening.is_some()
            && def.actors().contains(&slot)
        {
            return Ok(DispatchTarget::Opening);
        }
        if self.emitters.contains_key(&slot) {
            return Ok(DispatchTarget::Emitter);
        }
        if self.pending_references.contains_key(&slot) {
            return Ok(DispatchTarget::PendingReference);
        }
        if let Some(m) = self.mechanism.as_deref() {
            if !definition.is_entry(slot) {
                return Err(Error("unknown mechanism controller".into()));
            }
            return Ok(match m {
                ActiveMechanism::Platform(_, _) => DispatchTarget::MechanismPlatform,
                ActiveMechanism::Fixture(_, _) => DispatchTarget::MechanismFixture,
                ActiveMechanism::Finish(_, _) => DispatchTarget::MechanismFinish,
                ActiveMechanism::Transformation(_, _) => DispatchTarget::MechanismTransformation,
                ActiveMechanism::Point(_, _) => DispatchTarget::MechanismPoint,
                ActiveMechanism::Life(d, _) => {
                    if slot == d.animation {
                        DispatchTarget::MechanismLifeAnimation
                    } else {
                        DispatchTarget::MechanismLifeController
                    }
                }
                ActiveMechanism::Fan(_, _) => DispatchTarget::MechanismFan,
            });
        }
        Err(Error(format!("unknown native controller {slot}")))
    }

    pub(crate) fn fast_forward_sleep(&mut self, dispatch: DispatchTarget, skipped: u32) {
        match dispatch {
            DispatchTarget::MechanismPoint => {
                if let Some(ActiveMechanism::Point(_, s)) = self.mechanism.as_deref_mut() {
                    s.fast_forward_sleep(skipped);
                }
            }
            DispatchTarget::MechanismLifeController => {
                if let Some(ActiveMechanism::Life(_, s)) = self.mechanism.as_deref_mut() {
                    s.fast_forward_sleep(skipped);
                }
            }
            DispatchTarget::MechanismPlatform => {
                if let Some(ActiveMechanism::Platform(_, s)) = self.mechanism.as_deref_mut() {
                    s.fast_forward_sleep(skipped);
                }
            }
            DispatchTarget::MechanismFinish => {
                if let Some(ActiveMechanism::Finish(_, s)) = self.mechanism.as_deref_mut() {
                    s.fast_forward_sleep(skipped);
                }
            }
            DispatchTarget::MechanismFixture => {
                if let Some(ActiveMechanism::Fixture(_, s)) = self.mechanism.as_deref_mut() {
                    s.fast_forward_sleep(skipped);
                }
            }
            DispatchTarget::MechanismFan => {
                if let Some(ActiveMechanism::Fan(_, s)) = self.mechanism.as_deref_mut() {
                    s.fast_forward_controller_sleep(skipped);
                }
            }
            _ => {}
        }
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
            DispatchTarget::Base(index) => {
                let d = definition.base.as_ref().unwrap();
                let state = self.base.as_mut().unwrap();
                let active = state.advance_by_index(d, index as usize, slot, input, &p, host)?;
                if !active {
                    Ok(StepOutcome::Deactivate)
                } else if index == 7 && state.flow_is_dormant() {
                    Ok(StepOutcome::SleepUntilSignal)
                } else {
                    Ok(StepOutcome::Active)
                }
            }
            DispatchTarget::LevelIngame => {
                let def = definition.level_gameplay.as_ref().unwrap();
                let state = self.level.as_mut().unwrap();
                let active = state.advance_ingame(def, input, &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::LevelTutorial => {
                let def = definition.level_gameplay.as_ref().unwrap();
                let state = self.level.as_mut().unwrap();
                let active = state.advance_tutorial(def, input, &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::LevelScoreboard => {
                let def = definition.level_gameplay.as_ref().unwrap();
                let state = self.level.as_mut().unwrap();
                let active = state.advance_scoreboard(def, input, &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::LevelEvents => {
                let def = definition.level_gameplay.as_ref().unwrap();
                let state = self.level.as_mut().unwrap();
                let active = state.advance_events(def, input, &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::LevelSectors => {
                let def = definition.level_gameplay.as_ref().unwrap();
                let state = self.level.as_mut().unwrap();
                let active = state.advance_sectors(def, &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::LevelControls => {
                let def = definition.level_gameplay.as_ref().unwrap();
                let state = self.level.as_mut().unwrap();
                let active = state.advance_controls(def, &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::LevelWeatherSky | DispatchTarget::LevelWeatherStorm => {
                let def = definition.level_gameplay.as_ref().unwrap();
                let state = self.level.as_mut().unwrap();
                let active = state.advance_weather(def, slot, input, &mut p, host)?;
                Ok(if active {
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
            DispatchTarget::MechanismPlatform => {
                let Some(ActiveMechanism::Platform(d, s)) = self.mechanism.as_deref_mut() else {
                    unreachable!()
                };
                let active = s.advance(d, &mut p, host)?;
                Ok(StepOutcome::from_active_or_sleep(active, s.sleep_frames()))
            }
            DispatchTarget::MechanismFixture => {
                let Some(ActiveMechanism::Fixture(d, s)) = self.mechanism.as_deref_mut() else {
                    unreachable!()
                };
                let active = s.advance(d, input.delta_millis(), &mut p, host)?;
                Ok(StepOutcome::from_active_or_sleep(active, s.sleep_frames()))
            }
            DispatchTarget::MechanismFinish => {
                let Some(ActiveMechanism::Finish(d, s)) = self.mechanism.as_deref_mut() else {
                    unreachable!()
                };
                let active = s.advance(d, input.delta_millis(), &mut p, host)?;
                Ok(StepOutcome::from_active_or_sleep(active, s.sleep_frames()))
            }
            DispatchTarget::MechanismTransformation => {
                let Some(ActiveMechanism::Transformation(d, s)) = self.mechanism.as_deref_mut()
                else {
                    unreachable!()
                };
                let active = s.advance(d, input.delta_millis(), &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::MechanismPoint => {
                let Some(ActiveMechanism::Point(d, s)) = self.mechanism.as_deref_mut() else {
                    unreachable!()
                };
                let active = s.advance(d, input.delta_millis(), &mut p, host)?;
                Ok(StepOutcome::from_active_or_sleep(active, s.sleep_frames()))
            }
            DispatchTarget::MechanismLifeController => {
                let Some(ActiveMechanism::Life(d, s)) = self.mechanism.as_deref_mut() else {
                    unreachable!()
                };
                let active = s.advance(d, slot, input.delta_millis(), &mut p, host)?;
                Ok(StepOutcome::from_active_or_sleep(active, s.sleep_frames()))
            }
            DispatchTarget::MechanismLifeAnimation => {
                let Some(ActiveMechanism::Life(d, s)) = self.mechanism.as_deref_mut() else {
                    unreachable!()
                };
                let active = s.advance(d, slot, input.delta_millis(), &mut p, host)?;
                Ok(if active {
                    StepOutcome::Active
                } else {
                    StepOutcome::Deactivate
                })
            }
            DispatchTarget::MechanismFan => {
                let Some(ActiveMechanism::Fan(d, s)) = self.mechanism.as_deref_mut() else {
                    unreachable!()
                };
                let active = s.advance(d, slot, input, &mut p, host)?;
                let sleep = if slot == d.controller {
                    s.controller_sleep_frames()
                } else {
                    0
                };
                Ok(StepOutcome::from_active_or_sleep(active, sleep))
            }
        }
    }
}
