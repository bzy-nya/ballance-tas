//! Build the frame's ordered gameplay invocations at activation boundaries.
use super::{
    ControllerId, DispatchTarget, EntityId, Error, FrameInput, GameplayRuntimeStats, Host,
    InstanceId, Resources, Result, Runtime, Schedule, StepOutcome,
};
use crate::world::{NativeWorld, WorldSnapshot};
#[cfg(feature = "runtime-profile")]
use ballance_host::frame::Phase;
use std::collections::BTreeSet;
use std::sync::{Arc, Weak};

/// These are exactly the dependencies read when binding an invocation.
/// Weak handles keep allocation identities distinct across forks, and
/// Arc::make_mut dissociates them on write even for a single strong owner.
/// The cached keys also let dispatch borrow names without a per-actor copy.
struct PlanInputs {
    layout_epoch: u64,
    active: Weak<BTreeSet<u32>>,
    skipped: Weak<BTreeSet<u32>>,
    owners: Weak<Vec<u32>>,
    keys: Arc<Vec<Arc<str>>>,
}

impl PlanInputs {
    fn capture(runtime: &Runtime) -> Self {
        Self {
            layout_epoch: runtime.world.scene.borrow().activation_layout_epoch(),
            active: Arc::downgrade(&runtime.schedule.active),
            skipped: Arc::downgrade(&runtime.schedule.skipped_bodies),
            owners: Arc::downgrade(runtime.schedule.order.owner_set()),
            keys: runtime.resources.executors.keys.clone(),
        }
    }

    fn matches(&self, runtime: &Runtime) -> bool {
        self.layout_epoch == runtime.world.scene.borrow().activation_layout_epoch()
            && self.active.as_ptr() == Arc::as_ptr(&runtime.schedule.active)
            && self.skipped.as_ptr() == Arc::as_ptr(&runtime.schedule.skipped_bodies)
            && self.owners.as_ptr() == Arc::as_ptr(runtime.schedule.order.owner_set())
            && Arc::ptr_eq(&self.keys, &runtime.resources.executors.keys)
    }
}

#[derive(Default)]
pub(super) struct ExecutionPlan {
    inputs: Option<PlanInputs>,
    invocations: Vec<Invocation>,
    levels: Vec<LevelPass>,
}

/// Deadlines survive plan invalidation, snapshots and changes of owner.
#[derive(Clone, Copy, Debug)]
pub(super) enum Sleep {
    Signal,
    Until { start: u64, wake: u64 },
}

#[derive(Clone, Copy)]
pub(super) struct LevelStep {
    pub system: crate::level::LevelSystem,
    pub actor: ControllerId,
    #[cfg(feature = "runtime-profile")]
    pub slot: u32,
}

#[derive(Clone)]
struct LevelPass {
    executor: InstanceId,
    steps: Vec<LevelStep>,
}

#[derive(Clone, Copy)]
pub(super) struct BoundController {
    pub instance: InstanceId,
    pub actor: ControllerId,
    pub dispatch: DispatchTarget,
    pub local: u32,
}

#[derive(Clone, Copy)]
enum Invocation {
    Level(usize),
    Advance(BoundController),
    Retire(EntityId),
    // A shared root may have finished on an earlier owner in the same tick.
    Test {
        binding: BoundController,
        starts_owner: bool,
    },
    RetireIfQuiet(EntityId),
}

/// Mutable simulation state only. Execution plans are local, derived data.
#[derive(Clone)]
pub struct RuntimeSnapshot {
    world: WorldSnapshot,
    resources: Resources,
    schedule: Schedule,
    stats: GameplayRuntimeStats,
    frame: u64,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<RuntimeSnapshot>();
};

impl RuntimeSnapshot {
    pub fn frame(&self) -> u64 {
        self.frame
    }

    /// Consume this snapshot and construct a live `Runtime` on the current thread.
    pub fn into_runtime(self) -> Runtime {
        Runtime {
            plan: ExecutionPlan::default(),
            world: NativeWorld::from_snapshot(self.world),
            resources: self.resources,
            schedule: self.schedule,
            stats: self.stats,
            frame: self.frame,
            valid: true,
        }
    }

    /// Clone a live `Runtime` on the current thread without consuming this snapshot.
    pub fn to_runtime(&self) -> Runtime {
        self.clone().into_runtime()
    }
}

impl Runtime {
    /// Capture a thread-safe snapshot at a tick boundary.
    pub fn snapshot(&self) -> Result<RuntimeSnapshot> {
        self.check()?;
        Ok(RuntimeSnapshot {
            world: self.world.snapshot()?,
            resources: self.resources.clone(),
            schedule: self.schedule.clone(),
            stats: self.stats.clone(),
            frame: self.frame,
        })
    }

    /// Replace live state in place from a reusable thread-safe snapshot.
    pub fn restore_snapshot(&mut self, snapshot: &RuntimeSnapshot) -> Result<()> {
        self.world.restore_snapshot(&snapshot.world)?;
        self.resources.restore_from(&snapshot.resources);
        self.schedule.restore_from(&snapshot.schedule);
        self.stats.clone_from(&snapshot.stats);
        self.frame = snapshot.frame;
        self.valid = true;
        Ok(())
    }

    /// Fork at a tick boundary. Mutable simulation state is copied and scene definitions stay shared.
    pub fn fork(&self) -> Result<Self> {
        Ok(self.snapshot()?.into_runtime())
    }

    pub fn tick(
        &mut self,
        start_entry: bool,
        input: &dyn FrameInput,
        host: &mut impl Host,
    ) -> Result<()> {
        self.check()?;
        input.validate()?;
        if start_entry {
            self.start(host)?;
        }
        self.valid = false;
        self.schedule.contacts.clear();
        let mut frame = std::mem::take(&mut self.plan);
        if !self.resources.initialize.is_empty() {
            profile_phase!(Phase::InitializeResources, self.initialize(host))?;
        }
        if !self.world.headless_presentation() {
            profile_phase!(
                Phase::SampleDevicesAndMedia,
                self.world
                    .scene
                    .borrow_mut()
                    .sample_devices_and_media(input)
            );
        }
        // Per-frame hooks clear events even when the presentation layer is absent.
        host.preprocess(input, &self.world.scene, &self.world.values)?;
        if self.schedule.order.has_pending() || !self.schedule.scripts.is_empty() {
            profile_phase!(
                Phase::ApplyTransitions,
                self.apply_activation_requests(host)
            )?;
        }
        profile_phase!(
            Phase::RunGameplay,
            self.run_gameplay(&mut frame, input, host)
        )?;
        self.step_mechanisms(input.delta_millis());
        // The last tick's signals are visible through gameplay, including to
        // polling consumers. Only actual pending events require a dispatch.
        self.schedule.received.clear();
        if !self.schedule.outgoing.is_empty() {
            profile_phase!(Phase::DeliverMessages, self.dispatch_events())?;
        }
        profile_phase!(
            Phase::AdvancePhysics,
            host.postprocess(input, &self.world.scene, &self.world.values)
        )?;
        if host.has_commands() {
            profile_phase!(Phase::ApplyHostCommands, self.apply_commands(host))?;
        }
        // Freeze after every actor, including rewards ordered after the counter.
        self.world.game.run.finish_tick(&self.world.game.progress);
        self.schedule.order.release(self.world.scene.get_mut());
        if !self.schedule.destroy.is_empty()
            || !self.schedule.destroy_reusable.is_empty()
            || !self.schedule.destroy_dynamic.is_empty()
        {
            profile_phase!(Phase::RemoveDestroyed, self.remove_destroyed(host))?;
        }
        self.plan = frame;
        self.frame += 1;
        self.valid = true;
        Ok(())
    }
}

impl Runtime {
    /// Discard derived work only. This must not change any future tick.
    pub fn discard_execution_plan(&mut self) {
        self.plan.inputs = None;
    }

    /// Only actual invocations and activation requests consume a deadline.
    /// No executor indices or compiled dispatch targets are stored in the save.
    pub(super) fn take_sleeping_frames(&mut self, actor: u32) -> u32 {
        match self.schedule.sleeping.remove(&actor) {
            Some(Sleep::Until { start, .. }) => self.frame.saturating_sub(start + 1) as u32,
            _ => 0,
        }
    }

    fn prepare_gameplay_frame(&mut self, frame: &mut ExecutionPlan) -> Result<()> {
        if frame
            .inputs
            .as_ref()
            .is_some_and(|inputs| inputs.matches(self))
        {
            return Ok(());
        }
        let scene = self.world.scene.borrow();
        let invocations = &mut frame.invocations;
        invocations.clear();
        let levels = &mut frame.levels;
        levels.clear();
        let mut seen = BTreeSet::new();
        let mut repeated = BTreeSet::new();
        for &owner in self.schedule.order.owners() {
            for &actor in scene.object(owner)?.scripts() {
                if self.schedule.active.contains(&actor) && !seen.insert(actor) {
                    repeated.insert(actor);
                }
            }
        }
        for &owner in self.schedule.order.owners() {
            let start = invocations.len();
            let mut has_unconditional_advance = false;
            let mut has_skipped = false;
            for &actor in scene.object(owner)?.scripts() {
                if !self.schedule.active.contains(&actor) {
                    continue;
                }
                if self.schedule.skipped_bodies.contains(&actor) {
                    // Retain the original active owner in CK's unstable priority sort
                    // without visiting the suppressed script body every frame.
                    has_skipped = true;
                    has_unconditional_advance = true;
                    continue;
                }
                let effect = scene.object(actor)?;
                let executor = self
                    .resources
                    .executors
                    .index(&effect.resource)
                    .ok_or_else(|| Error("script resource is not loaded".into()))?;
                let dispatch = self.resources.executors.slots[executor.0]
                    .as_ref()
                    .ok_or_else(|| Error("script resource is not loaded".into()))?
                    .dispatch(effect.local)?;
                let binding = BoundController {
                    instance: executor,
                    actor: ControllerId(actor),
                    dispatch,
                    local: effect.local,
                };
                if repeated.contains(&actor) {
                    invocations.push(Invocation::Test {
                        binding,
                        starts_owner: invocations.len() == start,
                    });
                } else {
                    has_unconditional_advance = true;
                    if let DispatchTarget::Level(system) = dispatch {
                        // Only fold adjacent operations from this owner. An intervening
                        // mechanism or a shared controller is an ordering boundary.
                        let index = match invocations.last() {
                            Some(&Invocation::Level(i))
                                if invocations.len() > start && levels[i].executor == executor =>
                            {
                                i
                            }
                            _ => {
                                let i = levels.len();
                                levels.push(LevelPass {
                                    executor,
                                    steps: Vec::with_capacity(8),
                                });
                                invocations.push(Invocation::Level(i));
                                i
                            }
                        };
                        levels[index].steps.push(LevelStep {
                            system,
                            actor: binding.actor,
                            #[cfg(feature = "runtime-profile")]
                            slot: effect.local,
                        });
                        continue;
                    }
                    invocations.push(Invocation::Advance(binding));
                }
            }
            if start == invocations.len() && !has_skipped {
                invocations.push(Invocation::Retire(EntityId(owner)));
            } else if !has_unconditional_advance {
                // Only owners with all conditional invocations can be quiet.
                invocations.push(Invocation::RetireIfQuiet(EntityId(owner)));
            }
        }
        frame.inputs = Some(PlanInputs::capture(self));
        Ok(())
    }

    fn run_gameplay(
        &mut self,
        frame: &mut ExecutionPlan,
        input: &dyn FrameInput,
        host: &mut impl Host,
    ) -> Result<()> {
        self.prepare_gameplay_frame(frame)?;
        let keys = &frame.inputs.as_ref().expect("prepared plan").keys;
        let mut ran = false;
        let current_frame = self.frame;
        for idx in 0..frame.invocations.len() {
            match frame.invocations[idx] {
                Invocation::Level(index) => {
                    let pass = &frame.levels[index];
                    let mut instance = self.resources.executors.slots[pass.executor.0]
                        .take()
                        .ok_or_else(|| Error("missing active level".into()))?;
                    let result = Arc::make_mut(&mut instance).advance_level(
                        &pass.steps,
                        input,
                        &mut self.action_host(&keys[pass.executor.0], host),
                    );
                    self.resources.executors.slots[pass.executor.0] = Some(instance);
                    result?;
                }
                Invocation::Advance(binding) => {
                    let ControllerId(actor) = binding.actor;
                    match self.schedule.sleeping.get(&actor) {
                        Some(Sleep::Signal) => continue,
                        Some(Sleep::Until { wake, .. }) if current_frame < *wake => continue,
                        _ => {}
                    }
                    match self.advance_bound(binding, &keys[binding.instance.0], input, host)? {
                        StepOutcome::Active => {}
                        StepOutcome::SleepFrames(skip) => {
                            self.schedule.sleeping.insert(
                                actor,
                                Sleep::Until {
                                    start: current_frame,
                                    wake: current_frame + 1 + u64::from(skip),
                                },
                            );
                        }
                        StepOutcome::SleepUntilSignal => {
                            self.schedule.sleeping.insert(actor, Sleep::Signal);
                        }
                        StepOutcome::Deactivate => {}
                    }
                }
                Invocation::Test {
                    binding,
                    starts_owner,
                } => {
                    if starts_owner {
                        ran = false;
                    }
                    if self.schedule.active.contains(&binding.actor.0) {
                        ran = true;
                        self.advance_bound(binding, &keys[binding.instance.0], input, host)?;
                    }
                }
                Invocation::Retire(owner) => {
                    self.schedule
                        .change_owner(&self.world.scene.borrow(), owner.0, -1)?;
                }
                Invocation::RetireIfQuiet(owner) => {
                    if !ran {
                        self.schedule
                            .change_owner(&self.world.scene.borrow(), owner.0, -1)?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_reuses_exact_inputs_and_rejects_equal_length_branch_edits() {
        let mut runtime = Runtime::default();
        Arc::make_mut(&mut runtime.schedule.active).insert(1);
        let saved = runtime.snapshot().unwrap();
        let same = PlanInputs::capture(&runtime);
        runtime.restore_snapshot(&saved).unwrap();
        assert!(same.matches(&runtime));
        let mut branch = saved.to_runtime();
        Arc::make_mut(&mut branch.schedule.active).insert(2);
        let other = branch.snapshot().unwrap();
        let inputs = PlanInputs::capture(&branch);
        Arc::make_mut(&mut runtime.schedule.active).insert(3);
        assert!(!inputs.matches(&runtime));
        runtime.restore_snapshot(&other).unwrap();
        assert!(inputs.matches(&runtime));
        drop(other);
        drop(branch);
        // Even when no other strong reference survives, a write changes identity.
        Arc::make_mut(&mut runtime.schedule.active).remove(&2);
        assert!(!inputs.matches(&runtime));
        let bound = PlanInputs::capture(&runtime);
        drop(runtime.edit_world());
        assert!(!bound.matches(&runtime));
    }
}
