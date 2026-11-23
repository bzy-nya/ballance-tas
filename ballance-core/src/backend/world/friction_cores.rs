//! The retail all-core vectors include a separate entry for a fixed support
//! in each friction system that touches it.
use super::{Body, Contact};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct CoreVectors(Vec<Vec<u32>>);

impl CoreVectors {
    fn owner(&self, id: u32) -> Option<usize> {
        self.0.iter().position(|cores| cores.contains(&id))
    }

    pub fn containing(&self, movable: u32) -> Option<&[u32]> {
        self.owner(movable).map(|index| self.0[index].as_slice())
    }

    pub fn order(&self, movable: u32) -> &[u32] {
        &self.0[self.owner(movable).expect("missing friction system")]
    }

    pub fn connect(&mut self, first: u32, second: u32, bodies: &BTreeMap<u32, Body>) {
        let owner = |id| (!bodies[&id].fixed).then(|| self.owner(id)).flatten();
        match (owner(first), owner(second)) {
            (Some(a), Some(b)) if a != b => {
                // fusion_friction_systems transfers the donor from back to
                // front. A fixed core already in the receiver keeps its slot.
                let donor = std::mem::take(&mut self.0[b]);
                for id in donor.into_iter().rev() {
                    if !self.0[a].contains(&id) {
                        self.0[a].push(id);
                    }
                }
                self.0.swap_remove(b);
            }
            (Some(i), _) | (_, Some(i)) => {
                for id in [first, second] {
                    if !self.0[i].contains(&id) {
                        self.0[i].push(id);
                    }
                }
            }
            _ => self.0.push(vec![first, second]),
        }
    }

    pub fn prune<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a Contact>,
        bodies: &BTreeMap<u32, Body>,
    ) {
        let mut owners = BTreeMap::new();
        for (index, cores) in self.0.iter().enumerate() {
            for &id in cores {
                if bodies.get(&id).is_some_and(|body| !body.fixed) {
                    owners.insert(id, index);
                }
            }
        }
        let mut live = BTreeSet::new();
        for row in rows {
            let (a, b) = (row.key.a, row.key.b);
            if let Some(&index) = owners.get(&a).or_else(|| owners.get(&b)) {
                live.extend([(index, a), (index, b)]);
            }
        }
        for (index, cores) in self.0.iter_mut().enumerate() {
            cores.retain(|&id| live.contains(&(index, id)));
        }
        self.0.retain(|cores| !cores.is_empty());
    }

    pub fn split(&mut self, moving: &BTreeSet<u32>, pairs: &BTreeSet<(u32, u32)>) {
        let Some(index) = moving.iter().find_map(|&id| self.owner(id)) else {
            return;
        };
        let moved = |a, b| moving.contains(&a) || moving.contains(&b);
        let cores = &mut self.0[index];
        let mut retained = BTreeSet::new();
        let mut transferred = BTreeSet::new();
        for &(a, b) in pairs {
            if cores.contains(&a) && cores.contains(&b) {
                if moved(a, b) {
                    transferred.extend([a, b]);
                } else {
                    retained.extend([a, b]);
                }
            }
        }
        let donor = cores
            .iter()
            .rev()
            .copied()
            .filter(|id| transferred.contains(id))
            .collect::<Vec<_>>();
        cores.retain(|id| retained.contains(id));
        if !donor.is_empty() {
            self.0.push(donor);
        }
    }
}
