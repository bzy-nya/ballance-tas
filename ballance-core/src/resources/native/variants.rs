//! Store preparation changes against the common scene topology.
use super::{Prepared, Schedule};
use crate::tas_support::events::EventImage;
use ballance_runtime::{machines::Action, scan::Rule};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use virtools_runtime::assets::{
    behavior::{Behavior, Link, Port},
    frozen::ScheduleSpec,
};

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Patch<T>(BTreeMap<u32, Option<T>>);

impl<T: Clone + PartialEq> Patch<T> {
    fn between(base: &BTreeMap<u32, T>, prepared: &BTreeMap<u32, T>) -> Self {
        Self(
            base.keys()
                .filter(|id| !prepared.contains_key(id))
                .map(|&id| (id, None))
                .chain(
                    prepared
                        .iter()
                        .filter(|(id, value)| base.get(id) != Some(*value))
                        .map(|(&id, value)| (id, Some(value.clone()))),
                )
                .collect(),
        )
    }

    fn apply(self, table: &mut BTreeMap<u32, T>) {
        for (id, value) in self.0 {
            if let Some(value) = value {
                table.insert(id, value);
            } else {
                table.remove(&id);
            }
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Variant {
    behaviors: Patch<Behavior>,
    ports: Patch<Port>,
    links: Patch<Link>,
    child_order: Patch<Vec<u32>>,
    actions: Patch<Action>,
    arithmetic: Option<Vec<(u32, u32)>>,
    scans: Option<Vec<(u32, Rule)>>,
    events: EventImage,
    removed_play_minions: usize,
}

impl Variant {
    pub(super) fn new(base: &ScheduleSpec, prepared: Prepared) -> Self {
        let prepared_spec = ScheduleSpec::from_schedule(prepared.schedule);
        Self {
            behaviors: Patch::between(&base.graph.behaviors, &prepared_spec.graph.behaviors),
            ports: Patch::between(&base.graph.ports, &prepared_spec.graph.ports),
            links: Patch::between(&base.graph.links, &prepared_spec.graph.links),
            child_order: Patch::between(
                &base.graph.prepared_child_order,
                &prepared_spec.graph.prepared_child_order,
            ),
            actions: Patch::between(&base.actions, &prepared_spec.actions),
            arithmetic: (base.arithmetic != prepared_spec.arithmetic)
                .then_some(prepared_spec.arithmetic),
            scans: (base.scans != prepared_spec.scans).then_some(prepared_spec.scans),
            events: prepared.events,
            removed_play_minions: prepared.removed_play_minions,
        }
    }

    pub(super) fn expand(self, base: &ScheduleSpec, slots: usize) -> crate::Result<Prepared> {
        let mut spec = base.clone();
        self.behaviors.apply(&mut spec.graph.behaviors);
        self.ports.apply(&mut spec.graph.ports);
        self.links.apply(&mut spec.graph.links);
        self.child_order.apply(&mut spec.graph.prepared_child_order);
        self.actions.apply(&mut spec.actions);
        spec.arithmetic = self.arithmetic.unwrap_or(spec.arithmetic);
        spec.scans = self.scans.unwrap_or(spec.scans);
        let Schedule { graph, plan } = spec.expand(
            slots,
            self.events
                .signals
                .iter()
                .map(|(point, _)| *point)
                .collect(),
        )?;
        Ok(Prepared {
            schedule: Schedule { graph, plan },
            events: self.events,
            removed_play_minions: self.removed_play_minions,
        })
    }
}
