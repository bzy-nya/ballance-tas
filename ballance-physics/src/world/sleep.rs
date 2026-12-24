//! Movement references and simulation-unit sleep decisions from Physics_RT.
use super::{FastSet, PhysicsWorld, math::V};
use crate::numerics::load;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub(super) struct Movement {
    pub serial: u64,
    pub(super) unit_rank: usize,
    pub(super) hull_psi_order: (usize, std::cmp::Reverse<usize>),
    pub state: u8,
    pub(super) fast: bool,
    pub(super) just_slowed: bool,
    pub(super) defer_split: bool,
    position: [[f32; 3]; 2],
    orientation: [[f32; 4]; 2],
    time: [f64; 2],
}

#[cfg(test)]
mod tests;

pub(super) fn core_is_fast(velocity: [f32; 3]) -> bool {
    let [x, y, z] = velocity.map(|value| {
        let wide = f64::from(value);
        wide * wide
    });
    // All three squares are exact. Away from 1, two binary64 additions
    // of nonnegative terms have too little error to change the decision.
    let square = (x + y) + z;
    if (square - 1.).abs() > 8. * f64::EPSILON {
        return square > 1.;
    }
    // Retail tests the sign of 1 - ((x² + y²) + z²) (0x10012311–0x1001234c).
    // A nonzero x87 difference near 1 keeps its sign when stored to f32.
    (load(x) + load(y)) + load(z) > load(1.)
}

impl Movement {
    pub(super) fn same_bits(&self, other: &Self) -> bool {
        self.serial == other.serial
            && self.unit_rank == other.unit_rank
            && self.hull_psi_order == other.hull_psi_order
            && self.state == other.state
            && self.fast == other.fast
            && self.just_slowed == other.just_slowed
            && self.defer_split == other.defer_split
            && self.position.map(|p| p.map(f32::to_bits))
                == other.position.map(|p| p.map(f32::to_bits))
            && self.orientation.map(|q| q.map(f32::to_bits))
                == other.orientation.map(|q| q.map(f32::to_bits))
            && self.time.map(f64::to_bits) == other.time.map(f64::to_bits)
    }

    pub fn new(time: f64, serial: u64) -> Self {
        Self {
            serial,
            unit_rank: 0,
            hull_psi_order: (usize::MAX, std::cmp::Reverse(0)),
            state: 8,
            fast: false,
            just_slowed: false,
            defer_split: false,
            position: [[0.; 3]; 2],
            orientation: [[0.; 4]; 2],
            time: [time; 2],
        }
    }
    pub fn revive(&mut self, time: f64) {
        self.state = 1;
        self.reset_reference_times(time);
    }
    pub(super) fn reset_reference_times(&mut self, time: f64) {
        self.time = [time; 2];
    }
    pub(super) fn rebase_clock(&mut self, old_time: f64) {
        self.time = self.time.map(|t| (t - old_time).min(0.));
    }
    fn moved(&self, index: usize, position: V, orientation: [f64; 4], radius: f32) -> bool {
        let d_f64: [f64; 3] =
            std::array::from_fn(|i| position[i] - f64::from(self.position[index][i]));
        let dist_f64 = (d_f64[2] * d_f64[2] + d_f64[1] * d_f64[1]) + d_f64[0] * d_f64[0];
        let limit = f64::from(if index == 0 { 0.01_f32 } else { 0.1_f32 });
        let lim2 = limit * limit;
        if dist_f64.is_finite() {
            let tol = (dist_f64 + lim2 + 1.0) * 1e-11;
            if dist_f64 > lim2 + tol {
                return true;
            }
            if dist_f64 < lim2 - tol {
                let r_f64 = self.orientation[index].map(f64::from);
                let cos = ((r_f64[3] * orientation[3] + r_f64[2] * orientation[2])
                    + r_f64[1] * orientation[1])
                    + r_f64[0] * orientation[0];
                let rad = f64::from(radius);
                let disp = ((1.0 - cos * cos) * 2.0) * rad * rad;
                let rlimit = f64::from(if index == 0 { 0.005_f32 } else { 0.2_f32 });
                let rlim2 = rlimit * rlimit;
                let rtol = (rad * rad + rlim2 + 1.0) * 1e-11;
                if cos.abs() < 4.0 && disp.is_finite() && (disp - rlim2).abs() > rtol {
                    return disp > rlim2;
                }
            }
        }
        self.moved_slow(index, position, orientation, radius)
    }
    #[cold]
    #[inline(never)]
    fn moved_slow(&self, index: usize, position: V, orientation: [f64; 4], radius: f32) -> bool {
        let d = std::array::from_fn::<_, 3, _>(|i| {
            load(position[i]) - load(f64::from(self.position[index][i]))
        });
        let distance = ((d[2] * d[2]) + (d[1] * d[1])) + (d[0] * d[0]);
        let limit = f64::from(if index == 0 { 0.01_f32 } else { 0.1_f32 });
        if distance > load(limit * limit) {
            return true;
        }
        let q = orientation.map(load);
        let r = self.orientation[index].map(|v| load(f64::from(v)));
        let cosine = (((r[3] * q[3]) + (r[2] * q[2])) + (r[1] * q[1])) + (r[0] * q[0]);
        let angle = load(1.) - (cosine * cosine);
        let displacement = ((angle + angle) * load(f64::from(radius))) * load(f64::from(radius));
        let limit = f64::from(if index == 0 { 0.005_f32 } else { 0.2_f32 });
        displacement > load(limit * limit)
    }
    pub fn classify(
        &mut self,
        now: f64,
        position: V,
        last: [f64; 4],
        next: [f64; 4],
        radius: f32,
    ) -> u8 {
        // The two references intentionally sample different quaternion anchors.
        // 0x1000d680 tests the preceding position anchor before its PSI commit.
        if !self.moved(0, position, next, radius) {
            self.state = if (load(now) - load(self.time[0])) > load(f64::from(0.3_f32)) {
                3
            } else {
                2
            };
        } else {
            self.position[0] = position.map(|v| v as f32);
            self.orientation[0] = next.map(|v| v as f32);
            self.time[0] = now;
            if !self.moved(1, position, last, radius) {
                self.state = if (load(now) - load(self.time[1])) > load(4.) {
                    3
                } else {
                    1
                };
            } else {
                self.position[1] = position.map(|v| v as f32);
                self.orientation[1] = last.map(|v| v as f32);
                self.time[1] = now;
                self.state = 1;
            }
        }
        self.state
    }
}

impl PhysicsWorld {
    pub(super) fn connected_units(&self) -> &[Vec<u32>] {
        self.unit_components
            .get_or_init(|| self.build_connected_units())
    }

    fn build_connected_units(&self) -> Vec<Vec<u32>> {
        let movable: Vec<_> = self
            .bodies
            .values()
            .filter(|b| !b.fixed)
            .map(|b| b.id)
            .collect();
        let mut parent: Vec<_> = (0..movable.len()).collect();
        fn root(parent: &[usize], mut index: usize) -> usize {
            while parent[index] != index {
                index = parent[index];
            }
            index
        }
        let mut connect = |a, b| {
            let (Ok(a), Ok(b)) = (movable.binary_search(&a), movable.binary_search(&b)) else {
                return;
            };
            let a = root(&parent, a);
            let b = root(&parent, b);
            parent[a.max(b)] = a.min(b);
        };
        for c in self.contacts.values().filter(|c| c.friction.is_some()) {
            connect(c.key.a, c.key.b);
        }
        // After a friction system is transferred, its pending split can be
        // deferred. Its controller still binds both cores until the system
        // actually splits. Separating them here would give the wrong unit
        // the old speed flags and could clear its stored friction energy.
        for &(a, b) in &self.deferred_friction_disconnects {
            connect(a, b);
        }
        for j in self
            .joints
            .values()
            .map(|j| &j.anchors)
            .chain(self.springs.values().map(|s| &s.anchors))
        {
            connect(j.a, j.b);
        }
        // perform_test_and_split (0x1001244c) groups connected cores.
        // Indexing by sorted body ID preserves the Rust implementation's
        // root selection and enumeration order.
        let mut groups = vec![Vec::new(); movable.len()];
        for (index, id) in movable.into_iter().enumerate() {
            groups[root(&parent, index)].push(id);
        }
        groups.into_iter().filter(|ids| !ids.is_empty()).collect()
    }

    pub(super) fn revive_impact_neighbors(&mut self, targets: [Option<u32>; 2], duration: f64) {
        if targets == [None; 2] {
            return;
        }
        let time = self.clock.time_seconds;
        let revived: Vec<_> = self
            .connected_units()
            .iter()
            .filter(|ids| ids.iter().any(|id| targets.contains(&Some(*id))))
            .cloned()
            .collect();
        for mut ids in revived {
            // The impact wakes the old unit before merging it with its
            // partner. The revived unit enters the head of the moving list.
            self.next_body_serial += 1;
            ids.sort_by_key(|id| std::cmp::Reverse(self.bodies[id].movement.unit_rank));
            for id in ids {
                self.broadphase.queue_revival(id);
                let body = self.bodies.get_mut(&id).unwrap();
                body.movement.serial = self.next_body_serial;
                if body.sleeping {
                    body.revive_at_impact(time, duration);
                    self.pending_revivals.retain(|&pending| pending != id);
                }
            }
        }
    }

    pub(super) fn merge_contact_units(&mut self, links: BTreeSet<(u32, u32)>) {
        self.merge_ordered_units(links.into_iter());
    }

    pub(super) fn merge_ordered_units(&mut self, links: impl ExactSizeIterator<Item = (u32, u32)>) {
        if links.len() == 0 {
            return;
        }
        let mut groups = self.connected_units().to_vec();
        // Core membership can outlive the last contact until the next PSI.
        // A merge appends the entire old unit, including any detached cores.
        let mut serials = BTreeMap::new();
        let mut detached = BTreeSet::new();
        for idx in 0..groups.len() {
            let serial = self.first_core(&groups[idx]).serial;
            let prior = *serials.entry(serial).or_insert(idx);
            if prior != idx {
                let part = std::mem::take(&mut groups[idx]);
                groups[prior].extend(part);
                detached.insert(prior);
            }
        }
        let mut owners = groups
            .iter()
            .enumerate()
            .flat_map(|(index, ids)| ids.iter().map(move |&id| (id, index)))
            .collect::<BTreeMap<_, _>>();
        for (a, b) in links {
            let (left, right) = (owners[&a], owners[&b]);
            if left == right {
                continue;
            }
            // The links put the retained unit second. Append the other
            // unit's cores in their original order.
            let serial = groups[right]
                .iter()
                .map(|id| self.bodies[id].movement.serial)
                .min()
                .unwrap();
            let retained = &self.bodies[&b].movement;
            let (fast, just_slowed) = (retained.fast, retained.just_slowed);
            // Only the surviving unit's split request survives the merge.
            // 0x10011720 moves the cores, 0x10012445 checks the survivor's flags.
            let disconnected = detached.contains(&left) || detached.contains(&right);
            let defer_split = disconnected
                && (!detached.contains(&right)
                    || groups[right]
                        .iter()
                        .all(|id| self.bodies[id].movement.defer_split));
            if disconnected {
                detached.insert(right);
            }
            let mut appended = std::mem::take(&mut groups[left]);
            let retained = &mut groups[right];
            self.order_cores_for_merge(retained);
            self.order_cores_for_merge(&mut appended);
            retained.append(&mut appended);
            for (rank, &id) in retained.iter().enumerate() {
                owners.insert(id, right);
                let body = self.bodies.get_mut(&id).unwrap();
                body.rebuilt_force_count = body.forces.len();
                let movement = &mut body.movement;
                movement.serial = serial;
                movement.unit_rank = rank;
                movement.fast = fast;
                movement.just_slowed = just_slowed;
                movement.defer_split = defer_split;
            }
        }
    }

    fn order_cores_for_merge(&self, ids: &mut [u32]) {
        if ids.len() < 2 {
            return;
        }
        // A jointed unit has an order even before its first contact. IVP
        // retains that order when appending cores. On a later split, the
        // component containing the first core keeps the old list position.
        if ids.iter().all(|id| self.bodies[id].movement.unit_rank == 0)
            && let Some(order) = self.constraint_core_order(ids[0])
            && order.len() == ids.len()
        {
            ids.copy_from_slice(&order);
            return;
        }
        ids.sort_by_key(|id| self.bodies[id].movement.unit_rank);
    }

    fn first_core(&self, ids: &[u32]) -> &Movement {
        ids.iter()
            .map(|id| &self.bodies[id].movement)
            .min_by_key(|m| (m.serial, m.unit_rank))
            .unwrap()
    }

    pub(super) fn moving_units_into(&self, out: &mut Vec<Vec<u32>>, order: &mut Vec<(u64, usize)>) {
        // IVP_Simulation_Unit::simulate_single_sim_unit_psi checks movement
        // at 0x10012406 before doing the union-find split at 0x1001244c.
        // Disconnected cores still share the old unit for that check.
        let mut awake = self.awake_bodies();
        let Some(first) = awake.next() else {
            out.clear();
            return;
        };
        if awake.next().is_none() {
            let unit = self
                .connected_units()
                .iter()
                .find(|ids| ids.binary_search(&first.id).is_ok())
                .expect("movable core belongs to a simulation unit");
            if out.is_empty() {
                out.push(unit.clone());
            } else {
                out[0].clear();
                out[0].extend_from_slice(unit);
                out.truncate(1);
            }
            return;
        }
        order.clear();
        let connected = self.connected_units();
        for (comp_idx, ids) in connected.iter().enumerate() {
            if ids.iter().any(|id| !self.bodies[id].sleeping) {
                order.push((self.first_core(ids).serial, comp_idx));
            }
        }
        // New units are prepended to the simulation manager's moving list
        // (descending serial; ascending component index within a shared serial).
        order.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut group_count = 0usize;
        let mut idx = 0usize;
        while idx < order.len() {
            let serial = order[idx].0;
            if group_count == out.len() {
                out.push(Vec::new());
            }
            let slot = &mut out[group_count];
            slot.clear();
            while idx < order.len() && order[idx].0 == serial {
                slot.extend_from_slice(&connected[order[idx].1]);
                idx += 1;
            }
            group_count += 1;
        }
        out.truncate(group_count);
        // 0x100124c0 keeps three look-ahead links while processing the
        // prefix, then dispatches those saved units from tail to head.
        let tail = out.len().saturating_sub(3);
        out[tail..].reverse();
    }

    #[cfg(test)]
    pub(super) fn split_units(&mut self, scope: Option<&BTreeSet<u32>>) {
        let mut entries = Vec::new();
        self.split_units_with_scratch(scope, &mut entries);
    }

    pub(super) fn split_units_with_scratch(
        &mut self,
        scope: Option<&BTreeSet<u32>>,
        entries: &mut Vec<(u64, usize, usize)>,
    ) {
        // Splitting requires two active connected components sharing one
        // simulation serial. A single awake core can activate only one.
        if self.awake_bodies().nth(1).is_none() {
            return;
        }
        entries.clear();
        let connected = self.connected_units();
        for (comp_idx, ids) in connected.iter().enumerate() {
            if !ids.iter().any(|id| !self.bodies[id].sleeping) {
                continue;
            }
            if scope.is_some_and(|scope| !ids.iter().any(|id| scope.contains(id))) {
                continue;
            }
            let first = self.first_core(ids);
            entries.push((first.serial, first.unit_rank, comp_idx));
        }
        if entries.len() <= 1 {
            return;
        }
        entries.sort_unstable();
        if !entries.windows(2).any(|w| w[0].0 == w[1].0) {
            return;
        }
        let groups = self.connected_units().to_vec();
        let mut start = 0;
        while start < entries.len() {
            let serial = entries[start].0;
            let mut end = start + 1;
            while end < entries.len() && entries[end].0 == serial {
                end += 1;
            }
            if end - start > 1 {
                let components = &mut entries[start..end];
                if components.iter().all(|&(_, _, idx)| {
                    groups[idx]
                        .iter()
                        .all(|id| self.bodies[id].movement.defer_split)
                }) {
                    start = end;
                    continue;
                }
                for &(_, _, comp_idx) in components.iter() {
                    for id in &groups[comp_idx] {
                        let body = self.bodies.get_mut(id).unwrap();
                        body.movement.defer_split = false;
                        body.rebuilt_force_count = body.forces.len();
                    }
                }
                // IVP_Simulation_Unit::perform_test_and_split first extracts
                // the second component (0x100115c9). If more than one remains,
                // split_sim_unit continues from the first remaining core
                // (0x10011510, 0x10011592), leaving the last in the old slot.
                components.swap(0, 1);
                let extracted = components.len() - 1;
                for &(_, _, comp_idx) in &components[..extracted] {
                    self.next_body_serial += 1;
                    for id in &groups[comp_idx] {
                        let movement = &mut self.bodies.get_mut(id).unwrap().movement;
                        movement.serial = self.next_body_serial;
                        movement.fast = false;
                        movement.just_slowed = false;
                    }
                }
            }
            start = end;
        }
    }
    pub(super) fn classify_units(&mut self, units: &[Vec<u32>], fast: &FastSet<u32>) {
        let now = self.clock.time_seconds;
        let trace = super::trace::settings().sleep;
        for ids in units {
            if ids.iter().any(|id| fast.contains(id)) {
                for id in ids {
                    self.bodies.get_mut(id).unwrap().movement.fast = true;
                }
                continue;
            }
            let just_slowed = ids.iter().any(|id| self.bodies[id].movement.fast);
            for id in ids {
                let movement = &mut self.bodies.get_mut(id).unwrap().movement;
                if just_slowed {
                    movement.time = [now; 2];
                }
                movement.fast = false;
                movement.just_slowed = just_slowed;
            }
            self.checks -= 1;
            if self.checks != 0 {
                continue;
            }
            self.random_seed = self.random_seed.wrapping_mul(75);
            self.checks = 15 + ((self.random_seed & 0xffff) * 5 / 65536) as u16;
            let mut sleep = true;
            for id in ids {
                let body = self.bodies.get_mut(id).unwrap();
                let state = body.classify_movement(now);
                sleep &= state == 3;
                if trace {
                    eprintln!(
                        "MOVEMENT time={now} id={id} state={state} refs={:?} counter={}",
                        body.movement.time, self.checks
                    );
                }
            }
            if sleep {
                for id in ids {
                    self.bodies
                        .get_mut(id)
                        .unwrap()
                        .freeze_motion(now, self.psi);
                }
            }
        }
        if trace {
            eprintln!(
                "UNIT_CLOCK time={now} counter={} units={units:?}",
                self.checks
            );
        }
    }
}
