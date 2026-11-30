//! Executes original CKBehavior graphs in saved link and owner-priority order.
//! Adapted from doyaGu/CK2 122a5c896fb2d56d239063ba17d595b73de470de.
//! See third-party/README.md for source and Apache-2.0 license links.
mod blocks;
use crate::{
    Error, FrameInput, Result,
    assets::{behavior::Behavior, scene::SceneResource},
};
mod context;
pub use ballance_host::action::{BehaviorError, BlockResult, FlowPoint, ParameterStore};
pub(crate) use ballance_host::scene::sort_objects;
pub use blocks::BasicBlocks;
pub use context::BlockContext;
use context::Ports;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Deref,
    sync::Arc,
};

/// The host dispatches by GUID AND saved version. It may implement additional
/// blocks, but may not silently ignore an activated unsupported block.
pub trait BlockRunner {
    fn execute(&mut self, context: &mut BlockContext<'_>) -> Result<BlockResult>;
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

const ACTIVE: u32 = 1;
const WAIT_MESSAGE: u32 = 0x40;
const QUEUED: u32 = 0x100000;
const MAX_DEPTH: usize = 256;

#[derive(Clone)]
enum Resource<'a> {
    Borrowed(&'a SceneResource),
    Owned(Arc<SceneResource>),
}
impl Resource<'_> {
    fn graph(&self) -> &crate::assets::behavior::Graph {
        &self.graph
    }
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

#[derive(Clone)]
pub struct Executor<'a> {
    resource: Resource<'a>,
    parameters: ParameterStore,
    flags: BTreeMap<u32, u32>,
    pins: Ports,
    children: BTreeMap<u32, Vec<u32>>,
    parents: BTreeMap<u32, u32>,
    port_owners: BTreeMap<u32, (u32, bool)>,
    outgoing: BTreeMap<u32, Vec<u32>>,
    delays: BTreeMap<u32, i32>,
    delayed: BTreeMap<u32, Vec<u32>>,
    valid: bool,
    max_iterations: u32,
    executed_blocks: u64,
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
        let source = &*resource;
        if max_iterations == 0 {
            return invalid("zero graph iteration limit");
        }
        let mut parents = BTreeMap::new();
        let mut port_owners = BTreeMap::new();
        let mut outgoing = BTreeMap::<u32, Vec<u32>>::new();
        let mut children = BTreeMap::new();
        crate::assets::behavior::validate(&source.graph, |id| {
            resource.objects.get(id).map(|o| o.class)
        })?;
        let mut link_owners = BTreeSet::new();
        for (&id, behavior) in &source.graph.behaviors {
            let order = source
                .graph
                .prepared_child_order
                .get(&id)
                .cloned()
                .unwrap_or_else(|| {
                    let mut children = behavior.children.clone();
                    sort_objects(&mut children, |a, b| {
                        source.graph.behaviors[b]
                            .priority
                            .wrapping_sub(source.graph.behaviors[a].priority)
                            .cmp(&0)
                    });
                    children
                });
            children.insert(id, order);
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
                    if source.graph.ports[&port].flags & 3 != if input { 1 } else { 2 } {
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
        for (&id, link) in &source.graph.links {
            if let Some(source) = link.source_port {
                outgoing.entry(source).or_default().push(id);
            }
        }
        for &id in source.graph.behaviors.keys() {
            let mut path = BTreeSet::new();
            let mut node = id;
            while let Some(&parent) = parents.get(&node) {
                if !path.insert(node) || path.len() > MAX_DEPTH {
                    return invalid("cyclic/too deep graph hierarchy");
                }
                node = parent;
            }
        }
        for (&id, behavior) in &source.graph.behaviors {
            for link in &behavior.links {
                let link = &source.graph.links[link];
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
        Ok(Self {
            parameters: if let Some(parameters) = copied_parameters {
                parameters
            } else {
                let mut parameters = ParameterStore::new(&resource.parameters);
                parameters.set_expressions(
                    source
                        .operations
                        .values()
                        .map(ballance_host::scene::operation::Expression::from),
                )?;
                parameters
            },
            flags: source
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
            pins: source
                .graph
                .ports
                .iter()
                .map(|(&id, p)| (id, p.flags & 0x100 != 0))
                .collect(),
            children,
            parents,
            port_owners,
            outgoing,
            delays: source
                .graph
                .links
                .iter()
                .map(|(&id, l)| (id, i32::from(l.current_delay)))
                .collect(),
            delayed: BTreeMap::new(),
            valid: true,
            max_iterations,
            executed_blocks: 0,
            resource,
        })
    }

    pub fn from_scene(
        scene: &crate::context::SceneContext,
        key: &str,
        source: Arc<SceneResource>,
    ) -> Result<Executor<'static>> {
        let mut executor = Self::shared(source, 80_000)?;
        scene.bind_instance_parameters(key, executor.parameters_mut()?)?;
        Ok(executor)
    }

    fn change_flags(&mut self, node: u32, clear: u32, set: u32) {
        let flags = self.flags.get_mut(&node).expect("validated behavior");
        *flags = (*flags & !clear) | set;
    }

    pub fn graph(&self) -> &crate::assets::behavior::Graph {
        &self.resource.graph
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
            &self.resource.graph().behaviors.keys().copied().collect(),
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
            if let Some(behavior) = resource.graph().behaviors.get(&node)
                && behavior.prototype.is_some()
            {
                runner.lifecycle(
                    event,
                    &mut BlockContext::authored(
                        node,
                        &behavior.operands,
                        behavior.prototype.zip(behavior.version),
                        input,
                        &mut self.parameters,
                        &mut self.pins,
                    ),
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
        self.reset_inner(node, input, runner)?;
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
            .graph()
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
                &mut BlockContext::authored(
                    node,
                    &behavior.operands,
                    behavior.prototype.zip(behavior.version),
                    input,
                    &mut self.parameters,
                    &mut self.pins,
                ),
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
            .graph()
            .behaviors
            .get(&node)
            .and_then(|b| b.output_ports.get(slot))
            .ok_or_else(|| Error("unknown message output".into()))?;
        self.pins.insert(port, true);
        self.change_flags(node, WAIT_MESSAGE, 0);
        self.wake_ancestors(node);
        Ok(())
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
            .graph()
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
            .graph()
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
        let mut parent = self.parents.get(&node).copied();
        while let Some(id) = parent {
            self.change_flags(id, 0, ACTIVE);
            parent = self.parents.get(&id).copied();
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
        self.execute_inner(node, input, runner, 0)?;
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
            .graph()
            .behaviors
            .get(&node)
            .ok_or_else(|| Error("unknown behavior".into()))?;
        if behavior.prototype.is_some() {
            return self.execute_primitive(node, behavior, input, runner);
        }
        let mut deactivate = Vec::new();
        let mut activate = Vec::new();
        for &link_id in &behavior.links {
            let link = &resource.graph().links[&link_id];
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
            for (slot, &port) in resource.graph().behaviors[&child]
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
                    let link = &resource.graph().links[&link_id];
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
                            let priority = resource.graph().behaviors[&owner].priority;
                            let position = stack
                                .iter()
                                .rposition(|id| priority >= resource.graph().behaviors[id].priority)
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
                if let Some(port) = resource.graph().links[&link_id].destination_port {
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

    fn execute_primitive(
        &mut self,
        node: u32,
        behavior: &Behavior,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
    ) -> Result<()> {
        let mut context = BlockContext::authored(
            node,
            &behavior.operands,
            behavior.prototype.zip(behavior.version),
            input,
            &mut self.parameters,
            &mut self.pins,
        );
        let result = runner.execute(&mut context).map_err(|e| {
            Error(format!(
                "behavior {node} ({}, {:?}): {e}",
                String::from_utf8_lossy(&self.resource.objects[node as usize].name),
                behavior.prototype
            ))
        })?;
        if let BlockResult::Fault { error, .. } = result {
            runner.fault(node, error)?;
        }
        self.executed_blocks += 1;
        let flags = match result {
            BlockResult::Done => 0,
            BlockResult::ActivateNextFrame => ACTIVE,
            BlockResult::WaitMessage => WAIT_MESSAGE,
            BlockResult::Fault { retry, .. } => u32::from(retry) * ACTIVE,
        };
        self.change_flags(node, ACTIVE | WAIT_MESSAGE, flags);
        Ok(())
    }

    fn queue_delayed(&mut self, graph: u32, link: u32) {
        let delay = self.delays.get_mut(&link).unwrap();
        if *delay == 0 {
            *delay = i32::from(self.resource.graph().links[&link].initial_delay);
        }
        let list = self.delayed.entry(graph).or_default();
        if !list.contains(&link) {
            list.push(link);
        }
    }
}

fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("behavior execution: {why}")))
}
