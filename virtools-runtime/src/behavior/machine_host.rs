//! Imported object slots and primitive dispatch for the Ballance scheduler.
use super::{ACTIVE, BlockRunner, Executor, FlowPoint, WAIT_MESSAGE};
use crate::slots::Slots;
use crate::{Error, FrameInput, Result};
use ballance_runtime::signals;
use std::{
    ops::{Index, Range},
    sync::Arc,
};

#[derive(Debug)]
pub(super) struct Pins {
    slots: Slots<bool>,
    activity: Option<signals::PortActivity>,
}

impl FromIterator<(u32, bool)> for Pins {
    fn from_iter<T: IntoIterator<Item = (u32, bool)>>(values: T) -> Self {
        Self {
            slots: values.into_iter().collect(),
            activity: None,
        }
    }
}

impl Pins {
    pub(super) fn get(&self, port: &u32) -> Option<&bool> {
        self.slots.get(port)
    }

    pub(super) fn insert(&mut self, port: u32, value: bool) {
        let old = self.slots.insert(port, value);
        if old != Some(value)
            && let Some(activity) = &mut self.activity
        {
            activity.signal(port, value);
        }
    }

    fn take(&mut self, port: u32) -> bool {
        let active = self.slots.get_mut(&port).expect("validated output port");
        if !*active {
            return false;
        }
        *active = false;
        if let Some(activity) = &mut self.activity {
            activity.signal(port, false);
        }
        true
    }
}

impl Index<&u32> for Pins {
    type Output = bool;

    fn index(&self, port: &u32) -> &bool {
        &self.slots[port]
    }
}

impl Executor<'_> {
    pub(crate) fn set_machines(&mut self, plan: Arc<ballance_runtime::machines::Machines>) {
        use crate::assets::parameter::{INT, Parameter, StoredValue};
        use crate::operation::{Arithmetic, BoundArithmetic};
        use ballance_runtime::effect::Effect;

        let mut bound_operations = Slots::indexed();
        let parameters = &self.resource.parameters.entries;
        let saved = |id| match parameters.get(&id)? {
            Parameter::Data { value, .. } if value.stored != StoredValue::Deferred => Some(value),
            _ => None,
        };
        for (&node, behavior) in &self.resource.graph.behaviors {
            if plan.effect(node) != Some(Effect::Op) {
                continue;
            }
            let bound = (|| {
                let &output = behavior.output_parameters.first()?;
                let target = saved(output)?.guid;
                if !(target == INT || crate::value::float_type(target))
                    || self
                        .resource
                        .operations
                        .values()
                        .any(|op| op.output == output)
                {
                    return None;
                }
                let guid = [
                    saved(*behavior.local_parameters.get(1)?)?.as_word().ok()?,
                    saved(*behavior.local_parameters.get(2)?)?.as_word().ok()?,
                ];
                Some(BoundArithmetic {
                    guid,
                    calculation: Arithmetic::for_guid(guid)?,
                    target,
                })
            })();
            if let Some(bound) = bound {
                bound_operations.insert(node, bound);
            }
        }
        self.bound_arithmetic = bound_operations;
        self.index_execution(plan.subscriptions());
        self.machines = Some(plan);
    }

    fn index_execution(&mut self, layout: &Arc<signals::Reactions>) {
        self.flags.make_indexed();
        self.pins.slots.make_indexed();
        self.delays.make_indexed();
        let mut ports = signals::PortActivity::new(layout.clone());
        for (id, &active) in self.pins.slots.iter().filter(|(_, active)| **active) {
            ports.signal(id, active);
        }
        self.pins.activity = Some(ports);
        let mut actors = signals::ActorActivity::new(layout.clone());
        for (id, &flags) in self.flags.iter() {
            actors.signal(id, 0, flags);
        }
        self.machine_actors = Some(actors);
    }

    pub(super) fn change_flags(&mut self, node: u32, clear: u32, set: u32) -> u32 {
        let flags = self.flags.get_mut(&node).expect("validated behavior");
        let old = *flags;
        let new = (old & !clear) | set;
        if new == old {
            return old;
        }
        *flags = new;
        if (old ^ new) & (ACTIVE | WAIT_MESSAGE) != 0
            && let Some(actors) = &mut self.machine_actors
        {
            actors.signal(node, old, new);
        }
        old
    }

    pub fn uses_machines(&self) -> bool {
        self.machines.is_some()
    }
}

pub(super) struct Adapter<'a, 'resource, R> {
    pub executor: &'a mut Executor<'resource>,
    pub input: &'a dyn FrameInput,
    pub runner: &'a mut R,
}

impl<R: BlockRunner> signals::Host for Adapter<'_, '_, R> {
    type Error = Error;

    fn machine_error(message: &str) -> Error {
        Error(format!("behavior execution: {message}"))
    }
    fn change_flags(&mut self, node: u32, clear: u32, set: u32) -> u32 {
        self.executor.change_flags(node, clear, set)
    }
    fn entry_word(&self, word: usize) -> u64 {
        self.executor
            .pins
            .activity
            .as_ref()
            .expect("reaction inputs")
            .words[word]
    }
    fn ready_word(&self, word: usize) -> u64 {
        self.executor
            .machine_actors
            .as_ref()
            .expect("reaction actors")
            .ready[word]
    }
    fn any_live(&self, range: Range<usize>) -> bool {
        self.executor
            .machine_actors
            .as_ref()
            .expect("reaction actors")
            .live[range]
            .iter()
            .any(|&word| word != 0)
    }
    fn pin(&self, port: u32) -> bool {
        self.executor.pins[&port]
    }
    fn output_word(&self, actor: u32, word: usize) -> Option<u64> {
        Some(
            self.executor
                .pins
                .activity
                .as_ref()?
                .output_word(actor, word),
        )
    }
    fn trace_unbound_flow(&self) -> bool {
        self.runner.trace_unbound_flow()
    }
    fn set_pin(&mut self, port: u32, value: bool) {
        self.executor.pins.insert(port, value);
    }
    fn take_pin(&mut self, port: u32) -> bool {
        self.executor.pins.take(port)
    }
    fn run_action(
        &mut self,
        node: u32,
        action: ballance_runtime::machines::Action,
        queued: bool,
    ) -> Result<()> {
        self.executor
            .execute_primitive(
                node,
                self.input,
                self.runner,
                None,
                Some(action),
                queued,
                R::execute,
            )
            .map(|_| ())
    }
    fn run_energy(
        &mut self,
        node: u32,
        binding: ballance_runtime::energy::Binding,
    ) -> Result<Option<ballance_runtime::energy::Return>> {
        let mut next = None;
        self.executor.execute_primitive(
            node,
            self.input,
            self.runner,
            None,
            None,
            true,
            |runner, context| {
                next = runner.execute_energy(context, binding)?;
                Ok(super::BlockResult::Done)
            },
        )?;
        Ok(next)
    }
    fn advance_energy_frame(
        &mut self,
        binding: ballance_runtime::energy::FrameBinding,
    ) -> Result<bool> {
        self.runner.advance_energy_frame(
            &mut self.executor.parameters,
            binding,
            self.input.delta_millis(),
        )
    }
    fn advance_reward_frame(
        &mut self,
        controller: u32,
        step_controller: bool,
        proximity_delay: Option<u32>,
    ) -> Result<bool> {
        self.runner.advance_reward_frame(
            &mut super::BlockContext {
                node: controller,
                behavior: &self.executor.resource.graph.behaviors[&controller],
                input: self.input,
                parameters: &mut self.executor.parameters,
                pins: &mut self.executor.pins,
                action: Some(ballance_runtime::machines::Action::Reward),
                arithmetic: None,
                prepared: None,
            },
            step_controller,
            proximity_delay,
        )
    }
    fn run_scan(
        &mut self,
        node: u32,
        condition: ballance_runtime::scan::Condition,
    ) -> Result<Option<ballance_runtime::scan::Outcome>> {
        #[cfg(feature = "runtime-profile")]
        let _span = {
            use crate::profiling::{Component, component};
            use ballance_runtime::scan::Condition;
            component(match condition {
                Condition::BelowDepth { .. } => Component::DepthScan,
                Condition::BallIntersection { .. } => Component::BallScan,
            })
        };
        use ballance_runtime::{effect::Effect, machines::Action};
        let result = self.executor.execute_primitive(
            node,
            self.input,
            self.runner,
            None,
            Some(Action::Effect(Effect::GroupIterator)),
            true,
            |runner, ctx| runner.execute_scan(ctx, condition),
        )?;
        Ok(match result {
            super::BlockResult::Scan(outcome) => Some(outcome),
            _ => None,
        })
    }
    fn link(&mut self, link: u32) -> Result<()> {
        self.runner.flow(FlowPoint::Link(link))
    }
    fn output(&mut self, node: u32, slot: usize) -> Result<()> {
        self.runner.flow(FlowPoint::Output { node, slot })
    }
    fn delay(&mut self, link: u32) -> &mut i32 {
        self.executor.delays.get_mut(&link).expect("machine signal")
    }
}
