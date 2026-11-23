//! Build the frame's ordered mechanism invocations at activation boundaries.
use super::{Error, FrameInput, Host, Result, Session};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Frame {
    valid: bool,
    revision: u64,
    invocations: Vec<Invocation>,
}

enum Invocation {
    Advance {
        instance: String,
        executor: usize,
        slot: u32,
        actor: u32,
    },
    Retire(u32),
    // A binding shared by more than one owner must be checked again after
    // earlier invocations have had a chance to finish it.
    Test {
        instance: String,
        executor: usize,
        slot: u32,
        actor: u32,
        starts_owner: bool,
    },
    RetireIfQuiet(u32),
}

impl Session {
    pub(super) fn invalidate_mechanism_frame(&mut self) {
        if let Some(frame) = &mut self.mechanism_frame {
            frame.valid = false;
        }
    }

    fn prepare_mechanism_frame(&self, frame: &mut Frame) -> Result<()> {
        let scene = self.scene.borrow();
        if frame.valid && frame.revision == scene.activation_layout_revision() {
            return Ok(());
        }
        frame.invocations.clear();
        let mut seen = BTreeSet::new();
        let mut repeated = BTreeSet::new();
        for &owner in &self.scheduled_objects {
            for &actor in &scene.object(owner)?.scripts {
                if self.schedule.active.contains(&actor) && !seen.insert(actor) {
                    repeated.insert(actor);
                }
            }
        }
        for &owner in &self.scheduled_objects {
            let start = frame.invocations.len();
            let mut has_unconditional_advance = false;
            for &actor in &scene.object(owner)?.scripts {
                if !self.schedule.active.contains(&actor) {
                    continue;
                }
                let effect = scene.object(actor)?;
                let executor = self
                    .resources
                    .executors
                    .index(&effect.resource)
                    .ok_or_else(|| Error("script resource is not loaded".into()))?;
                if repeated.contains(&actor) {
                    frame.invocations.push(Invocation::Test {
                        instance: effect.resource.clone(),
                        executor,
                        slot: effect.local,
                        actor,
                        starts_owner: frame.invocations.len() == start,
                    });
                } else {
                    has_unconditional_advance = true;
                    frame.invocations.push(Invocation::Advance {
                        instance: effect.resource.clone(),
                        executor,
                        slot: effect.local,
                        actor,
                    });
                }
            }
            if start == frame.invocations.len() {
                frame.invocations.push(Invocation::Retire(owner));
            } else if !has_unconditional_advance {
                // Only owners with all conditional invocations can be quiet.
                frame.invocations.push(Invocation::RetireIfQuiet(owner));
            }
        }
        frame.revision = scene.activation_layout_revision();
        frame.valid = true;
        Ok(())
    }

    pub(super) fn run_mechanisms(
        &mut self,
        input: &dyn FrameInput,
        host: &mut impl Host,
    ) -> Result<()> {
        let mut frame = self.mechanism_frame.take().expect("mechanism session");
        let result = (|| {
            self.prepare_mechanism_frame(&mut frame)?;
            let mut ran = false;
            for invocation in &frame.invocations {
                match invocation {
                    Invocation::Advance {
                        instance,
                        executor,
                        slot,
                        actor,
                    } => {
                        frame.valid &=
                            self.advance_bound(*actor, instance, *executor, *slot, input, host)?;
                    }
                    Invocation::Test {
                        instance,
                        executor,
                        slot,
                        actor,
                        starts_owner,
                    } => {
                        if *starts_owner {
                            ran = false;
                        }
                        if self.schedule.active.contains(actor) {
                            ran = true;
                            frame.valid &= self
                                .advance_bound(*actor, instance, *executor, *slot, input, host)?;
                        }
                    }
                    Invocation::Retire(owner) => {
                        self.schedule.change_owner(&self.scene.borrow(), *owner, -1)?;
                    }
                    Invocation::RetireIfQuiet(owner) => {
                        if !ran {
                            self.schedule.change_owner(&self.scene.borrow(), *owner, -1)?;
                        }
                    }
                }
            }
            Ok(())
        })();
        self.mechanism_frame = Some(frame);
        result
    }
}
