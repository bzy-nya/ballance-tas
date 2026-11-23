//! Persistent object spheres used by the long-range collision delegator.
use super::{Body, math::*, mindist::HullClock};
use crate::backend::numerics::{add as wide_add, mul, sub as wide_sub, load, store_double, store_single};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};

struct Proxy {
    clock: HullClock,
    hull_event: AtomicBool,
    stamp: Option<ProxyStamp>,
    sleeping: bool,
    center: V,
    radius: f32,
    key: f32,
}

#[derive(PartialEq, Eq)]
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
    proxies: BTreeMap<u32, Proxy>,
    pairs: BTreeMap<(u32, u32), Pair>,
    neighbors: BTreeMap<u32, BTreeSet<u32>>,
    spheres: BTreeSet<u32>,
    active_pairs: Vec<(u32, u32)>,
    pairs_changed: bool,
    hull_events: AtomicBool,
    pending_enable: BTreeSet<u32>,
    revivals: Vec<u32>,
    removed_overlaps: Vec<(u32, u32)>,
}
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
impl Broadphase {
    pub fn pairs(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.pairs.keys().copied()
    }
    pub fn active_pairs(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.active_pairs.iter().copied()
    }
    pub fn neighbors(&self, id: u32) -> impl Iterator<Item = u32> + '_ {
        self.neighbors.get(&id).into_iter().flatten().copied()
    }
    pub fn spheres(&self) -> impl Iterator<Item = u32> + '_ {
        self.spheres.iter().copied()
    }
    pub fn contains(&self, a: u32, b: u32) -> bool {
        self.pairs.contains_key(&pair(a, b))
    }
    pub fn pair_owner(&self, a: u32, b: u32) -> Option<u32> {
        self.pairs.get(&pair(a, b)).map(|pair| pair.owner)
    }
    pub fn pair_revived_at(&self, a: u32, b: u32) -> Option<f64> {
        self.pairs.get(&pair(a, b))?.revived_at
    }
    pub fn clocks(&self, a: u32, b: u32) -> Option<[HullClock; 2]> {
        Some([
            self.proxies.get(&a)?.clock.clone(),
            self.proxies.get(&b)?.clock.clone(),
        ])
    }
    pub fn note_hull_event(&self, id: u32) {
        if let Some(proxy) = self.proxies.get(&id) {
            proxy.hull_event.store(true, Ordering::Relaxed);
            self.hull_events.store(true, Ordering::Relaxed);
        }
    }
    pub fn remove(&mut self, id: u32) {
        self.pending_enable.remove(&id);
        self.spheres.remove(&id);
        self.proxies.remove(&id);
        if let Some(neighbors) = self.neighbors.remove(&id) {
            for other in neighbors {
                self.drop_neighbor(id, other);
            }
        }
        self.revivals.retain(|&pending| pending != id);
    }
    fn drop_neighbor(&mut self, id: u32, other: u32) {
        let key = pair(id, other);
        self.pairs.remove(&key);
        self.pairs_changed = true;
        self.removed_overlaps.push(key);
        let peers = self.neighbors.get_mut(&other).unwrap();
        peers.remove(&id);
        if peers.is_empty() {
            self.neighbors.remove(&other);
        }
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
        self.pending_enable.insert(id);
    }
    fn recheck(&mut self, id: u32, bodies: &BTreeMap<u32, Body>, psi: f64, speed: f64, revived_at: Option<f64>) {
        let body = &bodies[&id];
        let proxy = self.proxies.get_mut(&id).unwrap();
        let distance = range(body, psi, speed);
        // recheck_ov_element reads core+0x188, the PSI matrix translation,
        // also refreshed by a mid-PSI impact. The interpolation anchor at
        // core+0xb8 can still belong to the preceding PSI.
        proxy.center = body.motion.core_position.map(|v| f64::from(v as f32));
        proxy.radius = store_single(wide_add(load(distance), load(body.radius())));
        proxy.key = store_single(wide_add(load(f64::from(proxy.clock.progress())), load(distance)));
        let center = proxy.center;
        let radius = proxy.radius;
        let moving = !body.fixed && !proxy.sleeping;
        let mut overlaps = BTreeSet::new();
        for (&other, p) in &self.proxies {
            if other == id || !(moving || (!bodies[&other].fixed && !p.sleeping)) {
                continue;
            }
            let delta = sub(center, p.center);
            // The retail overlap tree prunes disjoint boxes before checking
            // sphere distance (insert_ov_element, called at 0x10017283).
            // Round the quick bound outwards and keep PC64 for survivors.
            let bound = (f64::from(radius) + f64::from(p.radius)).abs().next_up();
            if delta.iter().any(|axis| axis.abs() > bound) {
                continue;
            }
            let d = delta.map(load);
            let square =
                wide_add(wide_add(mul(d[0], d[0]), mul(d[1], d[1])), mul(d[2], d[2]));
            let r = wide_add(load(f64::from(radius)), load(f64::from(p.radius)));
            if square <= mul(r, r) {
                overlaps.insert(other);
            }
        }
        let previous = self.neighbors.remove(&id).unwrap_or_default();
        for &other in previous.difference(&overlaps) {
            self.drop_neighbor(id, other);
        }
        for &other in overlaps.difference(&previous) {
            // The delegator initializes the new mindist with the owner of
            // this overlap query as synapse zero. Both objects keep that order.
            self.pairs_changed = true;
            self.pairs.insert(pair(id, other), Pair {
                owner: id,
                revived_at: revived_at.filter(|_| bodies[&other].fixed),
            });
            self.neighbors.entry(other).or_default().insert(id);
        }
        if !overlaps.is_empty() {
            self.neighbors.insert(id, overlaps);
        }
    }
    pub fn prepare(&mut self, bodies: &BTreeMap<u32, Body>, now: f64, psi: f64, horizon: f64) {
        let revivals = std::mem::take(&mut self.revivals);
        for id in std::mem::take(&mut self.pending_enable) {
            let b = &bodies[&id];
            // The enable callback creates and scans a proxy (0x10017735,
            // 0x1001774f). Keep initial scans before the queued-revival pass.
            let sleeping = b.sleeping || revivals.contains(&id);
            if matches!(b.shape, super::Shape::Sphere(_)) {
                self.spheres.insert(id);
            }
            self.proxies.insert(
                id,
                Proxy {
                    clock: Default::default(),
                    hull_event: AtomicBool::new(false),
                    stamp: None,
                    sleeping,
                    center: b.position,
                    radius: 0.,
                    key: 0.,
                },
            );
            // The watcher scans before the new core publishes its first PSI
            // speeds (0x10038000).
            let activation = (!b.fixed && !sleeping).then_some(now);
            self.recheck(id, bodies, psi, 0., activation);
        }
        let queued = revivals.iter().filter_map(|id| bodies.get_key_value(id));
        let rest = bodies
            .iter()
            .filter(|(id, body)| !body.fixed && !revivals.contains(id));
        // Each activated core rechecks its overlap element before the next
        // core revives. This order selects the owner of newly admitted pairs.
        // calc_next_PSI_matrix advances hulls from touched cores (0x1001e6d0).
        // A registered fixed core stays in the overlap tree with zero travel.
        for (&id, b) in queued
            .filter(|(_, body)| !body.fixed)
            .chain(rest)
            .filter(|(_, body)| body.collision_enabled)
        {
            let p = self.proxies.get_mut(&id).unwrap();
            if b.sleeping && p.sleeping && p.stamp.is_some() && p.key >= p.clock.next() {
                // A dormant manager has zero gradient. Keep its time anchor
                // current for revival without rebuilding a stationary pose stamp.
                p.clock.advance(now, horizon, 0., 0.);
                continue;
            }
            let current = stamp(b, now + horizon);
            let mobility_changed = p.sleeping != b.sleeping;
            if p.stamp.as_ref() == Some(&current) && !mobility_changed {
                continue;
            }
            p.stamp = Some(current);
            p.sleeping = b.sleeping;
            self.pairs_changed |= mobility_changed;
            let (speed, center_speed) = if b.sleeping {
                (0., 0.)
            } else {
                let (center, _, surface, _) = b.collision_speeds();
                (store_double(wide_add(load(f64::from(center)), load(f64::from(surface)))), center)
            };
            p.clock.advance(now, horizon, speed, center_speed);
            // Freezing refreshes the overlap element too. It can remove a
            // dormant pair, so the next revival can create a new mindist.
            let overlap_due = p.key < p.clock.next();
            if overlap_due && !b.sleeping {
                *p.hull_event.get_mut() = true;
                *self.hull_events.get_mut() = true;
            }
            if mobility_changed || overlap_due {
                let revived_at = (mobility_changed && !b.sleeping).then_some(now);
                self.recheck(id, bodies, psi, speed, revived_at);
            }
            if mobility_changed && b.sleeping {
                // stop_physical_movement clears hull progress without
                // changing time_of_next_reset (0x1000ce74–0x1000ce98).
                let p = self.proxies.get_mut(&id).unwrap();
                p.key += p.clock.clear_progress();
                *p.hull_event.get_mut() = false;
            }
        }
        if std::mem::take(&mut self.pairs_changed) {
            self.active_pairs.clear();
            self.active_pairs.extend(self.pairs.keys().copied().filter(|&(a, b)| {
                [a, b].into_iter().any(|id| !bodies[&id].fixed && !bodies[&id].sleeping)
            }));
        }
    }
    pub fn finish(&mut self, now: f64) {
        if !std::mem::take(self.hull_events.get_mut()) {
            return;
        }
        for p in self.proxies.values_mut() {
            // calc_next_PSI_matrix registers the manager only when a hull
            // listener is due (0x1001e6d7). The commit checks it for reset
            // after delivering the due listeners (0x1001eb10).
            if std::mem::take(p.hull_event.get_mut())
                && let Some(delta) = p.clock.reset(now)
            {
                p.key += delta;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_fixed_proxy_keeps_zero_hull_travel() {
        use super::super::{BodyDefinition, Material, PhysicsWorld, Shape, WorldConfig};

        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for id in [1, 2] {
            world.insert(BodyDefinition {
                id,
                body: crate::backend::BodyParameters {
                    position: [f64::from(id) * 2., 0., 0.],
                    ..Default::default()
                },
                shape: Shape::Sphere(1.),
                material: Material { friction: 0.5, elasticity: 0. },
                fixed: id == 1,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            }).unwrap();
        }
        world.wake(2).unwrap();
        let psi = world.psi;
        world.broadphase.prepare(&world.bodies, 0., psi, psi);
        assert_eq!(world.broadphase.pair_owner(1, 2), Some(2));
        let key = world.broadphase.proxies[&1].key;
        world.broadphase.prepare(&world.bodies, 2. * psi, psi, psi);
        let fixed = &world.broadphase.proxies[&1];
        assert!(fixed.stamp.is_none());
        assert_eq!(fixed.key.to_bits(), key.to_bits());
        assert_eq!(fixed.clock.progress().to_bits(), 0);
        assert_eq!(fixed.clock.next().to_bits(), 0);
    }

    #[test]
    fn hull_reset_waits_until_the_manager_commits_due_listeners() {
        let mut broadphase = Broadphase::default();
        let mut clock = HullClock::default();
        clock.advance(107.37879107892513, 1. / 66., 0.11707039, 0.035799067_f32);
        let first_dispatch = 107.66666987538338;
        clock.advance(first_dispatch, 1. / 66., 2.1032433, 0.5);
        let before = clock.progress();
        broadphase.proxies.insert(1, Proxy {
            clock,
            hull_event: AtomicBool::new(false),
            stamp: None,
            sleeping: false,
            center: [0.; 3],
            radius: 1.,
            key: 1.,
        });

        broadphase.finish(first_dispatch);
        assert_eq!(broadphase.proxies[&1].clock.progress(), before);
        assert_eq!(broadphase.proxies[&1].key, 1.);

        broadphase.note_hull_event(1);
        broadphase.finish(first_dispatch);
        assert_eq!(broadphase.proxies[&1].clock.progress(), 0.);
        assert_eq!(broadphase.proxies[&1].key, 1. - before);
    }
}
