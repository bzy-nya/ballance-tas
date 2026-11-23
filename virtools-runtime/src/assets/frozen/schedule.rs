//! A single topology for saved behavior bindings and executable reactions.
use super::{Graph, Schedule};
use crate::{Error, Result};
use ballance_runtime::{
    machines::{Action, FlowPoint, Image, Transition},
    scan,
    signals::{Destination, Link, Output},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleSpec {
    pub graph: Graph,
    pub actions: BTreeMap<u32, Action>,
    pub arithmetic: Vec<(u32, u32)>,
    pub scans: Vec<(u32, scan::Rule)>,
}

impl ScheduleSpec {
    pub fn from_schedule(schedule: Schedule) -> Self {
        Self {
            graph: schedule.graph,
            actions: schedule.plan.actions.into_iter().collect(),
            arithmetic: schedule.plan.arithmetic_continuations,
            scans: schedule.plan.scans,
        }
    }

    pub fn expand(self, slots: usize, events: Vec<FlowPoint>) -> Result<Schedule> {
        let Self {
            graph,
            actions,
            arithmetic,
            scans,
        } = self;
        let mut ports = BTreeMap::new();
        for (&slot, node) in &graph.behaviors {
            for (&port, input) in node
                .input_ports
                .iter()
                .map(|port| (port, true))
                .chain(node.output_ports.iter().map(|port| (port, false)))
            {
                if ports.insert(port, (slot, input)).is_some() {
                    return Err(Error("native schedule port has multiple owners".into()));
                }
            }
            if node
                .children
                .iter()
                .any(|child| !graph.behaviors.contains_key(child))
            {
                return Err(Error("missing native schedule child".into()));
            }
        }
        let mut links = BTreeMap::new();
        let mut outgoing = BTreeMap::<u32, Vec<Link>>::new();
        for (&id, edge) in &graph.links {
            let Some(source) = edge.source_port else {
                continue;
            };
            let destination = edge
                .destination_port
                .map(|port| {
                    let &(owner, input) = ports
                        .get(&port)
                        .ok_or_else(|| Error("native schedule destination has no owner".into()))?;
                    Ok(Destination { port, owner, input })
                })
                .transpose()?;
            let link = Link {
                id,
                source,
                destination,
                delay: edge.initial_delay,
            };
            links.insert(id, link);
            outgoing.entry(source).or_default().push(link);
        }
        let mut plan = Image {
            slots,
            actions: actions.into_iter().collect(),
            events,
            arithmetic_continuations: arithmetic,
            scans,
            transitions: Vec::new(),
            signals: Vec::new(),
            activations: Vec::new(),
            publications: Vec::new(),
            ranks: Vec::new(),
        };
        for (&slot, node) in &graph.behaviors {
            plan.ranks.push((slot, node.priority));
            if !node.output_ports.is_empty() {
                let outputs = node
                    .output_ports
                    .iter()
                    .map(|&port| Output {
                        port,
                        links: outgoing.remove(&port).unwrap_or_default(),
                    })
                    .collect();
                plan.publications.push((slot, outputs));
            }
            if plan
                .actions
                .binary_search_by_key(&slot, |&(id, _)| id)
                .is_err()
            {
                let start = plan.signals.len();
                let ready = plan.activations.len();
                plan.signals
                    .extend(node.links.iter().filter_map(|id| links.get(id).copied()));
                plan.activations.extend(graph.ordered_children(slot));
                plan.transitions.push(Transition {
                    slot,
                    signals: start..plan.signals.len(),
                    ready: ready..plan.activations.len(),
                });
            }
        }
        Ok(Schedule { graph, plan })
    }
}
