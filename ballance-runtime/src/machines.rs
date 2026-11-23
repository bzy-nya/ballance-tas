//! Frame reactions compiled into transitions and typed effects. Execution uses
//! a state register and a ready queue for each transaction in the image.
use crate::{
    effect::Effect,
    energy, scan,
    signals::{ACTIVE, Destination, Host, Link, Output, QUEUED, Reactions},
};
use serde::{Deserialize, Serialize};
use std::{ops::Range, sync::Arc};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    pub slots: usize,
    pub actions: Vec<(u32, Action)>,
    pub events: Vec<FlowPoint>,
    pub arithmetic_continuations: Vec<(u32, u32)>,
    #[serde(default)]
    pub scans: Vec<(u32, scan::Rule)>,
    pub transitions: Vec<Transition>,
    pub signals: Vec<Link>,
    pub activations: Vec<u32>,
    pub publications: Vec<(u32, Vec<Output>)>,
    pub ranks: Vec<(u32, i32)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Transition {
    pub slot: u32,
    pub signals: Range<usize>,
    pub ready: Range<usize>,
}

/// The action kind selects the host's wake condition and typed handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    KeyTransition,
    Message,
    ProximitySample,
    Timer,
    Reward,
    MusicFade { gain: u32 },
    WaveCue,
    ToolboxClock,
    Energy(energy::Action),
    Effect(Effect),
}

impl Action {
    pub fn compile(effect: Effect) -> Self {
        match effect {
            Effect::KeyEvent => Self::KeyTransition,
            Effect::SwitchOnMessage => Self::Message,
            Effect::ScaleableProximity => Self::ProximitySample,
            Effect::Delayer => Self::Timer,
            Effect::Extra => Self::Reward,
            Effect::WavePlayer => Self::WaveCue,
            Effect::Timer => Self::ToolboxClock,
            _ => Self::Effect(effect),
        }
    }

    pub fn fuses_arithmetic_with(self, next: Self) -> bool {
        matches!(
            (self.effect(), next.effect()),
            (
                Effect::Op,
                Effect::Op | Effect::Test | Effect::VolumeControl
            ) | (Effect::SpeedOMeter, Effect::Op)
        )
    }

    pub fn effect(self) -> Effect {
        match self {
            Self::KeyTransition => Effect::KeyEvent,
            Self::Message => Effect::SwitchOnMessage,
            Self::ProximitySample => Effect::ScaleableProximity,
            Self::Timer => Effect::Delayer,
            Self::Reward => Effect::Extra,
            Self::MusicFade { .. } => Effect::GroupIterator,
            Self::WaveCue => Effect::WavePlayer,
            Self::ToolboxClock => Effect::Timer,
            Self::Energy(rule) => match rule {
                energy::Action::Read(_) => Effect::GetCell,
                energy::Action::RewardAmount | energy::Action::Apply(_) => Effect::Op,
                energy::Action::Commit(_) => Effect::SetCell,
                energy::Action::Check(_) => Effect::Test,
            },
            Self::Effect(effect) => effect,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum FlowPoint {
    Output { node: u32, slot: usize },
    Link(u32),
}

impl Image {
    pub fn matches_scene(
        &self,
        slot_count: usize,
        contains: impl Fn(u32) -> bool,
        signal: impl Fn(&Link) -> bool,
        output: impl Fn(u32, usize, u32) -> bool,
        event: impl Fn(&FlowPoint) -> bool,
    ) -> bool {
        self.actions.len() + self.transitions.len() == slot_count
            && self.actions.iter().all(|&(slot, _)| contains(slot))
            && self.events.iter().all(event)
            && self.transitions.iter().all(|row| contains(row.slot))
            && self.signals.iter().all(&signal)
            && self.publications.iter().all(|(slot, outputs)| {
                contains(*slot)
                    && outputs.iter().enumerate().all(|(index, entry)| {
                        output(*slot, index, entry.port) && entry.links.iter().all(&signal)
                    })
            })
    }

    pub fn bind(self, slots: usize) -> Option<Machines> {
        if self.slots != slots {
            return None;
        }
        let mut entries = vec![Entry::Absent; slots];
        let mut returning = vec![None; slots];
        let mut ranks = vec![None; slots];
        let mut publications = vec![Vec::new(); slots];
        for (slot, action) in self.actions {
            let action = match action {
                Action::Effect(effect @ (Effect::WavePlayer | Effect::Timer)) => {
                    Action::compile(effect)
                }
                action => action,
            };
            if action != Action::compile(action.effect())
                && !matches!(action, Action::MusicFade { gain } if (gain as usize) < slots)
                && !matches!(action, Action::Energy(_))
            {
                return None;
            }
            let entry = entries.get_mut(slot as usize)?;
            if !matches!(entry, Entry::Absent) {
                return None;
            }
            *entry = Entry::Action(action);
        }
        let mut signal_offset = 0;
        let mut activation_offset = 0;
        for (pc, transition) in self.transitions.iter().enumerate() {
            if transition.signals.start != signal_offset
                || transition.ready.start != activation_offset
            {
                return None;
            }
            signal_offset = transition.signals.end;
            activation_offset = transition.ready.end;
            let entry = entries.get_mut(transition.slot as usize)?;
            if !matches!(entry, Entry::Absent) {
                return None;
            }
            *entry = Entry::Transition(pc);
            self.signals.get(transition.signals.clone())?;
            for &slot in self.activations.get(transition.ready.clone())? {
                if returning.get_mut(slot as usize)?.replace(pc).is_some() {
                    return None;
                }
            }
        }
        if signal_offset != self.signals.len() || activation_offset != self.activations.len() {
            return None;
        }
        for (slot, rank) in self.ranks {
            if ranks.get_mut(slot as usize)?.replace(rank).is_some() {
                return None;
            }
        }
        if entries
            .iter()
            .zip(&ranks)
            .any(|(entry, rank)| matches!(entry, Entry::Absent) == rank.is_some())
            || self
                .activations
                .iter()
                .any(|&slot| !ranks.get(slot as usize).is_some_and(Option::is_some))
        {
            return None;
        }
        for transition in &self.transitions {
            let mut cursor = transition.slot;
            for depth in 0.. {
                let Some(parent) = returning[cursor as usize] else {
                    break;
                };
                if depth >= 256 {
                    return None;
                }
                cursor = self.transitions[parent].slot;
            }
        }
        let link_valid = |edge: &Link| {
            (edge.id as usize) < slots
                && (edge.source as usize) < slots
                && edge.destination.is_none_or(|d| {
                    (d.port as usize) < slots
                        && ranks.get(d.owner as usize).is_some_and(Option::is_some)
                })
        };
        if !self.signals.iter().all(&link_valid) {
            return None;
        }
        for (slot, outputs) in self.publications {
            let bound = returning.get(slot as usize)?;
            for output in &outputs {
                if output.port as usize >= slots || !output.links.iter().all(&link_valid) {
                    return None;
                }
                // The source occurrence determines the return state. An
                // immediate wake belongs to that same transaction.
                if let Some(pc) = *bound
                    && output.links.iter().any(|edge| {
                        edge.delay == 0
                            && edge.destination.is_some_and(|d| {
                                d.input
                                    && d.owner != self.transitions[pc].slot
                                    && returning[d.owner as usize] != Some(pc)
                            })
                    })
                {
                    return None;
                }
            }
            let row = publications.get_mut(slot as usize)?;
            if !row.is_empty() || ranks[slot as usize].is_none() {
                return None;
            }
            *row = outputs;
        }
        let mut link_events = vec![false; slots];
        let mut port_events = vec![false; slots];
        for point in self.events {
            let marked = match point {
                FlowPoint::Output { node, slot } => {
                    let port = publications.get(node as usize)?.get(slot)?.port as usize;
                    port_events.get_mut(port)?
                }
                FlowPoint::Link(link) => link_events.get_mut(link as usize)?,
            };
            if std::mem::replace(marked, true) {
                return None;
            }
        }
        let mut scans = Vec::with_capacity(self.scans.len());
        let mut ball_returns = Vec::new();
        let unobserved =
            |port: u32, edge: &Link| !port_events[port as usize] && !link_events[edge.id as usize];
        for (slot, rule) in self.scans {
            let i = slot as usize;
            let [done, step] = publications.get(i)?.as_slice() else {
                return None;
            };
            let [hit, miss] = publications.get(rule.comparison as usize)?.as_slice() else {
                return None;
            };
            let edge = |output: &Output| {
                let [edge] = output.links.as_slice() else {
                    return None;
                };
                unobserved(output.port, edge).then_some(*edge)
            };
            let (done, step, hit, miss) = (edge(done)?, edge(step)?, edge(hit)?, edge(miss)?);
            let sample = step.destination?;
            let depth = matches!(rule.condition, scan::Condition::BelowDepth { .. });
            let comparison_effect = if depth {
                Effect::Test
            } else {
                Effect::BoxBoxIntersection
            };
            let same_scope = |node: u32| {
                returning[i].is_some() && returning.get(node as usize) == Some(&returning[i])
            };
            let parameter = |p: u32| (p as usize) < slots;
            let parameters_valid = match rule.condition {
                scan::Condition::BelowDepth { height, limit } => {
                    parameter(height) && parameter(limit)
                }
                scan::Condition::BallIntersection {
                    ball,
                    member_hierarchy,
                    ball_hierarchy,
                } => parameter(ball) && parameter(member_hierarchy) && parameter(ball_hierarchy),
            };
            if entries[i].effect() != Some(Effect::GroupIterator)
                || entries.get(rule.comparison as usize)?.effect() != Some(comparison_effect)
                || step.delay != 0
                || !sample.input
                || !same_scope(sample.owner)
                || !same_scope(rule.comparison)
                || !parameters_valid
                || [done, miss].iter().any(|edge| {
                    edge.delay != 1 || edge.destination.is_none_or(|d| !d.input || d.owner != slot)
                })
                || hit.delay != 0
                || hit
                    .destination
                    .is_none_or(|d| !d.input || !same_scope(d.owner))
            {
                return None;
            }
            if depth {
                let [measured] = publications.get(sample.owner as usize)?.as_slice() else {
                    return None;
                };
                let measured = edge(measured)?;
                if rule.respawn.is_some()
                    || entries[sample.owner as usize].effect() != Some(Effect::Op)
                    || measured.delay != 0
                    || measured
                        .destination
                        .is_none_or(|d| !d.input || d.owner != rule.comparison)
                {
                    return None;
                }
            } else {
                let respawn = rule.respawn?;
                let stop = hit.destination?.owner;
                let manager = self.transitions[returning[i]?].slot;
                if sample.owner != rule.comparison
                    || !same_scope(respawn)
                    || ![respawn, stop]
                        .into_iter()
                        .all(|s| matches!(entries[s as usize], Entry::Transition(_)))
                {
                    return None;
                }
                let [ready] = publications.get(respawn as usize)?.as_slice() else {
                    return None;
                };
                let resume = edge(ready)?;
                if resume.delay != 0 || resume.destination?.port != done.destination?.port {
                    return None;
                }
                let [off, over] = publications.get(stop as usize)?.as_slice() else {
                    return None;
                };
                let [wait, announce] = off.links.as_slice() else {
                    return None;
                };
                let off_output = announce.destination?;
                let over_output = edge(over)?.destination?;
                if wait.delay != 1
                    || wait
                        .destination
                        .is_none_or(|d| !d.input || d.owner != respawn)
                    || announce.delay != 0
                    || off_output.input
                    || off_output.owner != manager
                    || over.links[0].delay != 0
                    || over_output.input
                    || over_output.owner != manager
                    || !unobserved(off.port, wait)
                    || !unobserved(off.port, announce)
                {
                    return None;
                }
                ball_returns.push((
                    respawn,
                    BallReturn::Respawned {
                        ready: ready.port,
                        scan: resume.destination?,
                    },
                ));
                ball_returns.push((
                    stop,
                    BallReturn::Stopped {
                        off: off.port,
                        wait: *wait,
                        announce: off_output.port,
                        game_over: over.port,
                        finish: over_output.port,
                    },
                ));
            }
            let Entry::Action(Action::Effect(Effect::GroupIterator)) = entries[i] else {
                return None;
            };
            entries[i] = Entry::Scan(scans.len());
            scans.push(BoundScan {
                condition: rule.condition,
                done,
                hit: hit.destination?,
                miss,
            });
        }
        let mut activity = Reactions::from_slices(
            slots,
            self.transitions.iter().map(|transition| {
                (
                    &self.activations[transition.ready.clone()],
                    &self.signals[transition.signals.clone()],
                )
            }),
        );
        activity.bind_outputs(&publications);
        let mut typed_returns: Vec<_> = (0..slots).map(|_| None).collect();
        for (slot, phase) in ball_returns {
            if typed_returns[slot as usize].replace(phase).is_some() {
                return None;
            }
        }
        let mut routes: Vec<_> = publications
            .into_iter()
            .zip(typed_returns)
            .map(|(outputs, phase)| match phase {
                Some(phase) => Route::Ball {
                    phase: Box::new(phase),
                    outputs,
                },
                None => Route::compile(outputs, &port_events, &link_events),
            })
            .collect();
        for (source, target) in self.arithmetic_continuations {
            let (source, target) = (source as usize, target as usize);
            let Route::Immediate {
                port,
                link,
                destination,
                fused,
                ..
            } = routes.get_mut(source)?
            else {
                return None;
            };
            let (Entry::Action(first), Entry::Action(action)) =
                (entries[source], *entries.get(target)?)
            else {
                return None;
            };
            if fused.is_some()
                || !first.fuses_arithmetic_with(action)
                || destination.owner as usize != target
                || source == target
                || returning[source].is_none()
                || returning[source] != returning[target]
                || port_events[*port as usize]
                || link_events[*link as usize]
                || !matches!(
                    action.effect(),
                    Effect::Op | Effect::Test | Effect::VolumeControl
                )
            {
                return None;
            }
            *fused = Some(action);
        }
        let transitions = self
            .transitions
            .into_iter()
            .zip(&activity.scopes)
            .map(|(t, layout)| {
                let direct = layout.entries.len() <= 1
                    && self.signals[t.signals.clone()]
                        .iter()
                        .all(|edge| !link_events[edge.id as usize]);
                BoundTransition {
                    slot: t.slot,
                    signals: t.signals,
                    ready: t.ready.start,
                    entries: layout.entries.clone(),
                    children: layout.children.clone(),
                    direct,
                }
            })
            .collect();
        Some(Machines {
            entries,
            transitions,
            signals: self.signals,
            activations: self
                .activations
                .into_iter()
                .map(|slot| {
                    (
                        slot,
                        ranks[slot as usize].expect("validated activation rank"),
                    )
                })
                .collect(),
            routes,
            scans,
            energy: None,
            energy_frame: None,
            reward_frame: None,
            link_events,
            port_events,
            ranks: ranks.into_iter().map(Option::unwrap_or_default).collect(),
            returning,
            activity: Arc::new(activity),
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum Entry {
    Absent,
    Action(Action),
    Energy(Action),
    Transition(usize),
    Scan(usize),
}

impl Entry {
    fn effect(self) -> Option<Effect> {
        match self {
            Self::Action(action) | Self::Energy(action) => Some(action.effect()),
            Self::Scan(_) => Some(Effect::GroupIterator),
            _ => None,
        }
    }
}

#[derive(Debug)]
enum Route {
    Silent,
    Terminal {
        port: u32,
        observed: bool,
    },
    Immediate {
        port: u32,
        link: u32,
        destination: Destination,
        fused: Option<Action>,
        output_observed: bool,
        link_observed: bool,
    },
    Channels(Vec<Output>),
    Ball {
        phase: Box<BallReturn>,
        outputs: Vec<Output>,
    },
}

#[derive(Debug)]
enum BallReturn {
    Respawned {
        ready: u32,
        scan: Destination,
    },
    Stopped {
        off: u32,
        wait: Link,
        announce: u32,
        game_over: u32,
        finish: u32,
    },
}

impl Route {
    fn compile(outputs: Vec<Output>, port_events: &[bool], link_events: &[bool]) -> Self {
        match outputs.as_slice() {
            [] => Self::Silent,
            [output] => match output.links.as_slice() {
                [] => Self::Terminal {
                    port: output.port,
                    observed: port_events[output.port as usize],
                },
                [
                    Link {
                        id,
                        delay: 0,
                        destination: Some(destination),
                        ..
                    },
                ] if destination.input => Self::Immediate {
                    port: output.port,
                    link: *id,
                    destination: *destination,
                    fused: None,
                    output_observed: port_events[output.port as usize],
                    link_observed: link_events[*id as usize],
                },
                _ => Self::Channels(outputs),
            },
            _ => Self::Channels(outputs),
        }
    }
}

#[derive(Debug)]
pub struct Machines {
    entries: Vec<Entry>,
    transitions: Vec<BoundTransition>,
    signals: Vec<Link>,
    activations: Vec<(u32, i32)>,
    routes: Vec<Route>,
    scans: Vec<BoundScan>,
    energy: Option<EnergyPoll>,
    energy_frame: Option<BoundEnergyFrame>,
    reward_frame: Option<BoundRewardFrame>,
    link_events: Vec<bool>,
    port_events: Vec<bool>,
    ranks: Vec<i32>,
    returning: Vec<Option<usize>>,
    activity: Arc<Reactions>,
}

#[derive(Debug)]
struct BoundTransition {
    slot: u32,
    signals: Range<usize>,
    ready: usize,
    entries: Range<usize>,
    children: Range<usize>,
    direct: bool,
}

#[derive(Debug)]
struct BoundScan {
    condition: scan::Condition,
    done: Link,
    hit: Destination,
    miss: Link,
}

/// A poll at the original Op's queue position, with the original signals
/// for each branch that resumes it on the next frame.
#[derive(Debug)]
pub struct EnergyPoll {
    pub node: u32,
    pub binding: energy::Binding,
    pub wait: Link,
    pub empty: Link,
    pub deducted: Link,
    pub frame: Option<EnergyFrame>,
}

/// Imported state needed to enter the native score cadence from its scheduler
/// slot. The listed phases are in authored execution order.
#[derive(Debug)]
pub struct EnergyFrame {
    pub entry: u32,
    pub sample_score: u32,
    pub draw_score: u32,
    pub clock: u32,
    pub countdown: u32,
    pub control_ports: Vec<u32>,
    pub binding: energy::FrameBinding,
}

#[derive(Debug)]
struct BoundEnergyFrame {
    root: usize,
    countdown: usize,
    periodic: u64,
    poll: u64,
    control_ports: Vec<u32>,
    binding: energy::FrameBinding,
}

/// Slots for the repeating reward update and its distance-check countdown.
#[derive(Debug)]
pub struct RewardFrame {
    pub entry: u32,
    pub controller: u32,
    pub proximity: u32,
    pub proximity_delay: u32,
    pub event_ports: Vec<u32>,
}

#[derive(Debug)]
struct BoundRewardFrame {
    root: usize,
    controller: u64,
    proximity: u64,
    frame: RewardFrame,
}

#[derive(Debug, Default)]
struct Transaction {
    ready: Vec<(u32, i32)>,
    pending: Vec<Link>,
    inputs: Vec<(u32, Option<Destination>)>,
    iterations: u64,
}

impl Transaction {
    fn begin_action<H: Host>(&mut self, max_iterations: u32) -> Result<(), H::Error> {
        if self.iterations > u64::from(max_iterations) {
            return Err(H::machine_error("machine transition iteration limit"));
        }
        self.iterations += 1;
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct State {
    transactions: Vec<Transaction>,
}

impl Machines {
    pub fn bind_reward_frame(&mut self, frame: RewardFrame) {
        let Entry::Transition(root) = self.entries[frame.entry as usize] else {
            return;
        };
        let transition = &self.transitions[root];
        if transition.children.len() != 1
            || self.returning[frame.controller as usize] != Some(root)
            || self.returning[frame.proximity as usize] != Some(root)
        {
            return;
        }
        let bit = |actor| {
            self.activations
                .iter()
                .skip(transition.ready)
                .take(64)
                .position(|&(slot, _)| slot == actor)
                .map(|index| 1_u64 << index)
        };
        if let (Some(controller), Some(proximity)) = (bit(frame.controller), bit(frame.proximity)) {
            self.reward_frame = Some(BoundRewardFrame {
                root,
                controller,
                proximity,
                frame,
            });
        }
    }

    pub fn bind_energy(&mut self, mut poll: EnergyPoll) {
        self.energy_frame = poll
            .frame
            .take()
            .and_then(|frame| self.bind_energy_frame(frame, poll.node));
        self.entries[poll.node as usize] = Entry::Energy(Action::Effect(Effect::Op));
        self.energy = Some(poll);
    }

    fn bind_energy_frame(&self, frame: EnergyFrame, poll: u32) -> Option<BoundEnergyFrame> {
        let Entry::Transition(root) = self.entries[frame.entry as usize] else {
            return None;
        };
        let Entry::Transition(countdown) = self.entries[frame.countdown as usize] else {
            return None;
        };
        if self.returning[frame.countdown as usize] != Some(root)
            || self.returning[poll as usize] != Some(countdown)
        {
            return None;
        }
        let ready_mask = |pc, sequence: &[u32]| {
            let transition: &BoundTransition = &self.transitions[pc];
            if transition.children.len() != 1 {
                return None;
            }
            let mut mask = 0;
            let mut candidates = self
                .activations
                .iter()
                .skip(transition.ready)
                .take(64)
                .enumerate();
            for node in sequence {
                let (bit, _) = candidates.find(|(_, (slot, rank))| slot == node && *rank == 0)?;
                if self.returning[*node as usize] != Some(pc) {
                    return None;
                }
                mask |= 1 << bit;
            }
            Some(mask)
        };
        Some(BoundEnergyFrame {
            root,
            countdown,
            periodic: ready_mask(
                root,
                &[
                    frame.sample_score,
                    frame.draw_score,
                    frame.clock,
                    frame.countdown,
                ],
            )?,
            poll: ready_mask(countdown, &[poll])?,
            control_ports: frame.control_ports,
            binding: frame.binding,
        })
    }

    pub fn reset_delays(&self, state: &mut State, node: u32) {
        if let Some(Entry::Transition(pc)) = self.entries.get(node as usize)
            && let Some(transaction) = state.transactions.get_mut(*pc)
        {
            transaction.pending.clear();
        }
    }

    pub fn subscriptions(&self) -> &Arc<Reactions> {
        &self.activity
    }

    pub fn effect(&self, slot: u32) -> Option<Effect> {
        self.entries.get(slot as usize)?.effect()
    }

    pub fn run<H: Host>(
        &self,
        entry: u32,
        host: &mut H,
        state: &mut State,
        max_iterations: u32,
    ) -> Result<(), H::Error> {
        let mut pc = match self
            .entries
            .get(entry as usize)
            .copied()
            .unwrap_or(Entry::Absent)
        {
            Entry::Absent => return Err(H::machine_error("unknown machine transition")),
            Entry::Action(action) | Entry::Energy(action) => {
                return host.run_action(entry, action, false);
            }
            Entry::Scan(_) => {
                return host.run_action(entry, Action::Effect(Effect::GroupIterator), false);
            }
            Entry::Transition(pc) => pc,
        };
        if state.transactions.len() != self.transitions.len() {
            state
                .transactions
                .resize_with(self.transitions.len(), Transaction::default);
        }
        let trace = host.trace_unbound_flow();
        if !trace
            && max_iterations >= 7
            && let Some(frame) = self.energy_frame.as_ref().filter(|frame| frame.root == pc)
            && self.is_periodic_energy_frame(frame, state, host)
            && host.advance_energy_frame(frame.binding)?
        {
            return Ok(());
        }
        if !trace
            && max_iterations >= 2
            && let Some(reward) = self.reward_frame.as_ref().filter(|frame| frame.root == pc)
        {
            let transition = &self.transitions[pc];
            let active = host.ready_word(transition.children.start);
            if active != 0
                && active & !(reward.controller | reward.proximity) == 0
                && state.transactions[pc].pending.is_empty()
                && transition
                    .entries
                    .clone()
                    .all(|word| host.entry_word(word) == 0)
                && reward.frame.event_ports.iter().all(|&pin| !host.pin(pin))
                && host.advance_reward_frame(
                    reward.frame.controller,
                    active & reward.controller != 0,
                    (active & reward.proximity != 0).then_some(reward.frame.proximity_delay),
                )?
            {
                return Ok(());
            }
        }
        let mut next_action = None;
        self.start(pc, &mut state.transactions[pc], host, trace)?;
        loop {
            let transaction = &mut state.transactions[pc];
            if let Some(slot) = next_action
                .take()
                .or_else(|| transaction.ready.pop().map(|(slot, _)| slot))
            {
                transaction.begin_action::<H>(max_iterations)?;
                match self.entries[slot as usize] {
                    // Full flow tracing and small iteration budgets use the
                    // authored path, which contains up to seven actions.
                    Entry::Energy(_) if !trace && max_iterations >= 7 => {
                        let poll = self.energy.as_ref().expect("bound energy poll");
                        let edge = match host.run_energy(slot, poll.binding)? {
                            Some(energy::Return::TimeNotDue) => Some(poll.wait),
                            Some(energy::Return::NoPoints) => Some(poll.empty),
                            Some(energy::Return::Deducted) => Some(poll.deducted),
                            None => None,
                        };
                        if let Some(edge) = edge {
                            crate::signals::queue_delay(host, &mut transaction.pending, edge);
                        }
                    }
                    Entry::Action(action) | Entry::Energy(action) => {
                        host.run_action(slot, action, true)?;
                        next_action =
                            self.continue_from(pc, slot, transaction, host, trace, max_iterations)?;
                    }
                    Entry::Scan(index) => {
                        let scan = &self.scans[index];
                        let outcome = if trace {
                            host.run_action(slot, Action::Effect(Effect::GroupIterator), true)?;
                            None
                        } else {
                            host.run_scan(slot, scan.condition)?
                        };
                        match outcome {
                            Some(scan::Outcome::Restart) => crate::signals::queue_delay(
                                host,
                                &mut transaction.pending,
                                scan.done,
                            ),
                            Some(scan::Outcome::Continue) => crate::signals::queue_delay(
                                host,
                                &mut transaction.pending,
                                scan.miss,
                            ),
                            Some(scan::Outcome::Hit) => {
                                self.wake(host, &mut transaction.ready, scan.hit)
                            }
                            None => {
                                next_action = self.continue_from(
                                    pc,
                                    slot,
                                    transaction,
                                    host,
                                    trace,
                                    max_iterations,
                                )?
                            }
                        }
                    }
                    Entry::Transition(next) => {
                        host.change_flags(slot, QUEUED, 0);
                        pc = next;
                        self.start(pc, &mut state.transactions[pc], host, trace)?;
                    }
                    Entry::Absent => unreachable!("validated activation"),
                }
            } else {
                let slot = self.transitions[pc].slot;
                self.finish(pc, &mut transaction.pending, host, trace)?;
                if slot == entry {
                    return Ok(());
                }
                pc = self.returning[slot as usize].expect("validated continuation");
                next_action = self.continue_from(
                    pc,
                    slot,
                    &mut state.transactions[pc],
                    host,
                    trace,
                    max_iterations,
                )?;
            }
        }
    }

    fn is_periodic_energy_frame<H: Host>(
        &self,
        frame: &BoundEnergyFrame,
        state: &State,
        host: &H,
    ) -> bool {
        // The bypass leaves the periodic activations in place. The authored
        // dispatcher can immediately handle the next message, reset or view.
        [(frame.root, frame.periodic), (frame.countdown, frame.poll)]
            .into_iter()
            .all(|(pc, ready)| {
                let transition = &self.transitions[pc];
                host.ready_word(transition.children.start) == ready
                    && state.transactions[pc].pending.is_empty()
                    && transition
                        .entries
                        .clone()
                        .all(|word| host.entry_word(word) == 0)
            })
            && frame.control_ports.iter().all(|&port| !host.pin(port))
    }

    fn start<H: Host>(
        &self,
        pc: usize,
        transaction: &mut Transaction,
        host: &mut H,
        trace: bool,
    ) -> Result<(), H::Error> {
        let transition = &self.transitions[pc];
        transaction.iterations = 0;
        if !trace && transition.direct {
            if !transition.entries.is_empty() {
                let active = host.entry_word(transition.entries.start);
                let edges = &self.signals[transition.signals.clone()];
                // The single word is the complete guard snapshot. Clear all
                // sources before publishing any destination.
                let mut bits = active;
                while bits != 0 {
                    let edge = edges[bits.trailing_zeros() as usize];
                    bits &= bits - 1;
                    if edge.delay != 0 {
                        crate::signals::queue_delay(host, &mut transaction.pending, edge);
                    }
                    host.set_pin(edge.source, false);
                }
                let mut bits = active;
                while bits != 0 {
                    let edge = edges[bits.trailing_zeros() as usize];
                    bits &= bits - 1;
                    if edge.delay == 0
                        && let Some(destination) = edge.destination
                    {
                        host.set_pin(destination.port, true);
                        if destination.input {
                            host.change_flags(destination.owner, 0, ACTIVE);
                        }
                    }
                }
            }
        } else {
            self.sample_entries(transition, transaction, host, trace)?;
        }
        for word in transition.children.clone().rev() {
            let mut bits = host.ready_word(word);
            let offset = transition.ready + (word - transition.children.start) * 64;
            while bits != 0 {
                let bit = 63 - bits.leading_zeros();
                bits ^= 1 << bit;
                let action = self.activations[offset + bit as usize];
                host.change_flags(action.0, 0, QUEUED);
                transaction.ready.push(action);
            }
        }
        Ok(())
    }

    fn sample_entries<H: Host>(
        &self,
        transition: &BoundTransition,
        transaction: &mut Transaction,
        host: &mut H,
        trace: bool,
    ) -> Result<(), H::Error> {
        let entries = &transition.entries;
        for word in entries.clone() {
            let mut bits = host.entry_word(word);
            let offset = transition.signals.start + (word - entries.start) * 64;
            while bits != 0 {
                let edge = self.signals[offset + bits.trailing_zeros() as usize];
                bits &= bits - 1;
                if edge.delay != 0 {
                    crate::signals::queue_delay(host, &mut transaction.pending, edge);
                    transaction.inputs.push((edge.source, None));
                } else {
                    if edge.destination.is_some() && (trace || self.link_events[edge.id as usize]) {
                        host.link(edge.id)?;
                    }
                    transaction.inputs.push((edge.source, edge.destination));
                }
            }
        }
        // Sample all signal guards before clearing or publishing any input.
        for &(port, _) in &transaction.inputs {
            host.set_pin(port, false);
        }
        for (_, destination) in transaction.inputs.drain(..) {
            if let Some(destination) = destination {
                host.set_pin(destination.port, true);
                if destination.input {
                    host.change_flags(destination.owner, 0, ACTIVE);
                }
            }
        }
        Ok(())
    }

    /// A single immediate edge can become the next ordered action without
    /// round-tripping through the queue. The priority and deduplication rules
    /// are the same as for an output with multiple destinations.
    fn continue_from<H: Host>(
        &self,
        pc: usize,
        mut slot: u32,
        transaction: &mut Transaction,
        host: &mut H,
        trace: bool,
        max_iterations: u32,
    ) -> Result<Option<u32>, H::Error> {
        loop {
            let ready = &mut transaction.ready;
            match &self.routes[slot as usize] {
                Route::Silent => {}
                Route::Terminal { port, observed } => {
                    if host.take_pin(*port) && (trace || *observed) {
                        host.output(slot, 0)?;
                    }
                }
                Route::Immediate {
                    port,
                    link,
                    destination,
                    fused,
                    output_observed,
                    link_observed,
                } => {
                    if !host.take_pin(*port) {
                        return Ok(None);
                    }
                    if trace || *output_observed {
                        host.output(slot, 0)?;
                    }
                    if trace || *link_observed {
                        host.link(*link)?;
                    }
                    host.set_pin(destination.port, true);
                    let target = destination.owner;
                    if target != self.transitions[pc].slot {
                        let old = host.change_flags(target, 0, ACTIVE | QUEUED);
                        if old & QUEUED == 0 {
                            let rank = self.ranks[target as usize];
                            if ready.last().is_none_or(|&(_, r)| rank >= r) {
                                if !trace && let Some(action) = *fused {
                                    transaction.begin_action::<H>(max_iterations)?;
                                    host.run_action(target, action, true)?;
                                    slot = target;
                                    continue;
                                }
                                return Ok(Some(target));
                            }
                            enqueue(ready, target, rank);
                        }
                    }
                }
                Route::Ball { phase, .. } if !trace => match **phase {
                    BallReturn::Respawned { ready: port, scan } => {
                        if host.take_pin(port) {
                            self.wake(host, ready, scan);
                        }
                    }
                    BallReturn::Stopped {
                        off,
                        wait,
                        announce,
                        game_over,
                        finish,
                    } => {
                        if host.take_pin(off) {
                            crate::signals::queue_delay(host, &mut transaction.pending, wait);
                            host.set_pin(announce, true);
                        }
                        if host.take_pin(game_over) {
                            host.set_pin(finish, true);
                        }
                    }
                },
                Route::Channels(outputs) | Route::Ball { outputs, .. } => {
                    if let Some(channel) = next_output(host, slot, outputs, 0) {
                        self.dispatch_outputs(
                            pc,
                            slot,
                            outputs,
                            channel,
                            transaction,
                            host,
                            trace,
                        )?;
                    }
                }
            }
            return Ok(None);
        }
    }

    fn wake<H: Host>(&self, host: &mut H, ready: &mut Vec<(u32, i32)>, target: Destination) {
        host.set_pin(target.port, true);
        let old = host.change_flags(target.owner, 0, ACTIVE | QUEUED);
        if old & QUEUED == 0 {
            enqueue(ready, target.owner, self.ranks[target.owner as usize]);
        }
    }

    fn dispatch_outputs<H: Host>(
        &self,
        pc: usize,
        slot: u32,
        outputs: &[Output],
        mut channel: usize,
        transaction: &mut Transaction,
        host: &mut H,
        trace: bool,
    ) -> Result<(), H::Error> {
        let ready = &mut transaction.ready;
        let boundary = self.transitions[pc].slot;
        loop {
            let output = &outputs[channel];
            host.set_pin(output.port, false);
            if trace || self.port_events[output.port as usize] {
                host.output(slot, channel)?;
            }
            for &edge in &output.links {
                if edge.delay != 0 {
                    crate::signals::queue_delay(host, &mut transaction.pending, edge);
                } else if let Some(destination) = edge.destination {
                    if trace || self.link_events[edge.id as usize] {
                        host.link(edge.id)?;
                    }
                    host.set_pin(destination.port, true);
                    if destination.input && destination.owner != boundary {
                        let target = destination.owner;
                        let old = host.change_flags(target, 0, ACTIVE | QUEUED);
                        if old & QUEUED == 0 {
                            enqueue(ready, target, self.ranks[target as usize]);
                        }
                    }
                }
            }
            // Traversal can activate a later output. Read activity again
            // after applying this channel's signals and callbacks.
            let Some(next) = next_output(host, slot, outputs, channel + 1) else {
                return Ok(());
            };
            channel = next;
        }
    }

    fn finish<H: Host>(
        &self,
        pc: usize,
        pending: &mut Vec<Link>,
        host: &mut H,
        trace: bool,
    ) -> Result<(), H::Error> {
        let transition = &self.transitions[pc];
        let mut surviving = 0;
        for i in 0..pending.len() {
            let edge = pending[i];
            let delay = host.delay(edge.id);
            *delay -= 1;
            if *delay > 0 {
                pending[surviving] = edge;
                surviving += 1;
            } else {
                *delay = 0;
                if let Some(destination) = edge.destination {
                    if trace || self.link_events[edge.id as usize] {
                        host.link(edge.id)?;
                    }
                    host.set_pin(destination.port, true);
                    host.change_flags(destination.owner, 0, ACTIVE);
                }
            }
        }
        pending.truncate(surviving);
        let active = !pending.is_empty() || host.any_live(transition.children.clone());
        host.change_flags(transition.slot, ACTIVE, u32::from(active));
        Ok(())
    }
}

fn next_output<H: Host>(
    host: &H,
    actor: u32,
    outputs: &[Output],
    mut next: usize,
) -> Option<usize> {
    while next < outputs.len() {
        if outputs.len() > 1
            && let Some(bits) = host.output_word(actor, next / 64)
        {
            let active = bits & (u64::MAX << (next % 64));
            if active != 0 {
                return Some((next / 64) * 64 + active.trailing_zeros() as usize);
            }
            next = (next / 64 + 1) * 64;
        } else if host.pin(outputs[next].port) {
            return Some(next);
        } else {
            next += 1;
        }
    }
    None
}

fn enqueue(ready: &mut Vec<(u32, i32)>, target: u32, rank: i32) {
    if ready.last().is_none_or(|&(_, r)| rank >= r) {
        ready.push((target, rank));
    } else {
        let index = ready
            .iter()
            .rposition(|&(_, r)| rank >= r)
            .map_or(0, |index| index + 1);
        ready.insert(index, (target, rank));
    }
}
