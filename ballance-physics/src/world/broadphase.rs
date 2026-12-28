//! Persistent object spheres used by the long-range collision delegator.
use super::{Body, BodyMap, CowFastMap, FastMap, math::*, mindist::HullClock};
use crate::numerics::{add as wide_add, load, mul, store_double, store_single, sub as wide_sub};
use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone)]
struct Proxy {
    clock: HullClock,
    overlap_dispatch: Option<f32>,
    stamp: Option<ProxyStamp>,
    sleeping: bool,
    center: V,
    radius: f32,
    key: f32,
}

impl Proxy {
    fn restore_from(&mut self, src: &Self) {
        self.overlap_dispatch = src.overlap_dispatch;
        // Sibling checkpoints can advance the same clock equally often at
        // different speeds. Its ID and revision do not identify its state.
        self.clock.copy_from(&src.clock);
        if self.stamp != src.stamp {
            self.stamp.clone_from(&src.stamp);
        }
        self.sleeping = src.sleeping;
        self.center = src.center;
        self.radius = src.radius;
        self.key = src.key;
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ProxyStamp {
    time: u64,
    position: [u64; 3],
    velocity: [u32; 3],
    orientation: [u64; 4],
    inactive_position: Option<[u64; 3]>,
    horizon: u64,
}
#[derive(Default)]
pub(super) struct Broadphase {
    proxies: CowFastMap<u32, Proxy>,
    fixed_watch_order: Arc<FastMap<u32, u32>>,
    next_clock_id: u32,
    pairs: Arc<BTreeMap<(u32, u32), Pair>>,
    revived_pairs_count: usize,
    neighbors: Arc<FastMap<u32, Vec<u32>>>,
    spheres: Arc<Vec<u32>>,
    active_pairs: Arc<Vec<(u32, u32)>>,
    active_pairs_gen: u64,
    pairs_changed: bool,
    hull_events: AtomicBool,
    hull_event_ids: Mutex<Vec<u32>>,
    pub(super) terminal_slots: Vec<(u32, f32)>,
    pending_enable: Vec<u32>,
    revivals: Vec<u32>,
    removed_overlaps: Vec<(u32, u32)>,
    clock_updates: Vec<u32>,
    overlaps_scratch: Vec<u32>,
}
#[derive(Clone)]
struct Pair {
    owner: u32,
    revived_at: Option<f64>,
}
fn pair(a: u32, b: u32) -> (u32, u32) {
    (a.min(b), a.max(b))
}
fn stamp(body: &Body, horizon: f64) -> ProxyStamp {
    let anchor = body.linear_anchor();
    ProxyStamp {
        time: anchor.time.to_bits(),
        position: anchor.position.map(f64::to_bits),
        velocity: body.velocity.map(f32::to_bits),
        orientation: body.motion.next_orientation().map(f64::to_bits),
        inactive_position: (body.fixed || body.sleeping).then(|| body.position.map(f64::to_bits)),
        horizon: horizon.to_bits(),
    }
}
// Range_Manager::get_coll_range_in_world. The tree stores this sphere until
// its owner's hull listener expires; current geometric overlap is insufficient.
fn range(body: &Body, psi: f64, speed: f64) -> f64 {
    let speed = load(speed);
    let radius = load(body.radius());
    let mut distance = speed;
    let cap = mul(radius, load(f64::from(5_f32)));
    if cap < distance {
        distance = load(store_double(cap));
    }
    if distance < load(f64::from(0.5_f32)) {
        distance = load(f64::from(0.5_f32));
    }
    if distance > load(f64::from(15_f32)) {
        distance = load(f64::from(15_f32));
    }
    distance = wide_sub(distance, mul(speed, load(psi)));
    let minimum = wide_add(mul(speed, load(f64::from(0.1_f32))), radius);
    if distance < minimum {
        distance = minimum;
    }
    store_double(distance)
}
// A retail overlap node spans two cells per axis. Sibling nodes can
// overlap. Initial listener ties depend on the first enclosing child,
// and on how the root grew during insertion. Actual intersections and
// overlap lifetimes remain the responsibility of recheck().
#[derive(Default)]
struct WatchNode {
    level: i32,
    cell: [i64; 3],
    children: Vec<usize>,
    members: Vec<u32>,
}

impl WatchNode {
    fn bounds(center: V, radius: f32) -> (i32, [i64; 3]) {
        let r = f64::from(radius);
        let mut level = r.log2().ceil() as i32;
        loop {
            let scale = 2_f64.powi(level);
            let cell = center.map(|x| ((x - r) / scale).floor() as i64);
            if (0..3).all(|i| center[i] + r <= (cell[i] as f64 + 2.) * scale) {
                return (level, cell);
            }
            level += 1;
        }
    }

    fn contains(&self, level: i32, cell: [i64; 3]) -> bool {
        if level > self.level {
            return false;
        }
        let shift = (self.level - level).min(64);
        (0..3).all(|i| {
            let low = i128::from(cell[i]);
            let base = i128::from(self.cell[i]);
            (low >> shift) >= base && ((low + 1) >> shift) <= base + 1
        })
    }

    // An even coordinate admits two parents. Extend toward the incoming
    // node, keeping the existing root as the first child of its parent.
    fn grow(&self, level: i32, cell: [i64; 3]) -> Self {
        let next = self.level + 1;
        let parent = std::array::from_fn(|i| {
            let x = i128::from(self.cell[i]);
            let target = i128::from(cell[i]);
            let desired = if level > next {
                target << (level - next).min(64)
            } else {
                target >> (next - level).min(64)
            };
            desired.clamp((x - 1) >> 1, x >> 1) as i64
        });
        Self {
            level: next,
            cell: parent,
            ..Self::default()
        }
    }

    fn insert(nodes: &mut Vec<Self>, root: &mut usize, level: i32, cell: [i64; 3]) -> usize {
        if nodes.is_empty() {
            nodes.push(Self {
                level,
                cell,
                ..Self::default()
            });
            return 0;
        }
        while !nodes[*root].contains(level, cell) {
            let mut parent = nodes[*root].grow(level, cell);
            parent.children.push(*root);
            *root = nodes.len();
            nodes.push(parent);
        }
        let mut idx = *root;
        while nodes[idx].level > level {
            if let Some(&child) = nodes[idx]
                .children
                .iter()
                .find(|&&c| nodes[c].contains(level, cell))
            {
                idx = child;
                continue;
            }
            // Round down within this branch. An upper-bound cell must
            // move back one step so both of its cells fit in the parent.
            let next = nodes[idx].level - 1;
            let child = std::array::from_fn(|i| {
                let base = 2 * i128::from(nodes[idx].cell[i]);
                let low = i128::from(cell[i]) >> (next - level).min(64);
                low.clamp(base, base + 2) as i64
            });
            let slot = nodes.len();
            nodes[idx].children.push(slot);
            nodes.push(Self {
                level: next,
                cell: child,
                ..Self::default()
            });
            idx = slot;
        }
        idx
    }

    fn visit(nodes: &[Self], idx: usize, order: &mut FastMap<u32, u32>) {
        // Equal keys are prepended. In the resulting list, later child
        // nodes precede earlier siblings and the containing node comes last.
        for &child in nodes[idx].children.iter().rev() {
            Self::visit(nodes, child, order);
        }
        for &id in &nodes[idx].members {
            order.insert(id, order.len() as u32);
        }
    }

    fn order(mut input: Vec<(u64, u32, i32, [i64; 3])>) -> FastMap<u32, u32> {
        let mut order = FastMap::default();
        input.sort_unstable();
        let mut nodes = Vec::new();
        let mut root = 0;
        for (_, id, level, cell) in input {
            let index = Self::insert(&mut nodes, &mut root, level, cell);
            nodes[index].members.push(id);
        }
        if !nodes.is_empty() {
            Self::visit(&nodes, root, &mut order);
        }
        order
    }
}

impl Broadphase {
    pub(super) fn fixed_watch_order(&self, id: u32) -> u32 {
        self.fixed_watch_order.get(&id).copied().unwrap_or(id)
    }

    fn rebuild_watch_order(&mut self, bodies: &BodyMap) {
        // Moving proxies can create the branch later used by a fixed mesh.
        let input = self
            .proxies
            .iter()
            .filter_map(|(&id, proxy)| {
                let body = &bodies[&id];
                if !proxy.radius.is_finite()
                    || proxy.radius <= 0.
                    || !proxy.center.iter().all(|v| v.is_finite())
                {
                    return None;
                }
                let (level, cell) = WatchNode::bounds(proxy.center, proxy.radius);
                Some((body.creation_epoch, id, level, cell))
            })
            .collect();
        self.fixed_watch_order = Arc::new(WatchNode::order(input));
    }

    pub(super) fn restore_from(&mut self, source: &Self) {
        self.proxies
            .restore_from_with(&source.proxies, Proxy::restore_from);
        self.next_clock_id = source.next_clock_id;
        if !self.terminal_slots.is_empty() || !source.terminal_slots.is_empty() {
            self.terminal_slots.clone_from(&source.terminal_slots);
        }
        if !Arc::ptr_eq(&self.fixed_watch_order, &source.fixed_watch_order) {
            self.fixed_watch_order = Arc::clone(&source.fixed_watch_order);
        }
        if !Arc::ptr_eq(&self.pairs, &source.pairs) {
            if source.pairs.len() <= 64
                && let Some(dst) = Arc::get_mut(&mut self.pairs)
            {
                dst.clone_from(&source.pairs);
            } else {
                self.pairs = Arc::clone(&source.pairs);
            }
        }
        self.revived_pairs_count = source.revived_pairs_count;
        if !Arc::ptr_eq(&self.neighbors, &source.neighbors) {
            if source.neighbors.len() <= 64
                && let Some(dst) = Arc::get_mut(&mut self.neighbors)
            {
                dst.clone_from(&source.neighbors);
            } else {
                self.neighbors = Arc::clone(&source.neighbors);
            }
        }
        if !Arc::ptr_eq(&self.spheres, &source.spheres) {
            if let Some(dst) = Arc::get_mut(&mut self.spheres) {
                dst.clone_from(&source.spheres);
            } else {
                self.spheres = Arc::clone(&source.spheres);
            }
        }
        if !Arc::ptr_eq(&self.active_pairs, &source.active_pairs) {
            if let Some(dst) = Arc::get_mut(&mut self.active_pairs) {
                dst.clone_from(&source.active_pairs);
            } else {
                self.active_pairs = Arc::clone(&source.active_pairs);
            }
        }
        self.active_pairs_gen = source.active_pairs_gen;
        self.pairs_changed = source.pairs_changed;
        let src_has_events = source.hull_events.load(Ordering::Relaxed);
        *self.hull_events.get_mut() = src_has_events;
        let dst_ids = self.hull_event_ids.get_mut().unwrap();
        if src_has_events {
            let src_ids = source.hull_event_ids.lock().unwrap();
            dst_ids.clone_from(&src_ids);
        } else if !dst_ids.is_empty() {
            dst_ids.clear();
        }
        if !self.pending_enable.is_empty() || !source.pending_enable.is_empty() {
            self.pending_enable.clone_from(&source.pending_enable);
        }
        if !self.revivals.is_empty() || !source.revivals.is_empty() {
            self.revivals.clone_from(&source.revivals);
        }
        if !self.removed_overlaps.is_empty() || !source.removed_overlaps.is_empty() {
            self.removed_overlaps.clone_from(&source.removed_overlaps);
        }
        self.clock_updates.clear();
    }

    pub fn pairs(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.pairs.keys().copied()
    }
    pub fn active_pairs(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.active_pairs.iter().copied()
    }
    pub fn active_pairs_gen(&self) -> u64 {
        self.active_pairs_gen
    }
    #[inline]
    pub fn has_clock_updates(&self) -> bool {
        !self.clock_updates.is_empty()
    }
    pub fn drain_clock_updates(&mut self) -> std::vec::Drain<'_, u32> {
        self.clock_updates.drain(..)
    }
    #[inline]
    pub fn neighbors(&self, id: u32) -> impl Iterator<Item = u32> + '_ {
        self.neighbors
            .get(&id)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .copied()
    }
    #[inline]
    pub fn spheres(&self) -> impl Iterator<Item = u32> + '_ {
        self.spheres.iter().copied()
    }
    pub fn contains(&self, a: u32, b: u32) -> bool {
        self.pairs.contains_key(&pair(a, b))
    }
    // A resting contact can wake its neighbor before the neighbor's
    // queued revival. Preserve the resulting order when two such units
    // register a new convex pair. The owner supplies the application
    // point for the separating impulses of an invalid distance query.
    pub(super) fn order_waking_hulls(&mut self, bodies: &BodyMap, waking: &[u32]) {
        for (index, &id) in waking.iter().enumerate() {
            if !matches!(bodies[&id].shape, super::Shape::Convex(_)) {
                continue;
            }
            for &other in &waking[..index] {
                if bodies[&id].movement.serial >= bodies[&other].movement.serial
                    || !matches!(bodies[&other].shape, super::Shape::Convex(_))
                    || self.pair_owner(id, other) != Some(other)
                {
                    continue;
                }
                Arc::make_mut(&mut self.pairs).get_mut(&pair(id, other)).unwrap().owner = id;
            }
        }
    }

    pub fn pair_owner(&self, a: u32, b: u32) -> Option<u32> {
        self.pairs.get(&pair(a, b)).map(|pair| pair.owner)
    }
    #[inline]
    pub fn pair_revived_at(&self, a: u32, b: u32) -> Option<f64> {
        if self.revived_pairs_count == 0 {
            return None;
        }
        self.pairs.get(&pair(a, b))?.revived_at
    }
    #[inline]
    pub fn clock_ref(&self, id: u32) -> Option<&HullClock> {
        Some(&self.proxies.get(&id)?.clock)
    }
    pub fn overlap_dispatch(&self, id: u32) -> Option<f32> {
        self.proxies.get(&id)?.overlap_dispatch
    }
    pub fn finish_overlap_dispatch(&mut self, id: u32, pending: bool) {
        if let Some(p) = self.proxies.get_mut(&id)
            && let Some(due) = p.overlap_dispatch.take()
            && pending
        {
            // The eager overlap scan computed a provisional expiry, but the
            // hull manager spent its callback budget before reaching this
            // watcher. Retry at the original key so the eventual renewal
            // uses the position and speed at delivery, including after a
            // hull clock reset.
            p.key = due;
        }
    }
    #[inline]
    pub fn clock_refs(&self, a: u32, b: u32) -> Option<[&HullClock; 2]> {
        Some([&self.proxies.get(&a)?.clock, &self.proxies.get(&b)?.clock])
    }
    pub fn note_hull_event(&self, id: u32) {
        if self.proxies.contains_key(&id) {
            let mut ids = self.hull_event_ids.lock().unwrap();
            if !ids.contains(&id) {
                ids.push(id);
            }
            self.hull_events.store(true, Ordering::Relaxed);
        }
    }
    pub fn rebase_clock(&mut self, old_time: f64) {
        for proxy in self.proxies.values_mut() {
            proxy.clock.rebase_clock(old_time);
            proxy.stamp = None;
        }
        if self.pairs.values().any(|p| p.revived_at.is_some()) {
            for pair in Arc::make_mut(&mut self.pairs).values_mut() {
                pair.revived_at = pair.revived_at.map(|t| (t - old_time).min(0.));
            }
        }
    }

    pub fn remove(&mut self, id: u32) {
        if !self.pending_enable.is_empty() {
            self.pending_enable.retain(|&pending| pending != id);
        }
        if let Ok(idx) = self.spheres.binary_search(&id) {
            Arc::make_mut(&mut self.spheres).remove(idx);
        }
        self.proxies.remove(&id);
        if *self.hull_events.get_mut() {
            self.hull_event_ids.get_mut().unwrap().retain(|&x| x != id);
        }
        if self.neighbors.contains_key(&id)
            && let Some(neighbors) = Arc::make_mut(&mut self.neighbors).remove(&id)
        {
            for other in neighbors {
                self.drop_neighbor(id, other);
            }
        }
        self.revivals.retain(|&pending| pending != id);
    }
    fn drop_neighbor(&mut self, id: u32, other: u32) {
        let key = pair(id, other);
        if let Some(removed) = Arc::make_mut(&mut self.pairs).remove(&key)
            && removed.revived_at.is_some()
        {
            self.revived_pairs_count -= 1;
        }
        self.pairs_changed = true;
        self.removed_overlaps.push(key);
        let neighbors = Arc::make_mut(&mut self.neighbors);
        let peers = neighbors.get_mut(&other).unwrap();
        if let Ok(idx) = peers.binary_search(&id) {
            peers.remove(idx);
        }
        if peers.is_empty() {
            neighbors.remove(&other);
        }
    }
    #[inline]
    pub fn has_removed_overlaps(&self) -> bool {
        !self.removed_overlaps.is_empty()
    }
    pub fn take_removed_overlaps(&mut self) -> Vec<(u32, u32)> {
        std::mem::take(&mut self.removed_overlaps)
    }
    pub fn queue_revival(&mut self, id: u32) {
        if !self.revivals.contains(&id) {
            self.revivals.push(id);
        }
    }
    pub fn queue_enable(&mut self, id: u32) {
        if !self.pending_enable.contains(&id) {
            self.pending_enable.push(id);
        }
    }
    fn recheck(
        &mut self,
        id: u32,
        bodies: &BodyMap,
        psi: f64,
        speed: f64,
        revived_at: Option<f64>,
    ) {
        let body = &bodies[&id];
        let proxy = self.proxies.get_mut(&id).unwrap();
        let distance = range(body, psi, speed);
        // recheck_ov_element reads core+0x188, the PSI matrix translation,
        // also refreshed by a mid-PSI impact. The interpolation anchor at
        // core+0xb8 can still belong to the preceding PSI.
        proxy.center = body.motion.core_position.map(|v| f64::from(v as f32));
        proxy.radius = store_single(wide_add(load(distance), load(body.radius())));
        proxy.key = store_single(wide_add(
            load(f64::from(proxy.clock.progress())),
            load(distance),
        ));
        let center = proxy.center;
        let radius = proxy.radius;
        let moving = !body.fixed && !proxy.sleeping;
        let mut overlaps = std::mem::take(&mut self.overlaps_scratch);
        overlaps.clear();
        const PAD: f64 = 16. * f64::EPSILON;
        for (&other, p) in self.proxies.iter() {
            if other == id || !(moving || (!bodies[&other].fixed && !p.sleeping)) {
                continue;
            }
            let delta = sub(center, p.center);
            // The retail overlap tree prunes disjoint boxes before checking
            // sphere distance (insert_ov_element, called at 0x10017283).
            // Round the quick bound outwards and keep PC64 for survivors.
            let r_sum = f64::from(radius) + f64::from(p.radius);
            let bound = r_sum.abs().next_up();
            let dx = delta[0].abs();
            let dy = delta[1].abs();
            let dz = delta[2].abs();
            if dx > bound || dy > bound || dz > bound {
                continue;
            }
            let sq = (dx * dx + dy * dy) + dz * dz;
            let r_sq = r_sum * r_sum;
            let hits = if sq > r_sq * (1. + PAD) {
                false
            } else if sq < r_sq * (1. - PAD) {
                true
            } else {
                let d = delta.map(load);
                let square =
                    wide_add(wide_add(mul(d[0], d[0]), mul(d[1], d[1])), mul(d[2], d[2]));
                let r = wide_add(load(f64::from(radius)), load(f64::from(p.radius)));
                square <= mul(r, r)
            };
            if hits {
                overlaps.push(other);
            }
        }
        overlaps.sort_unstable();
        // Fast path: if the neighbor set for `id` is unchanged, avoid cloning `Arc<neighbors>`.
        let unchanged = match self.neighbors.get(&id) {
            Some(prev) => prev.as_slice() == overlaps.as_slice(),
            None => overlaps.is_empty(),
        };
        if !unchanged {
            let previous = Arc::make_mut(&mut self.neighbors)
                .remove(&id)
                .unwrap_or_default();
            // Remove neighbors in `previous` but not in `overlaps` (both sorted).
            let mut j = 0usize;
            for &other in &previous {
                while j < overlaps.len() && overlaps[j] < other {
                    j += 1;
                }
                if j >= overlaps.len() || overlaps[j] != other {
                    self.drop_neighbor(id, other);
                }
            }
            let pairs = Arc::make_mut(&mut self.pairs);
            let neighbors = Arc::make_mut(&mut self.neighbors);
            // Insert neighbors in `overlaps` but not in `previous` (both sorted).
            let mut i = 0usize;
            for &other in &overlaps {
                while i < previous.len() && previous[i] < other {
                    i += 1;
                }
                if i >= previous.len() || previous[i] != other {
                    // The delegator initializes the new mindist with the owner of
                    // this overlap query as synapse zero. Both objects keep that order.
                    self.pairs_changed = true;
                    let revived = revived_at.filter(|_| {
                        let peer = &bodies[&other];
                        peer.fixed
                            || (matches!(body.shape, super::Shape::Convex(_))
                                && matches!(peer.shape, super::Shape::Convex(_)))
                            || (peer.sleeping
                                && matches!(body.shape, super::Shape::Compound(_))
                                && matches!(peer.shape, super::Shape::Sphere(_)))
                    });
                    if revived.is_some() {
                        self.revived_pairs_count += 1;
                    }
                    if let Some(old) = pairs.insert(
                        pair(id, other),
                        Pair {
                            owner: id,
                            revived_at: revived,
                        },
                    ) && old.revived_at.is_some()
                    {
                        self.revived_pairs_count -= 1;
                    }
                    let peers = neighbors.entry(other).or_default();
                    if let Err(pos) = peers.binary_search(&id) {
                        peers.insert(pos, id);
                    }
                }
            }
            if !overlaps.is_empty() {
                neighbors.insert(id, overlaps.clone());
            }
        }
        overlaps.clear();
        self.overlaps_scratch = overlaps;
    }
    #[cfg(test)]
    pub fn prepare(&mut self, bodies: &BodyMap, ids: &[u32], now: f64, psi: f64, horizon: f64) {
        self.prepare_with_listeners(bodies, ids, now, psi, horizon, |_, _, _| false);
    }

    pub fn prepare_with_listeners(
        &mut self,
        bodies: &BodyMap,
        movable_ids: &[u32],
        now: f64,
        psi: f64,
        horizon: f64,
        blocked: impl Fn(&Self, &Body, f32) -> bool,
    ) {
        let revivals = std::mem::take(&mut self.revivals);
        if !self.pending_enable.is_empty() {
            let mut pending = std::mem::take(&mut self.pending_enable);
            pending.sort_unstable();
            pending.dedup();
            let mut fixed_added = false;
            for id in pending {
                let b = &bodies[&id];
                fixed_added |= b.fixed;
                // The enable callback creates and scans a proxy (0x10017735,
                // 0x1001774f). Keep initial scans before the queued-revival pass.
                let sleeping = b.sleeping || revivals.contains(&id);
                if matches!(b.shape, super::Shape::Sphere(_))
                    && let Err(pos) = self.spheres.binary_search(&id)
                {
                    Arc::make_mut(&mut self.spheres).insert(pos, id);
                }
                self.next_clock_id = self.next_clock_id.wrapping_add(1).max(1);
                self.proxies.insert(
                    id,
                    Proxy {
                        clock: HullClock::with_id(self.next_clock_id),
                        overlap_dispatch: None,
                        stamp: None,
                        sleeping,
                        center: b.position,
                        radius: 0.,
                        key: 0.,
                    },
                );
                // The watcher scans before the new core publishes its first PSI
                // speeds (0x10038000).
                self.clock_updates.push(id);
                let activation = (!b.fixed && !sleeping).then_some(now);
                self.recheck(id, bodies, psi, 0., activation);
            }
            if fixed_added {
                self.rebuild_watch_order(bodies);
            }
        }
        let visit_body = |this: &mut Self, id: u32, b: &Body| {
            if !b.collision_enabled {
                return;
            }
            let p = this.proxies.get_mut(&id).unwrap();
            if b.sleeping {
                p.overlap_dispatch = None;
            }
            if b.sleeping && p.sleeping && p.stamp.is_some() && p.key >= p.clock.next() {
                // A dormant manager has zero gradient. Keep its time anchor
                // current for revival without rebuilding a stationary pose stamp.
                let prev_next = p.clock.next().to_bits();
                p.clock.advance(now, horizon, 0., 0.);
                if p.clock.next().to_bits() != prev_next {
                    this.clock_updates.push(id);
                }
                return;
            }
            let current = stamp(b, now + horizon);
            let mobility_changed = p.sleeping != b.sleeping;
            if p.stamp.as_ref() == Some(&current) && !mobility_changed {
                return;
            }
            p.stamp = Some(current);
            p.sleeping = b.sleeping;
            this.pairs_changed |= mobility_changed;
            let (speed, center_speed) = if b.sleeping {
                (0., 0.)
            } else {
                let (center, _, surface, _) = b.collision_speeds();
                let sum = if center == 0.0 || surface == 0.0 {
                    f64::from(center) + f64::from(surface)
                } else {
                    let lo = center.abs().min(surface.abs());
                    let hi = center.abs().max(surface.abs());
                    if hi.is_finite() && hi <= lo * (1u32 << 29) as f32 {
                        f64::from(center) + f64::from(surface)
                    } else {
                        store_double(wide_add(load(f64::from(center)), load(f64::from(surface))))
                    }
                };
                (sum, center)
            };
            let prev_next = p.clock.next().to_bits();
            p.clock.advance(now, horizon, speed, center_speed);
            if p.clock.next().to_bits() != prev_next || mobility_changed {
                this.clock_updates.push(id);
            }
            // Freezing refreshes the overlap element too. It can remove a
            // dormant pair, so the next revival can create a new mindist.
            let overlap_due = p.key < p.clock.next();
            if overlap_due && !b.sleeping {
                // Retain the listener key, including when the scan has to wait.
                if matches!(b.shape, super::Shape::Sphere(_) | super::Shape::Convex(_)) {
                    p.overlap_dispatch.get_or_insert(p.key);
                }
                let ids = this.hull_event_ids.get_mut().unwrap();
                if !ids.contains(&id) {
                    ids.push(id);
                }
                *this.hull_events.get_mut() = true;
            }
            // Keeping the old expiry alone is insufficient: an early
            // recheck can delete precisely the pairs still ahead of it.
            if overlap_due && !mobility_changed && !b.sleeping
                && matches!(b.shape, super::Shape::Sphere(_) | super::Shape::Convex(_))
            {
                let p = &this.proxies[&id];
                if blocked(this, b, p.key) {
                    return;
                }
            }
            if mobility_changed || overlap_due {
                let revived_at = (mobility_changed && !b.sleeping).then_some(now);
                // On revival the overlap scan precedes the impulse. Its
                // distance uses the resting core, even though the clock above
                // already tracks motion over the remainder of this PSI.
                // Expiry, including an expiry on the same step, uses the
                // current speed.
                let scan_speed = if revived_at.is_some() && !overlap_due {
                    0.
                } else {
                    speed
                };
                this.recheck(id, bodies, psi, scan_speed, revived_at);
            }
            if mobility_changed && b.sleeping {
                // stop_physical_movement clears hull progress without
                // changing time_of_next_reset (0x1000ce74–0x1000ce98).
                let p = this.proxies.get_mut(&id).unwrap();
                p.key += p.clock.clear_progress();
                if *this.hull_events.get_mut() {
                    this.hull_event_ids.get_mut().unwrap().retain(|&x| x != id);
                }
            }
        };
        if revivals.is_empty() {
            for &id in movable_ids {
                if let Some(b) = bodies.get(&id) {
                    visit_body(self, id, b);
                }
            }
        } else {
            for &id in &revivals {
                if let Some(b) = bodies.get(&id)
                    && !b.fixed
                {
                    visit_body(self, id, b);
                }
            }
            for &id in movable_ids {
                if !revivals.contains(&id)
                    && let Some(b) = bodies.get(&id)
                {
                    visit_body(self, id, b);
                }
            }
        }
        if std::mem::take(&mut self.pairs_changed) || self.active_pairs_gen == 0 {
            let active = Arc::make_mut(&mut self.active_pairs);
            active.clear();
            active.extend(self.pairs.keys().copied().filter(|&(a, b)| {
                [a, b]
                    .into_iter()
                    .any(|id| !bodies[&id].fixed && !bodies[&id].sleeping)
            }));
            self.active_pairs_gen = self.active_pairs_gen.wrapping_add(1).max(1);
        }
    }
    pub fn finish(&mut self, now: f64) {
        self.terminal_slots.clear();
        if !std::mem::take(self.hull_events.get_mut()) {
            return;
        }
        let ids = std::mem::take(self.hull_event_ids.get_mut().unwrap());
        for id in ids {
            // calc_next_PSI_matrix registers the manager only when a hull
            // listener is due (0x1001e6d7). The commit checks it for reset
            // after delivering the due listeners (0x1001eb10).
            if let Some(p) = self.proxies.get_mut(&id)
                && let Some(delta) = p.clock.reset(now)
            {
                p.key += delta;
                if let Some(key) = p.overlap_dispatch.as_mut() {
                    *key += delta;
                }
                self.clock_updates.push(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_checkpoint_restores_proxy_prediction() {
        let mut saved = Proxy {
            clock: HullClock::with_id(1),
            overlap_dispatch: None,
            stamp: None,
            sleeping: false,
            center: [0.; 3],
            radius: 1.,
            key: 0.,
        };
        let mut worker = saved.clone();
        saved.clock.advance(1., 0.25, 2., 1.);
        worker.clock.advance(1., 0.25, 8., 4.);
        assert_ne!(worker.clock.next(), saved.clock.next());

        worker.restore_from(&saved);
        assert_eq!(worker.clock.next().to_bits(), saved.clock.next().to_bits());
    }

    #[test]
    fn watch_tree_uses_child_and_in_node_registration_order() {
        let order = WatchNode::order(vec![
            (40, 2, 2, [-1, -1, -1]),
            (30, 1, 1, [0, -2, -1]),
            (10, 5, 2, [-1, -1, -1]),
            (20, 4, 1, [-1, -1, -1]),
        ]);
        assert_eq!([1, 4, 5, 2].map(|id| order[&id]), [0, 1, 2, 3]);
        // A cell aligned at the origin can share its existing parent.
        assert_eq!(WatchNode::bounds([1.25, -1., 0.], 1.), (1, [0, -1, -1]));
    }

    #[test]
    fn watch_root_grows_toward_the_incoming_proxy() {
        let mut nodes = Vec::new();
        let mut root = 0;
        WatchNode::insert(&mut nodes, &mut root, 6, [-20, -1, 14]);
        let index = WatchNode::insert(&mut nodes, &mut root, 9, [-3, -1, 1]);
        assert_eq!(index, root);
        assert_eq!(nodes[root].cell, [-3, -1, 1]);
        let branch = &nodes[nodes[root].children[0]];
        assert_eq!(branch.cell, [-6, -1, 2]);
        assert_eq!(nodes[branch.children[0]].cell, [-11, -1, 6]);

        WatchNode::insert(&mut nodes, &mut root, 9, [-3, -1, 0]);
        assert_eq!(nodes[root].cell, [-2, -1, 0]);
        let index = WatchNode::insert(&mut nodes, &mut root, 11, [-1, -1, -1]);
        assert_eq!(index, root);
        assert_eq!(nodes[root].cell, [-1, -1, -1]);
    }

    #[test]
    fn watch_tree_descends_into_the_first_enclosing_branch() {
        // The final leaf fits under either child. Scanning the more recent
        // branch first would put the leaf ahead of both existing proxies.
        let order = WatchNode::order(vec![
            (1, 9, 2, [-1, -1, -1]),
            (2, 8, 1, [-1, -1, -1]),
            (3, 7, 1, [0, -1, -1]),
            (4, 6, 0, [0, -1, -1]),
        ]);
        assert_eq!([7, 6, 8, 9].map(|id| order[&id]), [0, 1, 2, 3]);
    }

    #[test]
    fn registered_fixed_proxy_keeps_zero_hull_travel() {
        use super::super::{BodyDefinition, Material, PhysicsWorld, Shape, WorldConfig};

        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for id in [1, 2] {
            world
                .insert(BodyDefinition {
                    id,
                    body: crate::BodyParameters {
                        position: [f64::from(id) * 2., 0., 0.],
                        ..Default::default()
                    },
                    shape: Shape::Sphere(1.),
                    material: Material {
                        friction: 0.5,
                        elasticity: 0.,
                    },
                    fixed: id == 1,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
        }
        world.wake(2).unwrap();
        let psi = world.psi;
        world
            .broadphase
            .prepare(&world.bodies, &world.movable_ids, 0., psi, psi);
        assert_eq!(world.broadphase.pair_owner(1, 2), Some(2));
        let key = world.broadphase.proxies[&1].key;
        world
            .broadphase
            .prepare(&world.bodies, &world.movable_ids, 2. * psi, psi, psi);
        let fixed = &world.broadphase.proxies[&1];
        assert!(fixed.stamp.is_none());
        assert_eq!(fixed.key.to_bits(), key.to_bits());
        assert_eq!(fixed.clock.progress().to_bits(), 0);
        assert_eq!(fixed.clock.next().to_bits(), 0);
    }

    #[test]
    fn deferred_overlap_retries_at_the_old_key_until_served() {
        let mut bp = Broadphase::default();
        bp.proxies.insert(
            1,
            Proxy {
                clock: HullClock::default(),
                overlap_dispatch: Some(5.),
                stamp: None,
                sleeping: false,
                center: [0.; 3],
                radius: 1.,
                key: 12.,
            },
        );
        bp.finish_overlap_dispatch(1, true);
        assert_eq!(bp.proxies[&1].key, 5.);
        assert_eq!(bp.overlap_dispatch(1), None);

        let p = bp.proxies.get_mut(&1).unwrap();
        p.overlap_dispatch = Some(p.key);
        p.key = 14.;
        bp.finish_overlap_dispatch(1, false);
        assert_eq!(bp.proxies[&1].key, 14.);
        assert_eq!(bp.overlap_dispatch(1), None);
    }

    #[test]
    fn hull_reset_waits_until_the_manager_commits_due_listeners() {
        let mut broadphase = Broadphase::default();
        let mut clock = HullClock::default();
        clock.advance(107.37879107892513, 1. / 66., 0.11707039, 0.035799067_f32);
        let first_dispatch = 107.66666987538338;
        clock.advance(first_dispatch, 1. / 66., 2.1032433, 0.5);
        let before = clock.progress();
        broadphase.proxies.insert(
            1,
            Proxy {
                clock,
                overlap_dispatch: None,
                stamp: None,
                sleeping: false,
                center: [0.; 3],
                radius: 1.,
                key: 1.,
            },
        );

        broadphase.finish(first_dispatch);
        assert_eq!(broadphase.proxies[&1].clock.progress(), before);
        assert_eq!(broadphase.proxies[&1].key, 1.);

        broadphase.note_hull_event(1);
        broadphase.finish(first_dispatch);
        assert_eq!(broadphase.proxies[&1].clock.progress(), 0.);
        assert_eq!(broadphase.proxies[&1].key, 1. - before);
    }
}

impl Clone for Broadphase {
    fn clone(&self) -> Self {
        let has_events = self.hull_events.load(Ordering::Relaxed);
        let event_ids = if has_events {
            self.hull_event_ids.lock().unwrap().clone()
        } else {
            Vec::new()
        };
        Self {
            proxies: self.proxies.clone(),
            fixed_watch_order: self.fixed_watch_order.clone(),
            next_clock_id: self.next_clock_id,
            pairs: self.pairs.clone(),
            revived_pairs_count: self.revived_pairs_count,
            neighbors: self.neighbors.clone(),
            spheres: self.spheres.clone(),
            active_pairs: self.active_pairs.clone(),
            active_pairs_gen: self.active_pairs_gen,
            pairs_changed: self.pairs_changed,
            hull_events: AtomicBool::new(has_events),
            hull_event_ids: Mutex::new(event_ids),
            terminal_slots: self.terminal_slots.clone(),
            pending_enable: self.pending_enable.clone(),
            revivals: self.revivals.clone(),
            removed_overlaps: self.removed_overlaps.clone(),
            clock_updates: Vec::new(),
            overlaps_scratch: Vec::new(),
        }
    }
}
