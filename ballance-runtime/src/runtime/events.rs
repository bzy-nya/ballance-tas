//! Scene roles are bound on load. Native rules address these roles directly.
//! Only the compatibility host can request a class-wide broadcast.
use super::{
    ActionHost, ControllerId, DispatchedSignal, EntityId, Host, NativeScene, Runtime, Signal,
    SignalTarget,
};
use crate::Result;
use crate::{GameplayAction, MechanismEvent, MechanismTrigger};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Role {
    Game,
    Gameplay,
    Sound,
    Balls,
}

/// Shared controllers that can be started by another system. Individual
/// map entities continue to use their instance-local bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Controller {
    Load,
    Progress,
    BuildLevel,
    Events,
    Ingame,
    Tutorial,
    Controls,
    Sectors,
    Sky,
    Storm,
    Scoreboard,
    Music,
    Lightning,
    Shadow,
    ResetPaper,
    ResetStone,
    ResetWood,
    IntroStart,
    IntroEnd,
    Home,
    Pause,
    GameOver,
    Score,
    NameEntry,
    HighScores,
    End,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Routes {
    game: Option<EntityId>,
    gameplay: Option<EntityId>,
    sound: Option<EntityId>,
    balls: Option<EntityId>,
    controllers: Arc<BTreeMap<Controller, ControllerId>>,
}

impl Routes {
    pub(super) fn restore_from(&mut self, source: &Self) {
        self.game = source.game;
        self.gameplay = source.gameplay;
        self.sound = source.sound;
        self.balls = source.balls;
        super::restore_shared(&mut self.controllers, &source.controllers);
    }

    pub(super) fn bind(&mut self, scene: &NativeScene, mapping: &[u32]) {
        use Controller::*;
        let resolve = |local: u32| {
            mapping
                .get(local as usize)
                .copied()
                .filter(|&id| id != 0)
                .map(EntityId)
        };
        let mut bind = |controller, local| {
            if let Some(id) = resolve(local) {
                Arc::make_mut(&mut self.controllers).insert(controller, ControllerId(id.0));
            }
        };
        if let Some(base) = &scene.base {
            self.game = resolve(base.owner);
            bind(Load, base.load);
            bind(Progress, base.show_progress);
        }
        if let Some(setup) = &scene.setup {
            bind(BuildLevel, setup.controller);
        }
        if let Some(level) = &scene.level_gameplay {
            self.gameplay = resolve(level.events.owner);
            bind(Events, level.events.controller);
            bind(Ingame, level.ingame.controller);
            bind(Tutorial, level.tutorial.controller);
            bind(Controls, level.controls.controller);
            bind(Sectors, level.sectors.controller);
            bind(Sky, level.weather.sky);
            bind(Storm, level.weather.storm);
            bind(Scoreboard, level.scoreboard.controller);
        }
        if let Some(sound) = &scene.sound {
            self.sound = resolve(sound.owner);
        }
        if let Some(music) = &scene.music {
            bind(Music, music.controller);
        }
        if let Some(ball) = &scene.ball {
            self.balls = resolve(ball.shadow.owner);
            bind(Lightning, ball.lightning.controller);
            bind(Shadow, ball.shadow.controller);
            for (kind, pieces) in [ResetPaper, ResetStone, ResetWood]
                .into_iter()
                .zip(&ball.fragments.pieces)
            {
                bind(kind, pieces.reset);
            }
        }
        if let Some(intro) = &scene.opening {
            bind(IntroStart, intro.play);
            bind(IntroEnd, intro.exit);
        }
        if let Some(menu) = &scene.menu {
            bind(Home, menu.navigation.home.controller);
            bind(Pause, menu.navigation.pause.controller);
            bind(GameOver, menu.dialogs.game_over);
            bind(Score, menu.score.controller);
            bind(NameEntry, menu.name_entry.controller);
            bind(HighScores, menu.high_scores.controller);
            bind(End, menu.navigation.end.controller);
        }
    }

    pub(super) fn unbind(&mut self, removed: &BTreeSet<u32>) {
        for slot in [
            &mut self.game,
            &mut self.gameplay,
            &mut self.sound,
            &mut self.balls,
        ] {
            if slot.is_some_and(|id| removed.contains(&id.0)) {
                *slot = None;
            }
        }
        if self.controllers.values().any(|id| removed.contains(&id.0)) {
            Arc::make_mut(&mut self.controllers).retain(|_, id| !removed.contains(&id.0));
        }
    }

    fn target(&self, role: Role) -> Option<EntityId> {
        match role {
            Role::Game => self.game,
            Role::Gameplay => self.gameplay,
            Role::Sound => self.sound,
            Role::Balls => self.balls,
        }
    }
}

impl<R: Host> ActionHost<'_, R> {
    pub(crate) fn controller(&self, controller: Controller) -> Option<u32> {
        self.schedule
            .routes
            .controllers
            .get(&controller)
            .map(|id| id.0)
    }

    pub(crate) fn set_controller(
        &mut self,
        controller: Controller,
        active: bool,
        reset: bool,
    ) -> Result<Option<u32>> {
        let target = self.controller(controller);
        if let Some(id) = target {
            self.request(id, active, reset, active)?;
        }
        Ok(target)
    }

    pub(crate) fn start_controller(&mut self, controller: Controller) -> Result<Option<u32>> {
        self.set_controller(controller, true, true)
    }

    pub(crate) fn reset_pieces(&mut self) -> Result<()> {
        // Reset order differs from the prewarm order in the ball definition.
        for kind in [
            Controller::ResetPaper,
            Controller::ResetWood,
            Controller::ResetStone,
        ] {
            self.start_controller(kind)?;
        }
        Ok(())
    }

    pub(crate) fn notify(&mut self, role: Role, kind: Signal) {
        if let Some(target) = self.schedule.routes.target(role) {
            self.send_to(kind, target.0);
        }
    }

    /// Keep authored recipient overrides, including absent or repeated targets.
    /// Rules run once, after the built-in requests. Actions cannot recursively
    /// produce a new contact in the same frame.
    pub(crate) fn trigger(
        &mut self,
        trigger: MechanismTrigger,
        source: Option<crate::FixtureId>,
        targets: impl IntoIterator<Item = Option<u32>>,
    ) {
        use MechanismTrigger::*;
        let kind = match trigger {
            CheckpointTouched => Signal::CheckpointReached,
            FinishBoarded => Signal::LevelFinish,
            ExtraLifePickedUp => Signal::LifeUp,
            CrystalHit | CrystalPiecesCollected => Signal::Extrapoint,
        };
        for target in targets.into_iter().flatten() {
            self.send_to(kind, target);
        }
        let level = self.level();
        let event = MechanismEvent {
            level: level.level_id,
            sector: level.sector,
            source,
            trigger,
        };
        self.schedule.contacts.push(event);
        for rule in self.resources.map_rules.iter() {
            if rule.matches(event) {
                self.schedule
                    .routes
                    .enqueue(rule.action, &mut self.schedule.outgoing);
            }
        }
    }
}

impl Routes {
    fn enqueue(&self, action: GameplayAction, out: &mut Vec<DispatchedSignal>) {
        let (kind, audio) = match action {
            GameplayAction::GrantLife => (Signal::LifeUp, true),
            GameplayAction::SetBallControl(true) => (Signal::BallNavActivate, true),
            GameplayAction::SetBallControl(false) => (Signal::BallNavDeactivate, true),
            GameplayAction::SetCameraControl(true) => (Signal::CamNavActivate, false),
            GameplayAction::SetCameraControl(false) => (Signal::CamNavDeactivate, false),
        };
        if let Some(owner) = self.gameplay {
            out.push(DispatchedSignal::single(kind, owner.0));
        }
        if audio && let Some(owner) = self.sound {
            out.push(DispatchedSignal::single(kind, owner.0));
        }
    }
}

impl Runtime {
    /// Extensions see a single post-gameplay sample. Enqueued actions follow
    /// built-in contacts and declarative rules in registration order.
    pub(super) fn step_mechanisms(&mut self, delta_ms: f32) {
        if self.resources.mechanisms.is_empty() {
            return;
        }
        let progress = self.level_progress();
        let count = self.fixture_count();
        let ball_position = progress.active_ball.and_then(|id| {
            let scene = self.world.scene.borrow();
            scene.matrix(id).ok().map(|m| [m[3][0], m[3][1], m[3][2]])
        });
        let schedule = &mut self.schedule;
        let frame = crate::game::extensions::MechanismFrame {
            frame: self.frame,
            delta_ms,
            progress,
            ball_position,
            contacts: &schedule.contacts,
        };
        for (def, state) in self
            .resources
            .mechanisms
            .iter()
            .zip(&mut self.world.game.mechanisms)
        {
            let spec = &def.spec;
            let enabled = progress.ready
                && progress.fixtures_enabled
                && progress.result.is_none()
                && progress.active_ball.is_some()
                && progress.level_id == spec.level
                && spec.sector.is_none_or(|s| s == progress.sector)
                && spec.source.is_none_or(|id| (id.0 as usize) < count);
            state.step(def, enabled, &frame, &mut |action| {
                schedule.routes.enqueue(action, &mut schedule.outgoing)
            });
        }
    }

    /// Commit in emission order, after all gameplay and before physics. A
    /// listener can become runnable here but cannot run again until next tick.
    pub(super) fn dispatch_events(&mut self) -> Result<()> {
        let scene = self.world.scene.borrow();
        let schedule = &mut self.schedule;
        self.stats.signals_sent += schedule.outgoing.len() as u64;
        for signal in schedule.outgoing.drain(..) {
            let mut deliver = |id| {
                let Ok(recipient) = scene.object(id) else {
                    return;
                };
                self.stats.signal_deliveries += 1;
                schedule.received.entry(id).or_default().push(signal.kind);
                let Some(executor) = self.resources.executors.get_mut(&recipient.resource) else {
                    return;
                };
                let Some(controller) = executor.receive_signal(recipient.local, signal.kind) else {
                    return;
                };
                let live = scene.resources[&recipient.resource].mapping[controller as usize];
                if schedule.suppressed.contains(&live) {
                    return;
                }
                if schedule.active.contains(&live) {
                    if matches!(
                        schedule.sleeping.get(&live),
                        Some(super::tick::Sleep::Signal)
                    ) {
                        schedule.sleeping.remove(&live);
                    }
                } else {
                    Arc::make_mut(&mut schedule.active).insert(live);
                }
            };
            match signal.target {
                SignalTarget::Single(id) => deliver(id),
                SignalTarget::Group(id) => {
                    for &member in &scene.object(id)?.group {
                        deliver(member);
                    }
                    deliver(id);
                }
                SignalTarget::Broadcast(class) => {
                    self.stats.class_broadcasts += 1;
                    for object in scene.objects() {
                        if ballance_host::scene::value::is_child_class(object.class, class) {
                            deliver(object.id);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
