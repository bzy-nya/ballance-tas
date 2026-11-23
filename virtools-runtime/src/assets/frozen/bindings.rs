//! Bind a machine's lifecycle operations and wake targets to scene slots.
use super::{BehaviorOwner, Graph};
use crate::{Error, Result};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Reset {
    Enter(u32),
    Suspend(u32),
    Restore(u32),
}

#[derive(Debug)]
pub(super) struct Bindings {
    pub owners: Vec<Option<u32>>,
    pub parameter_owners: Vec<Option<u32>>,
    pub ancestors: Vec<Vec<u32>>,
    pub wakes: Vec<Vec<u32>>,
    pub resets: Vec<Vec<Reset>>,
}

impl Bindings {
    pub(super) fn compile(
        slots: usize,
        graph: &Graph,
        owners: &BTreeMap<u32, BehaviorOwner>,
    ) -> Result<Self> {
        let mut parents = vec![None; slots];
        for (&id, actor) in &graph.behaviors {
            for &child in &actor.children {
                let parent = parents
                    .get_mut(child as usize)
                    .ok_or_else(|| Error("activation target outside scene".into()))?;
                if parent.replace(id).is_some() {
                    return Err(Error("duplicate activation binding".into()));
                }
            }
        }
        let mut direct_owners = vec![None; slots];
        let mut ordered_entries = Vec::new();
        for (&owner, definition) in owners {
            if owner as usize >= slots {
                return Err(Error("activation owner outside scene".into()));
            }
            for &entry in &definition.scripts {
                let target = direct_owners
                    .get_mut(entry as usize)
                    .ok_or_else(|| Error("activation entry outside scene".into()))?;
                target.get_or_insert(owner);
                ordered_entries.push((owner, entry));
            }
        }
        let mut bindings = Self {
            owners: vec![None; slots],
            parameter_owners: vec![None; slots],
            ancestors: vec![Vec::new(); slots],
            wakes: vec![Vec::new(); slots],
            resets: vec![Vec::new(); slots],
        };
        for &slot in graph.behaviors.keys() {
            let i = slot as usize;
            let ancestors = &mut bindings.ancestors[i];
            let mut next = slot;
            while let Some(parent) = parents[next as usize] {
                if ancestors.len() == 256 {
                    return Err(Error("activation binding exceeds its depth limit".into()));
                }
                ancestors.push(parent);
                next = parent;
            }
            bindings.parameter_owners[i] = direct_owners[next as usize];
            for &(owner, entry) in &ordered_entries {
                if entry == slot || ancestors.contains(&entry) {
                    bindings.owners[i].get_or_insert(owner);
                    bindings.wakes[i].push(entry);
                }
            }
            lower_reset(graph, slot, &mut bindings.resets[i]);
        }
        Ok(bindings)
    }
}

fn lower_reset(graph: &Graph, slot: u32, commands: &mut Vec<Reset>) {
    commands.push(Reset::Enter(slot));
    for &subordinate in &graph.behaviors[&slot].children {
        commands.push(Reset::Suspend(subordinate));
        lower_reset(graph, subordinate, commands);
    }
    commands.push(Reset::Restore(slot));
}
