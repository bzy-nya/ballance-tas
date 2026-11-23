//! Authored CKBehavior graph execution with host-provided input and building blocks.
//! Rust adaptation of doyaGu/CK2 122a5c896fb2d56d239063ba17d595b73de470de;
//! see third-party/README.md for source and Apache-2.0 license links. Unknown blocks remain errors.
mod assembly;
pub(crate) use assembly::layout::{Capture as LayoutCapture, scope as layout_scope};
mod blocks;
mod machine_host;
mod order;
pub use blocks::BasicBlocks;
pub(crate) use order::sort as sort_objects;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;
use std::sync::Arc;

use super::assets::behavior::Behavior;
use super::assets::parameter::Value;
use super::assets::scene::SceneResource;
use crate::FrameInput;
use crate::{Error, Result};

const ACTIVE: u32 = 1;
const WAIT_MESSAGE: u32 = 0x40;
const QUEUED: u32 = 0x100000;
const MAX_DEPTH: usize = 256;

/// Native CKBR errors stop the current block, rather than invalidating a context.
/// Unsupported implementations and corrupt resources still return Rust errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum BehaviorError {
    Generic = 0xa000,
    Behavior = 0xa002,
    Owner = 0xa004,
    Parameter = 0xa008,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockResult {
    Done,
    Scan(ballance_runtime::scan::Outcome),
    ActivateNextFrame,
    WaitMessage,
    Fault { error: BehaviorError, retry: bool },
}

use ballance_runtime::machines::Action;
pub use ballance_runtime::machines::FlowPoint;

/// The host dispatches by GUID AND saved version. It may implement additional
/// blocks, but may not silently ignore an activated unsupported block.
pub trait BlockRunner {
    fn execute(&mut self, context: &mut BlockContext<'_>) -> Result<BlockResult>;
    fn execute_scan(
        &mut self,
        context: &mut BlockContext<'_>,
        _condition: ballance_runtime::scan::Condition,
    ) -> Result<BlockResult> {
        self.execute(context)
    }
    fn execute_energy(
        &mut self,
        _context: &mut BlockContext<'_>,
        _binding: ballance_runtime::energy::Binding,
    ) -> Result<Option<ballance_runtime::energy::Return>> {
        Err(Error("energy poll requires a scene host".into()))
    }
    fn advance_energy_frame(
        &mut self,
        _parameters: &mut ParameterStore,
        _binding: ballance_runtime::energy::FrameBinding,
        _delta_ms: f32,
    ) -> Result<bool> {
        Ok(false)
    }
    fn advance_reward_frame(
        &mut self,
        _context: &mut BlockContext<'_>,
        _step_controller: bool,
        _proximity_delay: Option<u32>,
    ) -> Result<bool> {
        Ok(false)
    }
    fn assembly_scene(&self) -> Option<&crate::session::SharedScene> {
        None
    }
    fn assemble_scene(
        &mut self,
        _parameters: &mut ParameterStore,
        _command: ballance_runtime::assembly::Command,
    ) -> Result<bool> {
        Err(Error("level assembly requires a scene host".into()))
    }
    fn fault(&mut self, _node: u32, _error: BehaviorError) -> Result<()> {
        Ok(())
    }
    fn trace_unbound_flow(&self) -> bool {
        true
    }
    fn flow(&mut self, _point: FlowPoint) -> Result<()> {
        Ok(())
    }
    fn lifecycle(
        &mut self,
        _event: crate::host::Lifecycle,
        _context: &mut BlockContext<'_>,
    ) -> Result<()> {
        Ok(())
    }
}

pub use crate::parameters::ParameterStore;

#[derive(Clone, Copy, Debug)]
pub enum Dispatch {
    Native(ballance_runtime::effect::Effect),
    Legacy([u32; 2], u32),
}

pub struct BlockContext<'a> {
    pub node: u32,
    pub behavior: &'a Behavior,
    pub input: &'a dyn FrameInput,
    pub parameters: &'a mut ParameterStore,
    pins: &'a mut machine_host::Pins,
    action: Option<Action>,
    arithmetic: Option<crate::operation::BoundArithmetic>,
    prepared: Option<&'a assembly::layout::BoundOperands>,
}

impl BlockContext<'_> {
    pub fn dispatch(&self) -> Dispatch {
        match self.effect() {
            Some(effect) => Dispatch::Native(effect),
            None => Dispatch::Legacy(
                self.behavior.prototype.unwrap_or_default(),
                self.behavior.version.unwrap_or_default(),
            ),
        }
    }

    pub fn effect(&self) -> Option<ballance_runtime::effect::Effect> {
        self.action.map(Action::effect)
    }

    pub(crate) fn action(&self) -> Option<Action> {
        self.action
    }

    fn bound_input(&self, slot: usize) -> Result<Option<u32>> {
        let Some(&index) = self.behavior.input_parameters.get(slot) else {
            return Ok(None);
        };
        Ok((!self.parameters.unbound_input(index)?).then_some(index))
    }

    pub fn optional_input_value(&self, slot: usize) -> Result<Option<Value>> {
        if let Some(value) = self.prepared_input(slot) {
            return Ok(Some(value.clone()));
        }
        self.bound_input(slot)?
            .map(|index| self.parameters.read(index))
            .transpose()
    }

    pub(crate) fn optional_input_with<T>(
        &self,
        slot: usize,
        convert: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<Option<T>> {
        if let Some(value) = self.prepared_input(slot) {
            return convert(value).map(Some);
        }
        self.bound_input(slot)?
            .map(|index| self.parameters.read_with(index, convert))
            .transpose()
    }

    fn prepared_input(&self, slot: usize) -> Option<&Value> {
        self.prepared?.inputs.get(slot)?.as_ref()
    }
    fn prepared_local(&self, slot: usize) -> Option<&Value> {
        self.prepared?.locals.get(slot)?.as_ref()
    }
    pub(crate) fn target_parameter(&self, parameter: u32) -> Result<Option<u32>> {
        if let Some(value) = self.prepared.and_then(|operands| operands.target.as_ref()) {
            return value.object_id();
        }
        self.parameters.read_with(parameter, Value::object_id)
    }

    fn local_parameter(&self, slot: usize) -> Result<u32> {
        self.behavior
            .local_parameters
            .get(slot)
            .copied()
            .ok_or_else(|| Error("local parameter slot outside block".into()))
    }

    pub fn local_value(&self, slot: usize) -> Result<Value> {
        if let Some(value) = self.prepared_local(slot) {
            return Ok(value.clone());
        }
        self.parameters.read(self.local_parameter(slot)?)
    }

    pub(crate) fn local_with<T>(
        &self,
        slot: usize,
        convert: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<T> {
        if let Some(value) = self.prepared_local(slot) {
            return convert(value);
        }
        self.parameters
            .read_with(self.local_parameter(slot)?, convert)
    }
    pub fn optional_local_value(&self, slot: usize) -> Result<Option<Value>> {
        if let Some(value) = self.prepared_local(slot) {
            return Ok(Some(value.clone()));
        }
        self.behavior
            .local_parameters
            .get(slot)
            .map(|&index| self.parameters.read(index))
            .transpose()
    }
    pub fn set_local(&mut self, slot: usize, value: Value) -> Result<()> {
        self.parameters.write(
            *self
                .behavior
                .local_parameters
                .get(slot)
                .ok_or_else(|| Error("local parameter slot outside block".into()))?,
            value,
        )
    }
    pub fn output_active(&self, slot: usize) -> Result<bool> {
        let port = self
            .behavior
            .output_ports
            .get(slot)
            .ok_or_else(|| Error("output port slot outside block".into()))?;
        Ok(self.pins[port])
    }
    pub fn input_active(&self, slot: usize) -> Result<bool> {
        let port = self
            .behavior
            .input_ports
            .get(slot)
            .ok_or_else(|| Error("input port slot outside block".into()))?;
        Ok(self.pins[port])
    }
    pub fn consume_input(&mut self, slot: usize) -> Result<()> {
        let port = self
            .behavior
            .input_ports
            .get(slot)
            .ok_or_else(|| Error("input port slot outside block".into()))?;
        self.pins.insert(*port, false);
        Ok(())
    }
    pub fn activate_output(&mut self, slot: usize) -> Result<()> {
        let port = self
            .behavior
            .output_ports
            .get(slot)
            .ok_or_else(|| Error("output port slot outside block".into()))?;
        self.pins.insert(*port, true);
        Ok(())
    }
    fn input_parameter(&self, slot: usize) -> Result<u32> {
        self.behavior
            .input_parameters
            .get(slot)
            .copied()
            .ok_or_else(|| Error("input parameter slot outside block".into()))
    }

    pub fn input_value(&self, slot: usize) -> Result<Value> {
        if let Some(value) = self.prepared_input(slot) {
            return Ok(value.clone());
        }
        self.parameters.read(self.input_parameter(slot)?)
    }

    pub(crate) fn input_with<T>(
        &self,
        slot: usize,
        convert: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<T> {
        if let Some(value) = self.prepared_input(slot) {
            return convert(value);
        }
        self.parameters
            .read_with(self.input_parameter(slot)?, convert)
    }
    pub fn output_value(&self, slot: usize) -> Result<Value> {
        self.parameters.read(
            *self
                .behavior
                .output_parameters
                .get(slot)
                .ok_or_else(|| Error("output parameter slot outside block".into()))?,
        )
    }
    pub fn set_output(&mut self, slot: usize, value: Value) -> Result<()> {
        self.parameters.write(
            *self
                .behavior
                .output_parameters
                .get(slot)
                .ok_or_else(|| Error("output parameter slot outside block".into()))?,
            value,
        )
    }
}

#[derive(Clone)]
enum Resource<'a> {
    Borrowed(&'a SceneResource),
    Owned(Arc<SceneResource>),
}
impl Deref for Resource<'_> {
    type Target = SceneResource;
    fn deref(&self) -> &SceneResource {
        match self {
            Self::Borrowed(r) => r,
            Self::Owned(r) => r,
        }
    }
}

pub struct Executor<'a> {
    resource: Resource<'a>,
    parameters: ParameterStore,
    flags: crate::slots::Slots<u32>,
    pins: machine_host::Pins,
    children: BTreeMap<u32, Vec<u32>>,
    parents: BTreeMap<u32, u32>,
    port_owners: BTreeMap<u32, (u32, bool)>,
    outgoing: BTreeMap<u32, Vec<u32>>,
    delays: crate::slots::Slots<i32>,
    delayed: BTreeMap<u32, Vec<u32>>,
    valid: bool,
    max_iterations: u32,
    executed_blocks: u64,
    machines: Option<std::sync::Arc<ballance_runtime::machines::Machines>>,
    machine_state: ballance_runtime::machines::State,
    machine_actors: Option<ballance_runtime::signals::ActorActivity>,
    bound_arithmetic: crate::slots::Slots<crate::operation::BoundArithmetic>,
    assembly_frame: usize,
    assembly_sound: i32,
    pub(crate) assembly_capture: Option<LayoutCapture>,
    prepared_assembly: Option<assembly::layout::BoundOperands>,
    pub(crate) assembled_layout_operations: u64,
}

impl<'a> Executor<'a> {
    /// Construct saved graph state. This does not invoke behavior load/reset
    /// callbacks or initialize a Ballance level. The caller owns that lifecycle.
    pub fn new(resource: &'a SceneResource, max_iterations: u32) -> Result<Self> {
        Self::from_resource(Resource::Borrowed(resource), max_iterations, None)
    }
    pub fn owned(resource: SceneResource, max_iterations: u32) -> Result<Executor<'static>> {
        Self::shared(Arc::new(resource), max_iterations)
    }
    /// Share immutable geometry and saved graph data; execution state and
    /// parameter bindings remain private to each executor.
    pub fn shared(resource: Arc<SceneResource>, max_iterations: u32) -> Result<Executor<'static>> {
        Executor::from_resource(Resource::Owned(resource), max_iterations, None)
    }

    pub(crate) fn for_copied_objects(
        resource: Arc<SceneResource>,
        max_iterations: u32,
        shared: crate::parameters::ParameterContext,
        mapping: Vec<u32>,
    ) -> Result<Executor<'static>> {
        let parameters =
            ParameterStore::for_copied_channels(&resource.parameters, shared, mapping)?;
        Executor::from_resource(Resource::Owned(resource), max_iterations, Some(parameters))
    }

    fn from_resource(
        resource: Resource<'a>,
        max_iterations: u32,
        copied_parameters: Option<ParameterStore>,
    ) -> Result<Self> {
        let machines = resource
            .execution
            .as_ref()
            .map(|execution| execution.plan.clone());
        if max_iterations == 0 {
            return invalid("zero graph iteration limit");
        }
        let mut parents = BTreeMap::new();
        let mut port_owners = BTreeMap::new();
        let mut outgoing = BTreeMap::<u32, Vec<u32>>::new();
        let mut children = BTreeMap::new();
        if machines.is_none() {
            resource.graph.validate(&resource.document)?;
            let mut link_owners = BTreeSet::new();
            for (&id, behavior) in &resource.graph.behaviors {
                children.insert(id, resource.graph.ordered_children(id));
                for &child in &behavior.children {
                    if parents.insert(child, id).is_some() {
                        return invalid("behavior has multiple graph parents");
                    }
                }
                for (ports, input) in [
                    (&behavior.input_ports, true),
                    (&behavior.output_ports, false),
                ] {
                    for &port in ports {
                        if port_owners.insert(port, (id, input)).is_some() {
                            return invalid("port has multiple owners");
                        }
                        if resource.graph.ports[&port].flags & 3 != if input { 1 } else { 2 } {
                            return invalid("port direction disagrees with behavior array");
                        }
                    }
                }
                for &link in &behavior.links {
                    if !link_owners.insert(link) {
                        return invalid("link has multiple graph parents");
                    }
                }
            }
            // CKBehaviorLink::PostLoad appends to its source IO in file-object
            // order, independently of the compound's saved link-array order.
            for (&id, link) in &resource.graph.links {
                if let Some(source) = link.source_port {
                    outgoing.entry(source).or_default().push(id);
                }
            }
            for &id in resource.graph.behaviors.keys() {
                let mut path = BTreeSet::new();
                let mut node = id;
                while let Some(&parent) = parents.get(&node) {
                    if !path.insert(node) || path.len() > MAX_DEPTH {
                        return invalid("cyclic/too deep graph hierarchy");
                    }
                    node = parent;
                }
            }
            for (&id, behavior) in &resource.graph.behaviors {
                for link in &behavior.links {
                    let link = &resource.graph.links[link];
                    for port in [link.source_port, link.destination_port]
                        .into_iter()
                        .flatten()
                    {
                        let &(owner, _) = port_owners
                            .get(&port)
                            .ok_or_else(|| Error("link port has no owner".into()))?;
                        if owner != id && parents.get(&owner) != Some(&id) {
                            return invalid("link crosses graph boundaries");
                        }
                    }
                }
            }
        }
        let mut executor = Self {
            parameters: if let Some(parameters) = copied_parameters {
                parameters
            } else {
                let mut parameters = ParameterStore::new(&resource.parameters);
                parameters.set_operations(&resource.operations)?;
                parameters
            },
            flags: resource
                .graph
                .behaviors
                .iter()
                // CKBehavior::Load clears activity and serialized option bits;
                // callbacks/scene activation are separate lifecycle operations.
                .map(|(&id, b)| {
                    (
                        id,
                        b.flags
                            & !(ACTIVE
                                | 4
                                | 16
                                | 0x200000
                                | 0x400000
                                | 0x800000
                                | 0x10000000
                                | 0x80000000
                                | QUEUED),
                    )
                })
                .collect(),
            pins: resource
                .graph
                .ports
                .iter()
                .map(|(&id, p)| (id, p.flags & 0x100 != 0))
                .collect(),
            children,
            parents,
            port_owners,
            outgoing,
            delays: resource
                .graph
                .links
                .iter()
                .map(|(&id, l)| (id, i32::from(l.current_delay)))
                .collect(),
            delayed: BTreeMap::new(),
            valid: true,
            max_iterations,
            executed_blocks: 0,
            machines: None,
            machine_state: Default::default(),
            machine_actors: None,
            bound_arithmetic: Default::default(),
            assembly_frame: 0,
            assembly_sound: 0,
            assembly_capture: None,
            prepared_assembly: None,
            assembled_layout_operations: 0,
            resource,
        };
        if let Some(plan) = machines {
            executor.set_machines(plan);
        }
        Ok(executor)
    }

    pub fn parameters(&self) -> &ParameterStore {
        &self.parameters
    }
    pub fn parameters_mut(&mut self) -> Result<&mut ParameterStore> {
        if !self.valid {
            return invalid("executor invalidated by a failed call; reconstruct saved state");
        }
        Ok(&mut self.parameters)
    }
    pub fn executed_blocks(&self) -> u64 {
        self.executed_blocks
    }
    pub fn initialize(
        &mut self,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
    ) -> Result<()> {
        self.notify_selected(
            crate::host::Lifecycle::Load,
            input,
            runner,
            &self.resource.graph.behaviors.keys().copied().collect(),
        )
    }
    pub fn notify_selected(
        &mut self,
        event: crate::host::Lifecycle,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
        selected: &BTreeSet<u32>,
    ) -> Result<()> {
        self.valid = false;
        let resource = self.resource.clone();
        for &node in selected {
            if let Some(behavior) = resource.graph.behaviors.get(&node)
                && behavior.prototype.is_some()
            {
                runner.lifecycle(
                    event,
                    &mut BlockContext {
                        node,
                        behavior,
                        input,
                        parameters: &mut self.parameters,
                        pins: &mut self.pins,
                        action: resource.effect(node).map(Action::compile),
                        arithmetic: None,
                        prepared: None,
                    },
                )?;
            }
        }
        self.valid = true;
        Ok(())
    }
    pub fn set_active(&mut self, node: u32, active: bool) -> Result<()> {
        if !self.valid {
            return invalid("executor invalidated by a failed call");
        }
        if !self.flags.contains_key(&node) {
            return invalid("unknown behavior");
        }
        self.change_flags(node, ACTIVE, u32::from(active));
        Ok(())
    }
    /// CKBehavior::Reset preserves parameters; callbacks initialize their own
    /// private state. Only script roots receive their first input on reset.
    pub fn reset(
        &mut self,
        node: u32,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
    ) -> Result<()> {
        if !self.valid {
            return invalid("executor invalidated by a failed call");
        }
        self.valid = false;
        if self.resource.assembly(node).is_some() {
            self.assembly_frame = 0;
            self.assembly_sound = 0;
        }
        let resource = self.resource.clone();
        if let Some(commands) = resource.reset_commands(node) {
            use crate::assets::frozen::Reset;
            for &command in commands {
                match command {
                    Reset::Enter(slot) => self.clear_delays(slot, &resource),
                    Reset::Suspend(slot) => {
                        self.change_flags(slot, ACTIVE, 0);
                    }
                    Reset::Restore(slot) => self.reset_ports(slot, &resource, input, runner)?,
                }
            }
        } else {
            self.reset_inner(node, input, runner)?;
        }
        self.valid = true;
        Ok(())
    }
    fn reset_inner(
        &mut self,
        node: u32,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
    ) -> Result<()> {
        let resource = self.resource.clone();
        let behavior = resource
            .graph
            .behaviors
            .get(&node)
            .ok_or_else(|| Error("unknown behavior".into()))?;
        self.clear_delays(node, &resource);
        for &child in &behavior.children {
            self.change_flags(child, ACTIVE, 0);
            self.reset_inner(child, input, runner)?;
        }
        self.reset_ports(node, &resource, input, runner)
    }

    fn clear_delays(&mut self, node: u32, resource: &SceneResource) {
        self.delayed.remove(&node);
        if let Some(machines) = &self.machines {
            machines.reset_delays(&mut self.machine_state, node);
        }
        for &link in &resource.graph.behaviors[&node].links {
            self.delays
                .insert(link, i32::from(resource.graph.links[&link].initial_delay));
        }
    }

    fn reset_ports(
        &mut self,
        node: u32,
        resource: &SceneResource,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
    ) -> Result<()> {
        let behavior = &resource.graph.behaviors[&node];
        for &port in behavior.input_ports.iter().chain(&behavior.output_ports) {
            self.pins.insert(port, false);
        }
        self.change_flags(node, WAIT_MESSAGE | QUEUED, 0);
        if behavior.flags & 2 != 0
            && let Some(&port) = behavior.input_ports.first()
        {
            self.pins.insert(port, true);
        }
        if behavior.prototype.is_some() {
            runner.lifecycle(
                crate::host::Lifecycle::Reset,
                &mut BlockContext {
                    node,
                    behavior,
                    input,
                    parameters: &mut self.parameters,
                    pins: &mut self.pins,
                    action: resource.effect(node).map(Action::compile),
                    arithmetic: None,
                    prepared: None,
                },
            )?;
        }
        Ok(())
    }
    /// Message-manager delivery activates the output without re-entering the
    /// waiting function. Owning compounds remain scheduled until it propagates.
    pub fn deliver(&mut self, node: u32, slot: usize) -> Result<()> {
        if !self.valid {
            return invalid("executor invalidated by a failed call");
        }
        let port = *self
            .resource
            .graph
            .behaviors
            .get(&node)
            .and_then(|b| b.output_ports.get(slot))
            .ok_or_else(|| Error("unknown message output".into()))?;
        self.pins.insert(port, true);
        self.change_flags(node, WAIT_MESSAGE, 0);
        self.wake_ancestors(node);
        Ok(())
    }
    /// Make a sleeping native branch eligible for its next scheduled frame.
    /// A message never enables a suspended parent or root.
    pub(crate) fn wake_message_watcher(&mut self, node: u32) {
        if self
            .flags
            .get(&node)
            .is_some_and(|flags| flags & WAIT_MESSAGE != 0)
        {
            self.change_flags(node, 0, ACTIVE);
        }
    }

    pub fn is_active(&self, node: u32) -> Result<bool> {
        self.flags
            .get(&node)
            .map(|flags| flags & ACTIVE != 0)
            .ok_or_else(|| Error("unknown behavior".into()))
    }
    pub fn port_active(&self, port: u32) -> Result<bool> {
        self.pins
            .get(&port)
            .copied()
            .ok_or_else(|| Error("unknown behavior port".into()))
    }
    /// Consume a root/subgraph output at the context boundary, as an owning
    /// graph would do when dispatching its outgoing links.
    pub fn take_output(&mut self, node: u32, slot: usize) -> Result<bool> {
        if !self.valid {
            return invalid("executor invalidated by a failed call");
        }
        let port = *self
            .resource
            .graph
            .behaviors
            .get(&node)
            .and_then(|b| b.output_ports.get(slot))
            .ok_or_else(|| Error("unknown output slot".into()))?;
        let active = self.pins[&port];
        self.pins.insert(port, false);
        Ok(active)
    }

    /// Immediate input activation. Scene Activate/Deactivate requests, which
    /// defer to the next frame, must be scheduled separately by the game host.
    pub fn activate(&mut self, node: u32, input_slot: usize) -> Result<()> {
        if !self.valid {
            return invalid("executor invalidated by a failed call; reconstruct saved state");
        }
        let behavior = self
            .resource
            .graph
            .behaviors
            .get(&node)
            .ok_or_else(|| Error("unknown behavior".into()))?;
        let port = behavior
            .input_ports
            .get(input_slot)
            .ok_or_else(|| Error("input port slot outside behavior".into()))?;
        self.pins.insert(*port, true);
        self.change_flags(node, 0, ACTIVE);
        self.wake_ancestors(node);
        Ok(())
    }

    fn wake_ancestors(&mut self, node: u32) {
        let resource = self.resource.clone();
        if let Some(ancestors) = resource.ancestors(node) {
            for &ancestor in ancestors {
                self.change_flags(ancestor, 0, ACTIVE);
            }
        } else {
            let mut parent = self.parents.get(&node).copied();
            while let Some(id) = parent {
                self.change_flags(id, 0, ACTIVE);
                parent = self.parents.get(&id).copied();
            }
        }
    }

    /// Exactly one CKBehavior::Execute call. This is not CKContext::Process:
    /// it does not advance input, game managers, physics, messages or timers.
    pub fn execute(
        &mut self,
        node: u32,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
    ) -> Result<()> {
        if !self.valid {
            return invalid("executor invalidated by a failed call; reconstruct saved state");
        }
        input.validate()?;
        self.execute_frame(node, input, runner)
    }

    /// Execute an actor using the input already validated by Session.
    pub(crate) fn execute_frame(
        &mut self,
        node: u32,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
    ) -> Result<()> {
        if !self.valid {
            return invalid("executor invalidated by a failed call; reconstruct saved state");
        }
        self.valid = false;
        if self.assemble(node, input, runner)? {
            self.valid = true;
            return Ok(());
        }
        if let Some(machines) = self.machines.take() {
            let max_iterations = self.max_iterations;
            let mut state = std::mem::take(&mut self.machine_state);
            let result = machines.run(
                node,
                &mut machine_host::Adapter {
                    executor: self,
                    input,
                    runner,
                },
                &mut state,
                max_iterations,
            );
            self.machine_state = state;
            self.machines = Some(machines);
            result?;
        } else {
            self.execute_inner(node, input, runner, 0)?;
        }
        self.valid = true;
        Ok(())
    }

    fn execute_inner(
        &mut self,
        node: u32,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_DEPTH {
            return invalid("graph execution depth limit");
        }
        let resource = self.resource.clone();
        let behavior = resource
            .graph
            .behaviors
            .get(&node)
            .ok_or_else(|| Error("unknown behavior".into()))?;
        if behavior.prototype.is_some() {
            return self
                .execute_primitive(
                    node,
                    input,
                    runner,
                    Some(behavior),
                    None,
                    false,
                    BlockRunner::execute,
                )
                .map(|_| ());
        }
        let mut deactivate = Vec::new();
        let mut activate = Vec::new();
        for &link_id in &behavior.links {
            let link = &resource.graph.links[&link_id];
            if link.source_port.is_some_and(|source| self.pins[&source]) {
                deactivate.push(link.source_port.unwrap());
                if link.initial_delay != 0 {
                    self.queue_delayed(node, link_id);
                } else if let Some(port) = link.destination_port {
                    runner.flow(FlowPoint::Link(link_id))?;
                    activate.push(port);
                }
            }
        }
        for port in deactivate {
            self.pins.insert(port, false);
        }
        for port in activate {
            self.pins.insert(port, true);
            let (owner, is_input) = self.port_owners[&port];
            if is_input {
                *self.flags.get_mut(&owner).unwrap() |= ACTIVE;
            }
        }
        let mut stack = Vec::new();
        for &child in self.children[&node].iter().rev() {
            if self.flags[&child] & ACTIVE != 0 {
                *self.flags.get_mut(&child).unwrap() |= QUEUED;
                stack.push(child);
            }
        }
        let mut iterations = 0_u64;
        while let Some(child) = stack.pop() {
            if iterations > u64::from(self.max_iterations) {
                return invalid("behavior graph iteration limit");
            }
            iterations += 1;
            *self.flags.get_mut(&child).unwrap() &= !QUEUED;
            self.execute_inner(child, input, runner, depth + 1)?;
            for (slot, &port) in resource.graph.behaviors[&child]
                .output_ports
                .iter()
                .enumerate()
            {
                if !self.pins[&port] {
                    continue;
                }
                self.pins.insert(port, false);
                runner.flow(FlowPoint::Output { node: child, slot })?;
                let links = self.outgoing.get(&port).cloned().unwrap_or_default();
                for link_id in links {
                    let link = &resource.graph.links[&link_id];
                    if link.initial_delay != 0 {
                        self.queue_delayed(node, link_id);
                        continue;
                    }
                    let Some(destination) = link.destination_port else {
                        continue;
                    };
                    runner.flow(FlowPoint::Link(link_id))?;
                    self.pins.insert(destination, true);
                    let (owner, is_input) = self.port_owners[&destination];
                    if is_input && owner != node {
                        let flags = self.flags.get_mut(&owner).unwrap();
                        *flags |= ACTIVE;
                        if *flags & QUEUED == 0 {
                            *flags |= QUEUED;
                            let priority = resource.graph.behaviors[&owner].priority;
                            let position = stack
                                .iter()
                                .rposition(|id| priority >= resource.graph.behaviors[id].priority)
                                .map_or(0, |i| i + 1);
                            stack.insert(position, owner);
                        }
                    }
                }
            }
        }
        let delayed = self.delayed.remove(&node).unwrap_or_default();
        let mut remaining = Vec::new();
        for link_id in delayed {
            let delay = self.delays.get_mut(&link_id).unwrap();
            *delay -= 1;
            if *delay > 0 {
                remaining.push(link_id);
            } else {
                *delay = 0;
                if let Some(port) = resource.graph.links[&link_id].destination_port {
                    runner.flow(FlowPoint::Link(link_id))?;
                    self.pins.insert(port, true);
                    let (owner, _) = self.port_owners[&port];
                    *self.flags.get_mut(&owner).unwrap() |= ACTIVE;
                }
            }
        }
        let active = !remaining.is_empty()
            || self.children[&node]
                .iter()
                .any(|id| self.flags[id] & (ACTIVE | WAIT_MESSAGE) != 0);
        self.delayed.insert(node, remaining);
        let flags = self.flags.get_mut(&node).unwrap();
        *flags = (*flags & !ACTIVE) | if active { ACTIVE } else { 0 };
        Ok(())
    }

    fn execute_primitive<R: BlockRunner>(
        &mut self,
        node: u32,
        input: &dyn FrameInput,
        runner: &mut R,
        behavior: Option<&Behavior>,
        action: Option<Action>,
        queued: bool,
        execute: impl FnOnce(&mut R, &mut BlockContext<'_>) -> Result<BlockResult>,
    ) -> Result<BlockResult> {
        let behavior = behavior.unwrap_or_else(|| &self.resource.graph.behaviors[&node]);
        let captured = if let Some(capture) = &self.assembly_capture {
            use crate::assets::effect_contract::CONTRACTS;
            let effect = action
                .map(Action::effect)
                .or_else(|| {
                    CONTRACTS.iter().find_map(|&(effect, prototype, version)| {
                        (Some(prototype) == behavior.prototype && Some(version) == behavior.version)
                            .then_some(effect)
                    })
                })
                .ok_or_else(|| Error(format!("unknown level assembly operation {node}")))?;
            let in_layout = capture.scope.contains(&node);
            Some((effect, self.port_mask(&behavior.input_ports), in_layout))
        } else {
            None
        };
        if captured.is_some_and(|(effect, _, inside)| inside && assembly::layout::fields(effect)) {
            self.parameters.assembly_writes = Some(Vec::new());
        }
        let mut context = BlockContext {
            node,
            behavior,
            input,
            parameters: &mut self.parameters,
            pins: &mut self.pins,
            action,
            prepared: self.prepared_assembly.as_ref(),
            arithmetic: if action == Some(Action::Effect(ballance_runtime::effect::Effect::Op)) {
                self.bound_arithmetic.get(&node).copied()
            } else {
                None
            },
        };
        let operands = captured
            .filter(|(effect, _, inside)| *inside && assembly::layout::operands(*effect))
            .and_then(|(effect, _, _)| {
                let scene = runner.assembly_scene()?.borrow();
                assembly::layout::capture_operands(&context, &scene, effect)
            });
        let result = execute(runner, &mut context).map_err(|e| {
            Error(format!(
                "behavior {node} ({}, {:?}): {e}",
                String::from_utf8_lossy(&self.resource.document.objects[node as usize].name),
                behavior.prototype
            ))
        })?;
        if let Some((effect, inputs, _)) = captured {
            use ballance_runtime::assembly::{Call, LayoutOperation};
            let outputs = self.port_mask(&behavior.output_ports);
            let fields = self.parameters.assembly_writes.take().and_then(|writes| {
                let scene = runner.assembly_scene()?.borrow();
                writes
                    .into_iter()
                    .map(|(slot, value)| {
                        Some((slot, assembly::layout::capture_value(&scene, value)?))
                    })
                    .collect::<Option<_>>()
                    .map(LayoutOperation::Fields)
            });
            let operation = (result == BlockResult::Done)
                .then_some(operands.or(fields))
                .flatten();
            self.assembly_capture
                .as_mut()
                .unwrap()
                .push(Call(node, effect, inputs, outputs), operation)?;
        }
        if let BlockResult::Fault { error, .. } = result {
            runner.fault(node, error)?;
        }
        self.executed_blocks += 1;
        let flags = match result {
            BlockResult::Done | BlockResult::Scan(_) => 0,
            BlockResult::ActivateNextFrame => ACTIVE,
            BlockResult::WaitMessage => WAIT_MESSAGE,
            BlockResult::Fault { retry, .. } => u32::from(retry) * ACTIVE,
        };
        self.change_flags(
            node,
            ACTIVE | WAIT_MESSAGE | if queued { QUEUED } else { 0 },
            flags,
        );
        Ok(result)
    }

    fn queue_delayed(&mut self, graph: u32, link: u32) {
        let delay = self.delays.get_mut(&link).unwrap();
        if *delay == 0 {
            *delay = i32::from(self.resource.graph.links[&link].initial_delay);
        }
        let list = self.delayed.entry(graph).or_default();
        if !list.contains(&link) {
            list.push(link);
        }
    }
}

impl crate::assets::behavior::Graph {
    /// Return the executor's priority order for a known parent, including
    /// the original tie order retained when a resource preparation prunes it.
    pub fn ordered_children(&self, parent: u32) -> Vec<u32> {
        if let Some(order) = self.prepared_child_order.get(&parent) {
            return order.clone();
        }
        let mut ordered = self.behaviors[&parent].children.clone();
        order::sort(&mut ordered, |a, b| {
            self.behaviors[b]
                .priority
                .wrapping_sub(self.behaviors[a].priority)
                .cmp(&0)
        });
        ordered
    }
}

fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("behavior execution: {why}")))
}
