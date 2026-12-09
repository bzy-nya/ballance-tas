//! Build the frame's ordered gameplay invocations at activation boundaries.
use super::{
    DispatchTarget, Error, FrameInput, GameplayRuntimeStats, Host, Resources, Result, Runtime,
    Schedule, StepOutcome,
};
use crate::world::{NativeWorld, WorldSnapshot};
#[cfg(feature = "runtime-profile")]
use ballance_host::frame::Phase;
use std::collections::BTreeSet;
use std::sync::Arc;

#[derive(Clone, Default)]
pub(super) struct Frame {
    valid: bool,
    layout_revision: u64,
    schedule_revision: u64,
    invocations: Arc<Vec<Invocation>>,
}

impl Frame {
    pub(super) fn restore_from(&mut self, src: &Self) {
        self.valid = src.valid;
        self.layout_revision = src.layout_revision;
        self.schedule_revision = src.schedule_revision;
        if !Arc::ptr_eq(&self.invocations, &src.invocations) {
            if let Some(dst) = Arc::get_mut(&mut self.invocations) {
                dst.clone_from(&src.invocations);
            } else {
                self.invocations = Arc::clone(&src.invocations);
            }
        }
    }

    pub(super) fn wake_signal_sleepers(&mut self) {
        if !self.invocations.iter().any(|inv| {
            matches!(
                inv,
                Invocation::Advance {
                    wake_frame: u64::MAX,
                    ..
                }
            )
        }) {
            return;
        }
        for inv in Arc::make_mut(&mut self.invocations) {
            if let Invocation::Advance {
                wake_frame,
                sleep_start,
                ..
            } = inv
                && *wake_frame == u64::MAX
            {
                *wake_frame = 0;
                *sleep_start = 0;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Invocation {
    Advance {
        executor: usize,
        dispatch: DispatchTarget,
        slot: u32,
        actor: u32,
        sleep_start: u64,
        wake_frame: u64,
    },
    Retire(u32),
    // A binding shared by more than one owner must be checked again after
    // earlier invocations have had a chance to finish it.
    Test {
        executor: usize,
        dispatch: DispatchTarget,
        slot: u32,
        actor: u32,
        starts_owner: bool,
    },
    RetireIfQuiet(u32),
}

/// Thread-safe snapshot of a native `Runtime` at a tick boundary.
/// Scene definitions and parameter slot mappings stay shared through `Arc`,
/// while live state is stored without `Rc`/`RefCell`.
#[derive(Clone)]
pub struct RuntimeSnapshot {
    gameplay_frame: Frame,
    world: WorldSnapshot,
    resources: Resources,
    schedule: Schedule,
    progress: crate::game::LevelProgress,
    settings: crate::game::GameSettings,
    stats: GameplayRuntimeStats,
    scheduled_objects: Arc<Vec<u32>>,
    schedule_revision: u64,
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
            gameplay_frame: self.gameplay_frame,
            world: NativeWorld::from_snapshot(self.world),
            resources: self.resources,
            schedule: self.schedule,
            progress: self.progress,
            settings: self.settings,
            stats: self.stats,
            scheduled_objects: self.scheduled_objects,
            schedule_revision: self.schedule_revision,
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
            gameplay_frame: self.gameplay_frame.clone(),
            world: self.world.snapshot()?,
            resources: self.resources.clone(),
            schedule: self.schedule.clone(),
            progress: self.progress.clone(),
            settings: self.settings.clone(),
            stats: self.stats.clone(),
            scheduled_objects: self.scheduled_objects.clone(),
            schedule_revision: self.schedule_revision,
            frame: self.frame,
        })
    }

    /// Replace live state in place from a reusable thread-safe snapshot.
    pub fn restore_snapshot(&mut self, snapshot: &RuntimeSnapshot) -> Result<()> {
        self.world.restore_snapshot(&snapshot.world)?;
        self.resources.restore_from(&snapshot.resources);
        self.schedule.restore_from(&snapshot.schedule);
        self.progress.clone_from(&snapshot.progress);
        self.settings.clone_from(&snapshot.settings);
        self.stats.clone_from(&snapshot.stats);
        if !Arc::ptr_eq(&self.scheduled_objects, &snapshot.scheduled_objects) {
            if let Some(dst) = Arc::get_mut(&mut self.scheduled_objects) {
                dst.clone_from(&snapshot.scheduled_objects);
            } else {
                self.scheduled_objects = Arc::clone(&snapshot.scheduled_objects);
            }
        }
        self.gameplay_frame.restore_from(&snapshot.gameplay_frame);
        self.schedule_revision = snapshot.schedule_revision;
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
        let mut frame = std::mem::take(&mut self.gameplay_frame);
        if !self.resources.initialize.is_empty() {
            profile_phase!(Phase::InitializeResources, self.initialize(host))?;
        }
        profile_phase!(
            Phase::SampleDevicesAndMedia,
            self.sample_devices(input, host)
        )?;
        if !self.schedule.objects.is_empty() || !self.schedule.scripts.is_empty() {
            profile_phase!(
                Phase::ApplyTransitions,
                self.apply_activation_requests(&mut frame, host)
            )?;
        }
        profile_phase!(
            Phase::RunGameplay,
            self.run_gameplay(&mut frame, input, host)
        )?;
        if !self.schedule.received.is_empty() || !self.schedule.outgoing.is_empty() {
            profile_phase!(Phase::DeliverMessages, self.post_messages(&mut frame))?;
        }
        profile_phase!(
            Phase::AdvancePhysics,
            host.postprocess(input, &self.world.scene, &self.world.values)
        )?;
        if host.has_commands() {
            profile_phase!(Phase::ApplyHostCommands, self.apply_commands(host))?;
        }
        if !self.schedule.destroy.is_empty()
            || !self.schedule.destroy_reusable.is_empty()
            || !self.schedule.destroy_dynamic.is_empty()
        {
            profile_phase!(Phase::RemoveDestroyed, self.remove_destroyed(host))?;
        }
        self.gameplay_frame = frame;
        self.frame += 1;
        self.valid = true;
        Ok(())
    }
}

impl Runtime {
    pub(super) fn flush_sleeping_frames(&mut self, frame: &mut Frame) {
        if !frame
            .invocations
            .iter()
            .any(|inv| matches!(inv, Invocation::Advance { wake_frame, .. } if *wake_frame != 0))
        {
            return;
        }
        for inv in Arc::make_mut(&mut frame.invocations) {
            if let Invocation::Advance {
                executor,
                dispatch,
                actor,
                sleep_start,
                wake_frame,
                ..
            } = inv
                && *wake_frame != 0
            {
                if *wake_frame != u64::MAX && self.schedule.active.contains(actor) {
                    let skipped = self.frame.saturating_sub(*sleep_start + 1) as u32;
                    if skipped > 0
                        && let Some(exec) = self.resources.executors.slots[*executor].as_mut()
                    {
                        std::sync::Arc::make_mut(exec).fast_forward_sleep(*dispatch, skipped);
                    }
                }
                *wake_frame = 0;
                *sleep_start = 0;
            }
        }
    }

    fn prepare_gameplay_frame(&mut self, frame: &mut Frame) -> Result<()> {
        let layout_revision = self.world.scene.borrow().activation_layout_revision();
        if frame.valid
            && frame.layout_revision == layout_revision
            && frame.schedule_revision == self.schedule_revision
        {
            return Ok(());
        }
        self.flush_sleeping_frames(frame);
        let scene = self.world.scene.borrow();
        let invocations = Arc::make_mut(&mut frame.invocations);
        invocations.clear();
        let mut seen = BTreeSet::new();
        let mut repeated = BTreeSet::new();
        for &owner in self.scheduled_objects.iter() {
            for &actor in &scene.object(owner)?.scripts {
                if self.schedule.active.contains(&actor) && !seen.insert(actor) {
                    repeated.insert(actor);
                }
            }
        }
        for &owner in self.scheduled_objects.iter() {
            let start = invocations.len();
            let mut has_unconditional_advance = false;
            let mut has_skipped = false;
            for &actor in &scene.object(owner)?.scripts {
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
                let dispatch = self.resources.executors.slots[executor]
                    .as_ref()
                    .ok_or_else(|| Error("script resource is not loaded".into()))?
                    .classify(effect.local)?;
                if repeated.contains(&actor) {
                    invocations.push(Invocation::Test {
                        executor,
                        dispatch,
                        slot: effect.local,
                        actor,
                        starts_owner: invocations.len() == start,
                    });
                } else {
                    has_unconditional_advance = true;
                    invocations.push(Invocation::Advance {
                        executor,
                        dispatch,
                        slot: effect.local,
                        actor,
                        sleep_start: 0,
                        wake_frame: 0,
                    });
                }
            }
            if start == invocations.len() && !has_skipped {
                invocations.push(Invocation::Retire(owner));
            } else if !has_unconditional_advance {
                // Only owners with all conditional invocations can be quiet.
                invocations.push(Invocation::RetireIfQuiet(owner));
            }
        }
        frame.layout_revision = layout_revision;
        frame.schedule_revision = self.schedule_revision;
        frame.valid = true;
        Ok(())
    }

    fn run_gameplay(
        &mut self,
        frame: &mut Frame,
        input: &dyn FrameInput,
        host: &mut impl Host,
    ) -> Result<()> {
        self.prepare_gameplay_frame(frame)?;
        let mut ran = false;
        let current_frame = self.frame;
        for idx in 0..frame.invocations.len() {
            match frame.invocations[idx] {
                Invocation::Advance {
                    executor,
                    dispatch,
                    slot,
                    actor,
                    sleep_start,
                    wake_frame,
                } => {
                    if wake_frame != 0 {
                        if current_frame < wake_frame {
                            continue;
                        }
                        if wake_frame != u64::MAX {
                            let skipped = current_frame.saturating_sub(sleep_start + 1) as u32;
                            if skipped > 0
                                && let Some(exec) =
                                    self.resources.executors.slots[executor].as_mut()
                            {
                                std::sync::Arc::make_mut(exec)
                                    .fast_forward_sleep(dispatch, skipped);
                            }
                        }
                        if let Invocation::Advance {
                            sleep_start: s,
                            wake_frame: w,
                            ..
                        } = &mut Arc::make_mut(&mut frame.invocations)[idx]
                        {
                            *w = 0;
                            *s = 0;
                        }
                    }
                    match self.advance_bound(actor, executor, dispatch, slot, input, host)? {
                        StepOutcome::Active => {}
                        StepOutcome::SleepFrames(skip) => {
                            if let Invocation::Advance {
                                sleep_start: s,
                                wake_frame: w,
                                ..
                            } = &mut Arc::make_mut(&mut frame.invocations)[idx]
                            {
                                *s = current_frame;
                                *w = current_frame + 1 + u64::from(skip);
                            }
                        }
                        StepOutcome::SleepUntilSignal => {
                            if let Invocation::Advance {
                                sleep_start: s,
                                wake_frame: w,
                                ..
                            } = &mut Arc::make_mut(&mut frame.invocations)[idx]
                            {
                                *s = current_frame;
                                *w = u64::MAX;
                            }
                        }
                        StepOutcome::Deactivate => {
                            frame.valid = false;
                        }
                    }
                }
                Invocation::Test {
                    executor,
                    dispatch,
                    slot,
                    actor,
                    starts_owner,
                } => {
                    if starts_owner {
                        ran = false;
                    }
                    if self.schedule.active.contains(&actor) {
                        ran = true;
                        if self.advance_bound(actor, executor, dispatch, slot, input, host)?
                            == StepOutcome::Deactivate
                        {
                            frame.valid = false;
                        }
                    }
                }
                Invocation::Retire(owner) => {
                    self.schedule
                        .change_owner(&self.world.scene.borrow(), owner, -1)?;
                }
                Invocation::RetireIfQuiet(owner) => {
                    if !ran {
                        self.schedule
                            .change_owner(&self.world.scene.borrow(), owner, -1)?;
                    }
                }
            }
        }
        Ok(())
    }
}
